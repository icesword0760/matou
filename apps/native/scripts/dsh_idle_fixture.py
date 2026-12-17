"""Synthetic standard deployment. Only the opt-in turn probe writes after verified idle recovery."""
import fcntl
import json
import os
from pathlib import Path
import pty
import select
import shutil
import struct
import subprocess
import termios
import time


def prepare(root, package):
    tui = package.parents[1] / "@deepseek-harness-tui/dsh-tui"
    modules = root / "node_modules"
    modules.mkdir()
    for dep in (package / "node_modules").iterdir():
        if not dep.name.startswith(".") and dep.name != "@deepseek-harness-tui":
            (modules / dep.name).symlink_to(dep)
    # Install only published TUI files in the disposable profile. Resolve
    # its DeepSeek peers from the host CLI, not the global TUI's older peers.
    local = modules / "@deepseek-harness-tui/dsh-tui"
    shutil.copytree(tui, local, ignore=shutil.ignore_patterns("node_modules"))
    deps = local / "node_modules"
    deps.mkdir()
    for dep in (tui / "node_modules").iterdir():
        if not dep.name.startswith(".") and dep.name != "@deepseek-ai":
            (deps / dep.name).symlink_to(dep)
    for path in [local, modules / "@deepseek-ai/dsh-llm"]:
        info = json.loads((path / "package.json").read_text())
        print(info["name"], info["version"], flush=True)
    profile = root / "dsh/profiles/dsh-tui"
    profile.mkdir(parents=True)
    bundles = ["@deepseek-ai/dsh-base", "@deepseek-harness-tui/dsh-tui"]
    (profile / "package.json").write_text(json.dumps({
        "name": "synthetic", "private": True, "dependencies": {},
        "dsh": {"profile": {"bundles": bundles}},
    }))
    shutil.copyfile(modules / "@deepseek-ai/dsh-web-app/presets/standard.patch.yml",
                    profile / "cordis.patch.yml")
    bridge = root / "observer"
    shutil.copytree(Path(__file__).resolve().parents[1] / "runtime/control-assets/providers/dsh", bridge)
    (bridge / "package.json").write_text(json.dumps({
        "name": "synthetic-observer", "type": "module", "private": True,
    }))
    return tui, bridge


def check_idle(cmd, env, cwd, tui, bridge, patch, port, session, observed, selection=None, probe=None):
    cmd[2] += ('(allow network-bind network-inbound (local ip "localhost:*"))'
               f'(allow file-read-metadata (literal {json.dumps(str(tui.parent))}))'
               f'(allow file-read* (subpath {json.dumps(str(tui))}))')
    if patch.name != "observation.yml":
        patch.write_text(patch.read_text()+f"""
- insert:
    - id: matou-dsh-observer
      name: "{bridge}/bridge.mjs"
      config:
        hookUrl: http://127.0.0.1:{port}/observe
        runId: synthetic
""")
    if selection:
        with patch.open("a") as file:
            file.write(f"        switchId: {json.dumps(session)}\n        switchChoice: {json.dumps(selection)}\n")
            file.write("- id: dsh-tui\n  config:\n    backend: dsh\n    upstreamRetry: false\n    recapOnOpen: false\n")
    env.update(NODE_OPTIONS="--preserve-symlinks", TERM="xterm-256color", DSH_TUI_BACKEND="dsh")
    cmd[cmd.index("headless")] = "dsh-tui"
    cmd[-1:] = ["--resume", session] if session else []
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 36, 120, 0, 0))
    output = bytearray()
    try:
        with subprocess.Popen(cmd, cwd=cwd, env=env, stdin=slave, stdout=slave,
                              stderr=slave, start_new_session=True) as proc:
            try:
                sent = False
                end = time.monotonic()+8
                while time.monotonic() < end and proc.poll() is None:
                    if select.select([master], [], [], .2)[0]:
                        chunk = os.read(master, 65536)
                        output.extend(chunk)
                        del output[:-262144]
                    if probe and not sent and len(observed) >= 5:
                        prompt, hits, before = probe
                        assert len(hits) == before
                        assert all(row == (True,True,selection["provider"],selection["model"]) for row in observed)
                        assert b"ANSWER_FIRST" in output and selection["model"].encode() in output
                        print("idle verified before synthetic turn", len(observed), "requests", len(hits)-before, flush=True)
                        os.write(master, prompt.encode())
                        time.sleep(.45)
                        os.write(master, b"\r")
                        sent = True
                        end = time.monotonic()+6
            finally:
                if proc.poll() is None:
                    proc.kill()
    finally:
        os.close(master)
        os.close(slave)
    print("snapshots",len(observed),"readback", observed[:1], observed[-1:], "synthetic input",sent)
    if probe:
        if sent and len(hits)==before:
            print("compaction failed:", b"compaction failed" in output)
        assert sent
    if b"does not provide an export named 'ToolCallId'" in output:
        raise RuntimeError("DSH TUI activation failed: missing ToolCallId export in dsh-llm")


