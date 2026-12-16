"""Build a diagnostic display from audited v4 sources without writing into v4."""
import hashlib, json, os, runpy, shutil, subprocess, sys, tempfile
from pathlib import Path

HERE=Path(__file__).resolve().parent
base=runpy.run_path(str(HERE.parent/'v4/preview.py'))
require,regular,once=base['require'],base['regular'],base['once']
old=base['OUT']
out=old.parent/'m4-diagnostic-v5'
digest=lambda p:hashlib.sha256(regular(p).read_bytes()).hexdigest()

def verify_base():
    file=old/'manifest.json'
    require(digest(file)=='88ffa515a42a2bc9c562583d494a842eb8ede4efa36b36b7c00c9b0e2f8c0871','v4 manifest changed')
    require(base['manifest']()==json.loads(file.read_text()),'v4 drift')

def display():
    s=regular(old/base['VIEW']).read_text()
    s=once(s,'fn main() -> Result<()> {','''fn mark(stage: &'static str) {
    use std::io::Write;
    let mut stream = std::io::stderr().lock();
    writeln!(stream, "stage={stage}").expect("stage pipe");
    stream.flush().expect("stage flush");
}
fn main() -> Result<()> {''')
    s=once(s,'Application::new().with_assets(NativeAssets).run(move |cx| {','''mark("app_begin");
    let application = Application::new();
    mark("app_ready");
    let application = application.with_assets(NativeAssets);
    mark("run_begin");
    application.run(move |cx| {
        mark("run_callback");''')
    for token,stage in [
        ('let packet = receive()?;', 'snapshot_ok'),
        ('policy_check(true)?;', 'policy_ok'),
        ('let root = board(packet, cx);','board_ready'),
        ('foreground(packet);','run_returned'),
        ]:
        s=once(s,token,token+'\n        mark("'+stage+'");')
    for token,stage in [
        ('let Ok(handle) = cx.open_window','window_begin'),
        ('println!("created=1','window_created'),('println!("present=1','present_observed'),
        ('println!("closed=1','closed'),('println!("timeout=1','timer_exit'),
        ('println!("headless cards=4','headless_ok'), ('println!("menu=1','focus_ok'),
        ('ensure!(\n                views\n                    .iter()', 'cancel_ok')]:
        s=once(s,token,'mark("'+stage+'");\n        '+token)

    s=once(s,'w.preview_dispatch(\n                KeyDownEvent', 'mark("menu_open");\n            w.preview_dispatch(\n                KeyDownEvent')
    return s

def build():
    require(not out.exists() and out.resolve()==out,'fresh diagnostic directory required')
    out.mkdir()
    (out/'display.rs').write_text(display())
    debug=old/'target/debug'
    deps=debug/'deps'
    fp=debug/'.fingerprint'
    [example]=fp.glob('*/example-card_display.json')
    args=['rustc','--edition=2024','--cfg','feature="conversation-fake"','-C','debug-assertions=yes',
          '-C','opt-level=0','-L','dependency='+str(deps),'--crate-name','card_display']
    for _,key,_,stamp in json.loads(example.read_text())['deps']:
        if key not in ('anyhow','gpui','matou_native_desktop','matou_native_runtime','serde_json','uuid'):
            continue
        [entry]=[p for p in fp.glob('*/lib-'+key) if p.read_text().strip()==stamp.to_bytes(8,'little').hex()]
        lib=deps/('lib'+key+'-'+entry.parent.name.split('-')[-1]+'.rlib')
        require(lib.resolve()==lib and lib.is_file(),key)
        args+=['--extern',key+'='+str(lib)]
    require(args.count('--extern')==6,'dependency mismatch')
    with tempfile.TemporaryDirectory(dir='/tmp',prefix='m4') as tmp:
        env=base['v']['base_env']()
        h=Path(env['HOME'])
        env.update(HOME=tmp,TMPDIR=tmp,CARGO_HOME=str(h/'.cargo'),RUSTUP_HOME=str(h/'.rustup'),CARGO_NET_OFFLINE='true')
        subprocess.run(['/usr/bin/sandbox-exec','-p','(version 1)(allow default)(deny network*)',
                        *args,'display.rs','-o','card_display'],cwd=out,env=env,check=True)

import signal, threading, time, types

HEAD = 'policy_ok snapshot_ok menu_open cancel_ok focus_ok headless_ok'.split()
WINDOW = ('policy_ok snapshot_ok app_begin app_ready run_begin run_callback board_ready '
          'window_begin window_created present_observed menu_open cancel_ok focus_ok').split()
FLAGS = {('stage='+s+'\n').encode(): s for s in HEAD+WINDOW+['timer_exit','closed','run_returned']}

def emit(line):
    print(line, flush=True)

def products():
    return dict(base['products'](), card_display=out/'card_display')

