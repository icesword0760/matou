"""Synthetic standard only. Run under a network-denying sandbox with an empty HOME."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

node, package = map(Path, sys.argv[1:])
modules = package / "node_modules"
standard = modules / "@deepseek-ai/dsh-web-app/presets/standard.patch.yml"
engine = Path(__file__).with_name("check-dsh-compaction.mjs").resolve()
assert sys.platform == "darwin" and __debug__

with tempfile.TemporaryDirectory(dir=os.environ["TMPDIR"]) as tmp:
    root = Path(tmp)
    profile = root / "dsh/profiles/synthetic"
    profile.mkdir(parents=True)
    env = dict(HOME=tmp, TMPDIR=tmp, DSH_HOME=str(root / "dsh"), PATH="/usr/bin:/bin")
    (profile / "package.json").write_text(json.dumps({
        "name": "synthetic", "private": True, "dependencies": {},
        "dsh": {"profile": {"bundles": ["@deepseek-ai/dsh-base"]}},
    }))
    main = {"provider": "local-a", "model": "dsh-main"}
    policy = {"headroomTokens": 4096, "retainRatio": 0.16,
              "modelPolicies": [{"provider": "unrelated", "model": "keep", "maxTokens": 2048}]}
    plugin = "name: '@deepseek-ai/dsh-compaction-basic'"
    raw = standard.read_text()
    assert raw.count(plugin) == 1
    raw = raw.replace(plugin, plugin + "\n                config: " + json.dumps(policy))
    (profile / "cordis.patch.yml").write_text(
        "- id: compaction-basic\n  disabled: true\n- id: agent-default-model\n  config: "
        + json.dumps(main) + "\n" + raw)

    def dump(*args):
        proc = subprocess.run([node, package / "lib/bin.js", "synthetic", *args, "--dump-config"],
                              env=env, cwd=root, capture_output=True, timeout=15, check=True)
        assert not proc.stderr
        return proc.stdout.decode()

    before = dump()
    start = "- id: preset-standard\n"
    assert before.count(start) == 1
    section = before.split(start)[1].split("\n- id: ")[0]
    assert section.count("id: compaction-basic\n") == 1 and section.count(plugin) == 1
    assert all(x in section for x in ("id: standard", "id: persona", "id: command-compact",
                                      "id: tool-result-pruner", "!!js", "id: compaction\n"))
    assert "summarization" not in section
    # Preserve YAML tags, disabled expressions, order and opaque sibling entries verbatim.
    marker = plugin + "\n            config:\n"
    assert section.count(marker) == 1
    extra = "              summarizationProvider: local-b\n              summarizationModel: summary-b\n"
    overlay = root / "synthetic-only.yml"
    overlay.write_text(start + section.replace(marker, marker + extra) + "\n")
    after = dump("--patch", overlay)
    # The CLI attributes the patched block to the overlay file in a source comment.
    label = f"# == {profile / 'cordis.patch.yml'}, patched by {overlay}\n"
    original = f"# == {profile / 'cordis.patch.yml'}\n"
    assert after.count(label) == 1 and after.count(extra) == 1
    assert after.replace(label, original).replace(extra, "") == before
    assert dump("--patch", overlay) == after and dump() == before
    print("standard: two fields only, cold dump identical, base unchanged", flush=True)
    # Feed the actual parsed dump entries into the isolated Session/engine harness.
    parse = """
const yaml = require(process.argv[1])
const rows = yaml.parse(require('fs').readFileSync(0, 'utf8'), {logLevel:'silent',uniqueKeys:true})
function one(rows,id) {
  const found = rows.filter(row=>row.id===id)
  if(found.length!==1 || found[0].disabled) throw Error(id)
  return found[0].config
}
const group = one(one(rows,'preset-standard').plugins,'compaction')
console.log(JSON.stringify({main:one(rows,'agent-default-model'),policy:one(group,'compaction-basic')}))
"""
    pair = subprocess.run([node, "-e", parse, modules / "yaml"], input=after.encode(),
                          env=env, cwd=root, capture_output=True, timeout=15, check=True)
    got = json.loads(pair.stdout)
    assert got == dict(main=main, policy=dict(policy, summarizationProvider="local-b", summarizationModel="summary-b"))
    fixture = root / "pair.json"
    fixture.write_bytes(pair.stdout)
    subprocess.run([node, engine, modules, fixture], env=env, cwd=root, timeout=15, check=True)