def observe_standard(root, bridge):
    """Only the disposable observer sees the synthetic policy, never a user profile."""
    profile = root / 'dsh/profiles/dsh-tui/cordis.patch.yml'
    raw = profile.read_text()
    tag = "name: '@deepseek-ai/dsh-compaction-basic'"
    assert raw.count(tag) == 1
    profile.write_text(raw.replace(tag, tag + '\n                config: {headroomTokens: 4096, retainRatio: 0.16}'))
    path = bridge / 'bridge.mjs'
    marker = "ready: true, persisted: saved, selectable,"
    source = path.read_text()
    assert source.count(marker) == 1
    path.write_text(source.replace(marker, marker + """
      presetEvidence: (() => {
        const registry = ctx.get('agentPresets')
        const policy = registry?.serviceFor(agent, 'compaction')?.config
        return [registry?.presetForSession(agent.session), registry?.composedPreset(agent.ctx),
          policy?.headroomTokens, policy?.retainRatio,
          policy?.summarizationProvider, policy?.summarizationModel]
      })(),"""))


def standard_overlay(root, cmd, env, cwd, patch):
    def dump():
        args = [*cmd[:-4], 'dsh-tui', '--patch', patch, '--dump-config']
        return subprocess.run(args, cwd=cwd, env=dict(env,NODE_OPTIONS='--preserve-symlinks'),
                              capture_output=True, timeout=20,check=True).stdout
    # Use only an in-place two-field change in our *synthetic* declaration.
    # Readback only. The native overlay has a separate byte-comparison fixture.
    profile = root / 'dsh/profiles/dsh-tui/cordis.patch.yml'
    before = dump()
    raw = profile.read_text()
    marker = 'retainRatio: 0.16}'
    assert raw.count(marker) == 1
    profile.write_text(raw.replace(marker, 'retainRatio: 0.16, summarizationProvider: summary-provider, summarizationModel: summary-model}'))
    after = dump()
    extra = b'              summarizationProvider: summary-provider\n              summarizationModel: summary-model\n'
    assert after.count(extra) == 1 and after.replace(extra, b'') == before
    assert dump() == after
    print('synthetic preset: exact two-field delta; stable reload', flush=True)


def runtime_overlay(root, cmd, env, port, binary, tui):
    import shlex
    import stat
    assert binary.parent == Path(__file__).resolve().parents[1]/'target/debug/deps'
    assert binary.name.startswith('matou_native_runtime-')
    cmd = cmd.copy()
    cmd[2] += (f'(allow file-read-metadata (literal {json.dumps(str(tui.parent))}))'
               f'(allow file-read* (subpath {json.dumps(str(tui))}))')
    probe = root/'probe'
    probe.write_text('#!/bin/sh\nexec '+shlex.join([str(x) for x in cmd[:5]])+' "$@"\n')
    probe.chmod(0o700)
    profile = root/'dsh/profiles/dsh-tui/cordis.patch.yml'
    original = profile.read_bytes()
    subprocess.run([binary,'--ignored','--exact','host::standard_overlay_fixture','--nocapture'],
                   cwd=root, env=dict(env, NODE_OPTIONS='--preserve-symlinks',FIXTURE_PORT=str(port)),
                   check=True,timeout=22)
    patch = root/'observation.yml'
    assert stat.S_IMODE(patch.stat().st_mode)==0o600
    assert original==profile.read_bytes()
    data=patch.read_text()
    for item in ['persona','command-compact','tool-result-pruner','compaction-basic']:
        assert data.count('- id: '+item+'\n')==1
    assert 'fake-' not in data
    print('native overlay 0600, siblings intact, profile unchanged',flush=True)
    return patch


def check_native_engine(root, cmd, env, package, patch, provider):
    """Feed only synthetic, resolved main and policy into the stock engine."""
    node = cmd[:4]
    node[2] += '(deny network*)'
    modules = package / "node_modules"
    engine = root / 'check-dsh-compaction.mjs'
    shutil.copyfile(Path(__file__).with_name(engine.name), engine)
    read = """
const yaml = require(process.argv[1])
const rows = yaml.parse(require('fs').readFileSync(process.argv[2],'utf8'), {logLevel:'silent'})
function config(rows,id) {
  const found = rows.filter(row=>row.id===id)
  if(found.length!==1 || found[0].disabled) throw Error(id)
  return found[0].config
}
const group=config(config(rows,'preset-standard').plugins,'compaction')
console.log(JSON.stringify({main:config(rows,'agent-default-model'), policy:config(group,'compaction-basic')}))
"""
    result = subprocess.run([*node,'-e',read,modules/'yaml',patch],env=env,cwd=root,
                            capture_output=True,check=True,timeout=10)
    pair = json.loads(result.stdout)
    assert pair['main'] == dict(provider=provider, model='fixture-A')
    assert pair['policy'] == dict(headroomTokens=4096,retainRatio=0.16,
                                  modelPolicies=[dict(provider='unrelated',model='keep',maxTokens=2048)],
                                  summarizationProvider=provider.replace('matou-', 'matou-summary-'),
                                  summarizationModel='summary-b')
    fixture = root/'synthetic-pair.json'
    fixture.write_bytes(result.stdout)
    subprocess.run([*node,engine,modules,fixture],env=env,cwd=root,timeout=15,check=True)