def verified():
    verify_base()
    require(out.resolve()==out and out.stat().st_mode & 0o077 == 0, 'unsafe directory')
    require(regular(out/'display.rs').read_text()==display(),'display drift')
    expected=json.loads(regular(HERE/'manifest.json').read_text())
    actual={p.name:digest(p) for p in [HERE/'diagnose.py',out/'display.rs',out/'card_display']}
    require(expected==actual,'diagnostic drift')
    record=json.loads(regular(old/'manifest.json').read_text())
    record['binaries']['card_display']=actual['card_display']
    return record

def supervise(root,cmd,env,policy,data=None,timeout=40,stall=False):
    role={'card_display':'display','isolated_window':'bridge','matou-native-runtime':'runtime'}[Path(cmd[0]).name]
    mode='stall' if stall else ('window' if '--gui' in cmd else 'check')
    emit(f'role={role} mode={mode}')
    p=subprocess.Popen(['/usr/bin/sandbox-exec','-p',policy,*cmd],env=env,cwd=root,
                       start_new_session=True,stdin=subprocess.PIPE,stdout=subprocess.PIPE,
                       stderr=subprocess.PIPE)
    # Only the reader owns stderr. communicate still handles stdin and stdout together.
    pipe,p.stderr=p.stderr,None
    raw,marks=[],[]
    def drain():
        for line in pipe:
            raw.append(line)
            if role=='display' and line in FLAGS:
                marks.append(FLAGS[line])
                emit('stage='+marks[-1])
    reader=threading.Thread(target=drain,daemon=True)
    def gone(group):
        # EPERM during teardown is inconclusive. Only ESRCH counts as absence.
        for _ in range(50):
            try:
                return base['gone'](group)
            except PermissionError:
                time.sleep(.02)
        return base['gone'](group)
    expired=False
    try:
        reader.start()
        try:
            if stall:
                p.wait(timeout=timeout)
                raise SystemExit('unexpected completion')
            result,_=p.communicate(input=data,timeout=timeout)
        except subprocess.TimeoutExpired:
            expired=True
            if not stall:
                raise
    finally:
        if p.returncode is not None:
            # Let remaining descendants finish teardown before escalating.
            for _ in range(50):
                if gone(p.pid):
                    break
                time.sleep(.02)
        for sig in (signal.SIGTERM,signal.SIGKILL):
            if gone(p.pid):
                break
            try:
                os.killpg(p.pid,sig)
            except ProcessLookupError:
                break
            try:
                p.wait(timeout=2)
            except subprocess.TimeoutExpired:
                pass
        rc=p.wait(timeout=3)
        emit(f'role={role} exit_code={rc if rc>=0 else "NA"} signal={max(0,-rc)} timeout={int(expired)}')
        p.stdin.close()
        p.stdout.close()
        reader.join(timeout=3)
        require(not reader.is_alive(),'stderr retained')
        pipe.close()
        for _ in range(50):
            if gone(p.pid):
                break
            time.sleep(.02)
        require(gone(p.pid),'group remained')
        emit('group_reaped=1')
    err=b''.join(raw).decode(errors='replace')
    if stall:
        require(expired and rc<0 and marks==['policy_ok'],'stall stages')
        return
    if role=='display':
        if mode=='window':
            tail=marks[len(WINDOW):]
            require(marks[:len(WINDOW)]==WINDOW and tail in
                    (['closed'],['timer_exit','closed'],['closed','run_returned'],
                     ['timer_exit','closed','run_returned']),'window incomplete')
        else:
            expected=HEAD if rc==0 else ([] if 'wrong service policy' in err else ['policy_ok'])
            require(marks==expected,'unexpected stages')
    return rc,result,err

def preview(gui):
    record=verified()
    subprocess.run(['/usr/bin/python3','-I',str(HERE.parent/'v3/check.py'),'--check'],
                   check=True,env=base['v']['base_env'](),timeout=100,capture_output=True)
    emit('v3_checked=1')
    # Bind the original v4 checks to the diagnostic product and monitor in a private namespace.
    scope=dict(base['run'].__globals__)
    scope.update(products=products,supervise=supervise,manifest=verified,print=lambda *a,**k:None)
    for name in ('stage','run'):
        scope[name]=types.FunctionType(base[name].__code__,scope)
    roots=[]
    try:
        for role in ('bridge','display'):
            roots.append((role,base['roots']()))
        scope['run'](roots[0][1],roots[1][1],record,gui)
    finally:
        for role,root in reversed(roots):
            shutil.rmtree(root,ignore_errors=True)
            emit(f'{role}_removed={int(not root.exists())}')
        require(all(not root.exists() for _,root in roots),'root remained')

if __name__=='__main__':
    try:
        args=sys.argv[1:] or ['--check']
        require(args in (['--check'],['--gui'],['--build']),'one mode')
        if args==['--build']:
            verify_base()
            build()
            verified()
        else:
            preview(args==['--gui'])
    except (Exception,SystemExit,KeyboardInterrupt):
        emit('launcher_exit=1')
        sys.exit(1)
    emit('launcher_exit=0')
