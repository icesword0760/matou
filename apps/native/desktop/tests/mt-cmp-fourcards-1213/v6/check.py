"""Offline macOS TestAppContext only. No display program or GUI option."""
import json, os, re, runpy, shutil, subprocess, sys, tempfile, uuid
from pathlib import Path

HERE = Path(__file__).resolve().parent
if sys.platform != 'darwin' or not sys.flags.isolated or sys.flags.optimize or sys.argv[1:] not in ([], ['--check'], ['--build']):
    sys.exit('Darwin python3 -I --build or --check only')
os.umask(0o077)
from hashlib import sha256
from types import FunctionType

for script, sha in {
    'isolated.py': '1dc648a8e94e6b507a0fb97e13ede2bb004f20e8e370898cc4ed43234e10bad8',
    'v4/preview.py': '8074552a2f09a67e9e9ffb3522324f055f655ee9257481de8e4ddcfd92da8ca5',
    'v5/diagnose.py': '622bb94c937511dfa6a0d46e9342f5f5060f71eafe0a3dce9e28d14ff0365383',
}.items():
    p = HERE.parent/script
    if p.resolve() != p or p.stat().st_nlink != 1 or sha256(p.read_bytes()).hexdigest() != sha:
        sys.exit('unverified helper '+script)
v5 = runpy.run_path(str(HERE.parent/'v5/diagnose.py'))
v4 = v5['base']
v = v4['v']
require, regular, once = v4['require'], v4['regular'], v4['once']
src, out = v['SRC'], v['SRC']/'target/m4-headless-v6'
require(out.resolve() == out, 'linked output')
shared = str(v['TEST']/'shared.rs')
materials = 'runtime/src/owner/materials_tests.rs'


def inputs():
    files = v['inventory']()
    extra = [shared, str(v['TEST']/'order.rs'), str(v['TEST']/'quit-draft/process.rs'),
             'desktop/tests/mt-cmp-realsettings-1213/desktop.rs']
    extra += ['desktop/fixtures/'+s for s in ('history-autoscroll.json','terminal-scrollbar.json','skins/crimson-02.matouskin')]
    extra += ['runtime/tests/host_control/'+s+'.rs' for s in ('socket','mt_discovery','navigation')]
    extra += ['runtime/tests/fixtures/'+s for s in (
        'codex/peer.rs','codex/fixture.rs','subscription-router.py','host-control-reference.json',
        'agent-readiness.sh','provider-history-reference.json','router-probe.sh','gateway-proxy-tls.py')]
    for name in extra:
        files[name] = regular(src/name).read_bytes()
    return files


