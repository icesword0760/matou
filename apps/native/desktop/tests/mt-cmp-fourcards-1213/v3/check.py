"""Only headless policy decisions. No GUI entry in this diagnostic."""

import hashlib
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
v2 = runpy.run_path(str(HERE.parent / "isolated.py"))
require = v2["require"]
require(
    sys.platform == "darwin" and sys.flags.isolated and not sys.flags.optimize,
    "use python3 -I on Darwin",
)
require(sys.argv[1:] in ([], ["--check"]), "headless --check only")
os.umask(0o077)
v2["audit"](v2["generated"]())
require(
    v2["manifest"]()
    == json.loads(v2["regular"](v2["OUT"] / "manifest.json").read_text()),
    "v2 drift",
)
source = v2["regular"](HERE / "policy.c").read_bytes()
with tempfile.TemporaryDirectory(dir="/private/tmp", prefix="m4") as tmp:
    root = Path(tmp)
    for name in ("h", "t", "bin"):
        (root / name).mkdir()
    (root / "denied").write_bytes(b"synthetic")
    (root / "probe.c").write_bytes(source)
    exe = root / "bin/isolated_window"
    env = dict(
        HOME=str(root / "h"),
        TMPDIR=str(root / "t"),
        PATH="/usr/bin:/bin",
        CLANG_MODULE_CACHE_PATH=str(root / "t/modules"),
    )

    def sandbox(profile, args, timeout=15):
        subprocess.run(
            ["/usr/bin/sandbox-exec", "-p", profile, *args],
            env=env,
            cwd=root,
            check=True,
            timeout=timeout,
            stdin=subprocess.DEVNULL,
        )

    sandbox(
        "(version 1)(allow default)(deny network*)",
        [
            "/usr/bin/clang",
            "-Wall",
            "-Wextra",
            "-Werror",
            "probe.c",
            "-lsandbox",
            "-o",
            str(exe),
        ],
        60,
    )
    sha = hashlib.sha256(v2["regular"](exe).read_bytes()).hexdigest()
    print("fresh probe", sha, flush=True)
    common = f"""(version 1)
(deny default)
(allow sysctl-read)
(allow file-read* file-map-executable)
(deny file-read* file-map-executable (regex #"^/[^/]+"))
(allow file-read* file-map-executable (literal "{exe}") (subpath "/usr/lib")
       (subpath "/System/Library") (literal "/dev/null") (literal "/dev/urandom"))
(allow file-read-metadata (literal "/") (literal "/private") (literal "/private/tmp")
       (literal "{root}") (literal "{root}/bin"))
(allow process-exec (literal "{exe}"))"""

    def run(policy, role):
        require(
            hashlib.sha256(v2["regular"](exe).read_bytes()).hexdigest() == sha,
            "probe changed",
        )
        print(role, flush=True)
        target = exe
        if role == "runtime":
            target = root / "bin/matou-native-runtime"
            shutil.copyfile(exe, target)
            target.chmod(0o500)
            require(
                hashlib.sha256(v2["regular"](target).read_bytes()).hexdigest() == sha,
                "child probe changed",
            )
        sandbox(policy, [str(target), role])

    run(common + '\n(allow mach-lookup (global-name "test.matou.allowed"))', "control")
    runtime = v2["profile"]().replace("@PRIVATE@", tmp)
    display = (
        common + '\n(allow mach-lookup (global-name "com.apple.windowserver.active"))'
    )
    require((root / "denied").read_bytes() == b"synthetic", "sentinel missing")
    run(display, "display")
    run(runtime, "runtime")
require(not root.exists(), "probe cleanup failed")
print("removed", tmp)
print("policy probes only; GUI sealed")