def generate(files):
    # Only reuse reviewed cuts with a unique, byte-exact original context. Never
    # apply line offsets, patch fuzz, old examples, or the old display helpers.
    patch = regular(v4['OUT']/'changes.diff').read_bytes()
    require(v['digest'](patch) == '9aedc89289ea3fc025febd1c18c7757cb667d4581346504ff86fe9cd2835e8dd', 'v4 cuts changed')
    for section in patch.decode().split('--- original/')[1:]:
        name = section.splitlines()[0]
        if name.startswith('desktop/examples/') or name.endswith(('composer/materials.rs','conversation_materials.rs')):
            continue
        text = files[name].decode()
        for hunk in re.split('^@@ .*?@@\n', section, flags=re.M)[1:]:
            lines = hunk.splitlines(True)
            side = lambda skip: ''.join(line[1:] for line in lines if line[0] != skip)
            text = once(text, side('+'), side('-'))
            if name == 'vendor/gpui/src/window.rs':
                break  # test bounds clearing only
        files[name] = text.encode()
    for name, stubs in [
        ('desktop/src/conversation_materials.rs', {'pick':'None','paste':'None','bind_drop':'surface'}),
        ('desktop/src/conversation_view/composer/materials.rs', {
            'paste_material_image':'false', 'bind_material_drop':'surface', 'pick_materials':''})]:
        text = files[name].decode()
        for fn, result in stubs.items():
            pattern = rf'(^    pub(?:\(\w+\))? fn {fn}\([^\n]+\{{\n).*?^    \}}'
            text, hits = re.subn(pattern, rf'\g<1>        {result}\n    }}', text, flags=re.M|re.S)
            require(hits == 1, fn)
        files[name] = text.encode()
    for name, data in files.items():
        if name.startswith((v['MAC'],v['DESK'])) and name.endswith('.rs'):
            require(not re.search(rb'generalPasteboard|registerForDraggedTypes|draggingPasteboard|pasteboardWithUniqueName|NS(?:Open|Save)Panel|openURL:|\.dataForType\(', data), name)
        if name.endswith(('composer/materials.rs','conversation_materials.rs','composer/copy.rs','rename_input.rs')) and name.startswith(v['DESK']):
            require(not re.search(rb'\.(?:read_from_clipboard|write_to_clipboard|prompt_for_paths|on_drop)\(',data), name)
    guard = regular(HERE.parent/'v4/guard.rs.in').read_bytes()
    require(v['digest'](guard) == 'a0c9c13eabbd6fc82488094b1943c46c62089d517cd9d36f8d6cedb84de6882e', 'guard drift')
    text = once(files[shared].decode(), 'fn fourcards_shared() -> Result<()> {', 'fn fourcards_shared() -> Result<()> {\n    policy_check(false)?;')
    text = once(text, '            hit(&mut ui, i, "composer-plus");\n            ui.simulate_keystrokes("escape");', '''            hit(&mut ui, i, "composer-plus");
            assert!(ui.debug_bounds("composer-row-0").is_some());
            ui.simulate_keystrokes("escape");
            draw(&mut ui);
            assert!(ui.debug_bounds("composer-row-0").is_none());''')
    files[shared] = text.encode()+guard
    ui = 'desktop/src/conversation_view/composer/tests.rs'
    text = once(files[ui].decode(), '        v.receive_composer(ComposerUpdate::References(s.clone(), ["quote", "other-group", "path"]', '''        assert!(!s.other);
        v.receive_composer(ComposerUpdate::References(s.clone(), ["quote", "other-group", "path"]''')
    files[ui] = text.encode()+guard+b'''
#[::core::prelude::v1::test]
fn v6_reference_filter() {
    policy_check(false).unwrap();
    slow_reference_result_cannot_reopen_deleted_query_or_cross_approval();
    let mut app = TestAppContext::single();
    let (search, input) = app.add_window_view(|_, cx| {
        crate::rename_input::RenameInput::session_loader_search("fixture", cx)
    });
    input.update(|w, cx| {
        w.focus(&search.read(cx).focus);
        w.draw(cx).clear();
    });
    input.simulate_input("fixture");
    input.simulate_keystrokes("cmd-a cmd-c cmd-x cmd-v");
    assert!(input.update(|_, cx| search.read(cx).text == "fixture"));
    input.simulate_input("z");
    assert!(input.update(|_, cx| search.read(cx).text == "z"));
    ux_tests::v6_output();
    println!("reference=path_only synthetic_shortcuts=ignored output_items=2,3,4,5");
}
'''
    files['desktop/src/conversation_view/composer/ux_tests.rs'] += b'''
pub(super) fn v6_output() {
    let mut d = Desk::at_height(360., 480., AppTheme::Dark, InterfaceLocale::Chinese, 12);
    for i in 0..4 {
        for seq in 1..=i+2 { d.output(i, seq as u64); }
    }
    d.draw();
    for i in 0..4 {
        d.card(i, |v, _, _| assert_eq!(v.timeline().items().len(), i+2));
    }
}
'''
    text = once(files[materials].decode(), '    if matches!(action, "restart" | "empty") {', '''    assert!(rows.iter().all(|r| r.source == "path"));
    if matches!(action, "restart" | "empty") {''')
    text = once(text,'    tray.authorize_fixture(ctx, vec![source]);\n    let preview = tray.edit(', '''    tray.authorize_fixture(ctx, vec![source]);
    assert!(tray.references("c", "s", "").is_empty());
    let preview = tray.edit(''')
    files[materials] = text.encode()+guard+b'''
#[test]
fn v6_paths_only() -> anyhow::Result<()> {
    policy_check(false)?;
    legacy_quotes_are_blocked_even_with_share_and_can_be_discarded();
    path_roundtrip("file")?;
    path_roundtrip("directory")?;
    Ok(())
}
'''
    return files


def compile_tests():
    env = v['base_env']()
    home = Path(env['HOME'])
    with tempfile.TemporaryDirectory(dir=out) as tmp:
        env.update(HOME=tmp,TMPDIR=tmp,CARGO_HOME=str(home/'.cargo'), RUSTUP_HOME=str(home/'.rustup'),
                   CARGO_NET_OFFLINE='true', CARGO_TARGET_DIR=str(out/'target'), CARGO_INCREMENTAL='0')
        args = ['/usr/bin/sandbox-exec','-p','(version 1)(allow default)(deny network*)','cargo']
        for pkg in ('matou-native-runtime','matou-native-desktop'):
            args += ['--config',f'profile.dev.package.{pkg}.opt-level=0']
        for pkg, mode in [('runtime',['build','--bin','matou-native-runtime']),('runtime',['test','--lib','--no-run']),('desktop',['test','--lib','--no-run'])]:
            subprocess.run(args+mode+['--locked','--offline','-j2','-p','matou-native-'+pkg,'--features','conversation-fake'],cwd=out,env=env,check=True)


SOURCE = 'c15de58cba53c9d00f344ee303dc7d6f55bc9b9a305c3df78f23b26c7750c449'
COPY = '9de029670ce7af678b8aa5297372b6945cc58b6ee06ba9941814d998b0ed8ce5'
NODE = 'a45751fbfe88440bebff63cd44814e4ed6deb642bc3e3c4a14c4f8ae0ed9e019'


def expected():
    files = inputs()
    require(v['fingerprint'](files) == SOURCE, 'v6 source drift; review required')
    generated = generate(files)
    require(v['fingerprint'](generated) == COPY, 'v6 isolation changes differ')
    return generated


def products(kind):
    debug = out/'target/debug'
    crate = 'matou_native_'+kind
    tests = [p for p in (debug/'deps').glob(crate+'-*')
             if re.fullmatch('[0-9a-f]{16}',p.name.split('-')[-1])
             and (debug/'.fingerprint'/p.name.replace('_','-')/('test-lib-'+crate+'.json')).is_file()]
    require(len(tests) == 1, 'ambiguous test binary '+kind)
    paths = {'isolated_window':tests[0], 'node':Path(shutil.which('node')).resolve()}
    if kind == 'desktop':
        paths['matou-native-runtime'] = debug/'matou-native-runtime'
    return paths


def manifest():
    audit = v['audit']
    FunctionType(audit.__code__, dict(audit.__globals__, OUT=out))(expected())
    record = dict(source=SOURCE, copy=COPY, script=v['digest'](regular(HERE/'check.py').read_bytes()))
    for kind in ('runtime','desktop'):
        hashes = {name:v['digest'](v['binary'](p)) for name,p in products(kind).items()}
        require(hashes['node'] == NODE, 'node drift')
        record[kind] = hashes
    return record


def check(kind, mode):
    recorded = json.loads(regular(out/'manifest.json').read_text())
    require(recorded == manifest(), 'v6 manifest mismatch')
    root = v4['roots']()
    try:
        base = str(root.resolve())
        require(re.fullmatch('/private/tmp/m4[a-zA-Z0-9]{6}',base), 'unsafe root')
        # Use the v4 backend policy for both tests. No display profile is built.
        policy = once(v['profile']().replace(str(v['OUT']),str(out)).replace('@PRIVATE@',base),
                      '(allow process-exec',f'(allow process-exec (literal "{base}/bin/isolated_window")')
        require('mach-lookup' not in policy and 'allow default' not in policy, 'unexpected policy')
        paths = products(kind)
        stage = v4['stage']
        verify = FunctionType(stage.__code__, dict(stage.__globals__, products=lambda:paths))(
            root, list(paths), recorded[kind])
        env = dict(HOME=str(root/'h'), TMPDIR=str(root/'t'), PATH=str(root/'bin'),
                   MATOU_DISABLE_LIVE_EGRESS='1', MATOU_COMPOSER_V1='1')
        args = [str(root/'bin/isolated_window'),'--exact','--nocapture','--test-threads=1']
        four = mode in ('1','unseeded')
        if mode == 'references':
            args.append('conversation_view::composer::tests::v6_reference_filter')
        elif four:
            env.update(MATOU_CONVERSATION_FIXTURES='1', MATOU_TEST_COMPOSER_CLI='1',
                       MATOU_FOURCARDS=mode, MATOU_FOURCARDS_RUN=str(uuid.uuid4()))
            args += ['--ignored','runtime_bridge::supervisor_tests::composer_ipc::fourcards::fourcards_shared']
        else:
            args.append('owner::materials::tests::v6_paths_only')
        print('headless',kind,mode,flush=True)
        verify()
        code, stdout, err = v5['supervise'](root,args,env,policy,timeout=80)
        print(stdout.decode(errors='replace'),err,flush=True)
        require(code == 0 and b'test result: ok. 1 passed; 0 failed;' in stdout, 'exact test failed')
        count = 3 if four else 1
        require(err.count('display=false services=12 network=deny sentinel=deny') == count, 'policy evidence missing')
        if four:
            marker = 'preset [1,1,1,1]' if mode == '1' else 'unseeded [1,1,0,0]'
            require(marker in err and err.count('child denied synthetic file') == 2, 'runtime evidence missing')
        verify()
    finally:
        shutil.rmtree(root)
        require(not root.exists(), 'private root remains')
        print('private_root_removed=1', flush=True)


if __name__ == '__main__':
    if sys.argv[1:] == ['--build']:
        files = expected()
        out.mkdir()
        v['write'](out,files)
        compile_tests()
        record = manifest()
        with (out/'manifest.json').open('x') as stream:
            json.dump(record,stream,indent=2)
    else:
        check('runtime','paths-only')
        check('desktop','references')
        check('desktop','1')
        check('desktop','unseeded')
        require(manifest() == json.loads(regular(out/'manifest.json').read_text()), 'drift during checks')
        print('headless_only=1 gui=not_tested')
