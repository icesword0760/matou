"""Darwin only. Run with /usr/bin/python3 -I. All generated files stay under target."""

import hashlib, json, os, platform, re, shutil, subprocess, sys, tempfile, uuid
from pathlib import Path

HERE = Path(__file__).resolve().parent
SRC = HERE.parents[2]
TEST = HERE.relative_to(SRC)
OUT = SRC / "target/m4-isolated-v2"
MAC = "vendor/gpui/src/platform/mac/"
DESK = "desktop/src/"
FIX = (
    "claude/fake-claude.cjs",
    "codex/fake-codex.cjs",
    "dsh/fake-dsh.cjs",
    "composer-acp.cjs",
    "codex/handshake.json",
    "codex/approvals.json",
    "codex/questions.json",
    "codex/lifecycle.json",
    "claude/protocol.json",
    "claude/lifecycle.json",
)
HOST = "desktop/examples/isolated_window.rs"
BASE = "desktop/examples/support/composer_check.rs"
PREVIEW = TEST / "preview.sh"
PIN = "6ba340e35e6decca77cfb43a089e4a0711a9babdc4022cac2600c4374dc8dc4c"


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def regular(path):
    require(
        path.resolve() == path and path.is_file() and path.stat().st_nlink == 1,
        f"unsafe file {path}",
    )
    return path


def digest(data):
    return hashlib.sha256(data).hexdigest()


def inventory():
    pkg = (
        "terminal/vendor/ghostty-vt/macos-"
        + {"arm64": "aarch64", "x86_64": "x86_64"}[platform.machine()]
    )
    names = [
        "desktop/tests/support/dag_window_probe.rs",
        "runtime/tests/antigravity_protocol_contract.rs",
        "runtime/tests/antigravity_adapter_contract.rs",
        "Cargo.lock",
        "Cargo.toml",
        "vendor/gpui/README.md",
        "terminal/native/ghostty_shim.c",
        pkg + "/lib/libmatou-ghostty-vt.a",
        BASE,
        "desktop/examples/composer_preview.rs",
        str(PREVIEW),
    ]
    for p in ["core", "terminal", "desktop", "runtime", "vendor/gpui"]:
        names.extend([p + "/Cargo.toml", p + "/build.rs"])
    names.extend("runtime/tests/fixtures/" + s for s in FIX)
    paths = ["core/assets", "core/schema", "desktop/assets", "runtime/control-assets"]
    for p in (
        paths
        + [
            p + "/src"
            for p in ("desktop", "runtime", "vendor/gpui", "core", "terminal")
        ]
        + [pkg + "/include"]
    ):
        folder = SRC / p
        require(folder.resolve() == folder and folder.is_dir(), p)
        for f in folder.rglob("*"):
            require(not f.is_symlink(), f"symlink {f}")
            if f.is_file() and f.name != ".DS_Store":
                require(
                    f.suffix
                    in (
                        ".rs",
                        ".h",
                        ".inc",
                        ".metal",
                        ".wgsl",
                        ".hlsl",
                        ".json",
                        ".svg",
                        ".png",
                        ".matouskin",
                        ".md",
                        ".mjs",
                        ".js",
                        ".sh",
                        ".ttf",
                        ".otf",
                        ".ico",
                        ".icns",
                        ".plist",
                        ".c",
                        ".toml",
                    ),
                    str(f),
                )
                names.append(str(f.relative_to(SRC)))
    return {s: regular(SRC / s).read_bytes() for s in sorted(names)}


def hashes(files):
    return {s: digest(data) for s, data in files.items()}


def fingerprint(files):
    return digest(json.dumps(hashes(files), sort_keys=True).encode())


def source():
    files = inventory()
    require(fingerprint(files) == PIN, "source version mismatch")
    return files


def write(base, files):
    for s, data in files.items():
        p = base / s
        p.parent.mkdir(parents=True, exist_ok=True)
        with p.open("xb") as f:
            f.write(data)


def base_env():
    home = Path.home()
    return dict(
        HOME=str(home),
        PATH=str(home / ".cargo/bin")
        + ":"
        + str(Path(shutil.which("node")).parent)
        + ":/usr/bin:/bin:/usr/sbin:/sbin",
    )


def baseline():
    files = source()
    require(not OUT.exists() and OUT.resolve() == OUT, "unsafe target")
    OUT.mkdir(mode=0o700)
    write(OUT, files)
    subprocess.run(
        ["/bin/bash", str(PREVIEW), "--check"], cwd=OUT, env=base_env(), check=True
    )


def generated():
    files = source()

    # All ranges are inclusive in the pinned source, before any edits.
    def patch(name, spans):
        lines = files[name].decode().splitlines(True)
        end = len(lines) + 1
        for start, stop, replacement in reversed(spans):
            stop = stop or len(lines)
            require(0 < start <= stop < end, f"range {name}:{start}")
            lines[start - 1 : stop] = [replacement + "\n"]
            end = start
        files[name] = "".join(lines).encode()

    cancel = "        let (tx, rx) = oneshot::channel(); let _ = tx.send(Ok(None)); rx"
    deny = '        Task::ready(Err(anyhow!("disabled in isolated window")))'
    patch(
        MAC + "platform.rs",
        [
            (20, 22, "        NSEventModifierFlags, NSMenu, NSMenuItem, NSWindow,"),
            (72, 72, ""),
            (142, 145, ""),
            (165, 167, ""),
            (
                190,
                190,
                """        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| unsafe {
            build_classes();
            super::window::build_classes();
        });
        let dispatcher = Arc::new(MacDispatcher);""",
            ),
            (207, 209, ""),
            (225, 237, ""),
            (
                343,
                345,
                "                        Some(crate::OsAction::Cut | crate::OsAction::Copy | crate::OsAction::Paste) => return NSMenuItem::separatorItem(nil),",
            ),
            (526, 561, ""),
            (648, 655, "    }"),
            (658, 703, deny),
            (707, 707, ""),
            (714, 757, cancel),
            (765, 829, cancel),
            (837, 854, "    }"),
            (857, 872, "    }"),
            (1028, 1100, "    }"),
            (1103, 1136, "        None"),
            (1140, 1179, deny + "\n    }"),
            (1181, 1224, "        Task::ready(Ok(None))\n    }"),
            (1226, 1241, deny),
            (1245, 1353, ""),
            (1447, 1469, ""),
            (1575, None, ""),
        ],
    )
    patch(
        MAC + "window.rs",
        [
            (105, 106, "pub(super) unsafe fn build_classes() {"),
            (337, 356, ""),
            (674, 678, ""),
            (2369, 2438, ""),
            (2473, 2476, ""),
        ],
    )
    patch(
        DESK + "terminal_input.rs",
        [(20, 53, "    None\n}"), (55, 118, "    None\n}"), (232, None, "")],
    )
    patch(
        DESK + "rename_input.rs",
        [(807, 822, '            "c" | "x" | "v" if shortcut => {}')],
    )
    patch(
        DESK + "conversation_view/composer/copy.rs",
        [(160, 170, "        let requested = false;")],
    )
    patch(
        DESK + "conversation_view/composer/materials.rs",
        [(97, 101, "        surface"), (104, 147, "")],
    )
    patch(
        DESK + "conversation_materials.rs",
        [
            (135, 135, "        None"),
            (143, 151, "        None"),
            (257, 262, "        surface"),
        ],
    )
    patch(DESK + "skin_settings.rs", [(2765, 2819, "    Task::ready(Ok(None))")])
    patch(DESK + "system_notifications.rs", [(435, 451, "")])
    patch(
        "runtime/src/bin/matou-native-runtime.rs",
        [
            (
                13,
                31,
                """    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    anyhow::ensure!(args.len() == 8 && args[0]=="--data-root" && args[2]=="--workspace"
        && args[4]=="--shell-home" && args[6]=="--shell","isolated runtime arguments");
    let options = LaunchOptions::from_args(args).context("private options")?;
    let probe = options.shell_home.parent().context("private root")?.join("bin/denied");
    anyhow::ensure!(matches!(std::fs::File::open(probe), Err(e) if e.kind()==std::io::ErrorKind::PermissionDenied),
        "missing inherited sandbox");
    eprintln!("child denied synthetic file");
    check_private_run(&options).context("private guard")?;""",
            )
        ],
    )
    require(
        files[DESK + "conversation_view/composer/events.rs"].count(
            b"RenameInput::session_loader_search("
        )
        == 1,
        "skill search binding",
    )
    require(
        files[DESK + "rename_input.rs"].count(b'"c" | "x" | "v" if shortcut => {}')
        == 1,
        "editor binding",
    )
    for s, data in files.items():
        if s.startswith((MAC, DESK)) and s.endswith(".rs"):
            require(
                not re.search(
                    rb"generalPasteboard|registerForDraggedTypes|draggingPasteboard|pasteboardWithUniqueName|NS(?:Open|Save)Panel|openURL:|\.dataForType\(",
                    data,
                ),
                s,
            )

    def replace(text, old, new):
        require(text.count(old) == 1, old)
        return text.replace(old, new)

    check = files[BASE].decode()
    check = (
        check[check.index("use anyhow") : check.index("fn isolate(")]
        + check[check.index("pub fn run()") :]
    )
    check = replace(check, "pub fn run()", "fn run(gui: bool)")
    check = replace(
        check, 'bin.join("composer_preview")', 'bin.join("isolated_window")'
    )
    check = replace(check, "    isolate(root)?;", "    verify_sandbox(root)?;")
    check = replace(
        check,
        "let result = inspect(&bridge, &home);",
        """let inspected = inspect(&bridge, &home);
        if gui {
            if let Ok((ids, generation)) = inspected {
                return foreground(bridge, ids, generation);
            }
        }
    let result = inspected.and_then(|(ids, generation)| {
        headless(&bridge, &ids, generation)?;
        Ok(ids)
    });""",
    )
    check = replace(check, "Result<Vec<String>>", "Result<(Vec<String>, u64)>")
    check = replace(check, "return Ok(ids);", "return Ok((ids, g));")
    check = replace(
        check, "fs::read_dir(&bin)?.count() == 3", "fs::read_dir(&bin)?.count() == 4"
    )
    files[HOST] = check.encode() + regular(HERE / "window.rs.in").read_bytes()
    files[HOST] += ('\nconst POLICY: &str = r###"' + profile() + '"###;\n').encode()
    return files


def audit(files):
    require(
        OUT.resolve() == OUT and OUT.stat().st_mode & 0o077 == 0,
        "unsafe build directory",
    )
    require((OUT / "target").resolve() == OUT / "target", "linked target")
    for p in (
        entry
        for top in OUT.iterdir()
        if top.name != "target"
        for entry in (
            [top] if not top.is_dir() or top.is_symlink() else [top, *top.rglob("*")]
        )
    ):
        require(not p.is_symlink(), f"link {p}")
        if not p.is_dir() and p not in (OUT / "manifest.json", OUT / "changes.diff"):
            require(str(p.relative_to(OUT)) in files, f"unexpected {p}")
    for s, data in files.items():
        require(regular(OUT / s).read_bytes() == data, f"drift {s}")


def compile_copy():
    import difflib

    before, after = source(), generated()
    audit(before)
    with (OUT / "changes.diff").open("x") as log:
        for name, data in after.items():
            if before.get(name) == data:
                continue
            print("isolated change", name)
            log.writelines(
                difflib.unified_diff(
                    before.get(name, b"").decode().splitlines(True),
                    data.decode().splitlines(True),
                    "original/" + name,
                    "isolated/" + name,
                )
            )
            (OUT / name).write_bytes(data)
    audit(after)
    cargo_build()


def cargo_build():
    audit(generated())
    env = base_env()
    with tempfile.TemporaryDirectory(prefix="m4", dir="/tmp") as work:
        home = Path(env["HOME"])
        env.update(
            HOME=work,
            TMPDIR=work,
            CARGO_HOME=str(home / ".cargo"),
            RUSTUP_HOME=str(home / ".rustup"),
            CARGO_NET_OFFLINE="true",
            CARGO_TARGET_DIR=str(OUT / "target"),
        )
        args = [
            "/usr/bin/sandbox-exec",
            "-p",
            "(version 1)(allow default)(deny network*)",
            "cargo",
        ]
        for pkg in ("matou-native-runtime", "matou-native-desktop"):
            for option in ["opt-level=0", "incremental=true"]:
                args += ["--config", "profile.dev.package." + pkg + "." + option]
        args += [
            "build",
            "--offline",
            "--locked",
            "-j2",
            "--features",
            "conversation-fake",
        ]
        for pkg, flag, name in [
            ("matou-native-runtime", "--bin", "matou-native-runtime"),
            ("matou-native-desktop", "--example", "isolated_window"),
        ]:
            subprocess.run(args + ["-p", pkg, flag, name], cwd=OUT, env=env, check=True)
    audit(generated())
    with (OUT / "manifest.json").open("x") as f:
        json.dump(manifest(), f, indent=2)


def products():
    debug = OUT / "target/debug"
    return {
        "node": Path(shutil.which("node")).resolve(),
        "isolated_window": debug / "examples/isolated_window",
        "matou-native-runtime": debug / "matou-native-runtime",
    }


def binary(path):
    # Cargo may hard-link the final output into deps. Never stage a link.
    require(
        path.resolve() == path and path.is_file() and os.access(path, os.X_OK),
        str(path),
    )
    return path.read_bytes()


def manifest():
    return dict(
        original=PIN,
        generated=fingerprint(generated()),
        script=digest(regular(HERE / "isolated.py").read_bytes()),
        binaries=hashes({k: binary(v) for k, v in products().items()}),
    )


def profile():
    base = "@PRIVATE@"
    fixture = str(OUT / "runtime/tests/fixtures")
    require(
        re.fullmatch(r"/[A-Za-z0-9_./-]+", fixture),
        "unsafe policy path",
    )
    # Preserve anonymous IPC pipes. No named user paths except the exact fixture set.
    literals = " ".join(f'(literal "{fixture}/{s}")' for s in FIX)
    parents = " ".join(f'(literal "{p}")' for p in Path(fixture).parents)
    return f"""(version 1)
(deny default)
(allow process-fork sysctl-read)
(allow file-read* file-map-executable)
(deny file-read* file-map-executable (regex #"^/[^/]+"))
(allow file-read-metadata (subpath "/System/Library") (subpath "/usr/lib"))
(allow file-read* file-map-executable
  (subpath "/System/Library") (subpath "/usr/lib") (subpath "/usr/share")
  (subpath "/private/var/db/timezone") (literal "/dev/null") (literal "/dev/random")
  (literal "/dev/urandom") (literal "/usr/bin/true") (literal "/tmp")
  (literal "{base}") (literal "{base}/bin") (subpath "{base}/h") (subpath "{base}/t")
  (literal "{base}/bin/isolated_window") (literal "{base}/bin/matou-native-runtime")
  (literal "{base}/bin/node"))
(allow file-read-metadata (literal "/") (literal "/private") (literal "/private/tmp") (literal "/usr") (literal "/System") (literal "/dev") (literal "/etc") (literal "/var")
  (subpath "{fixture}") {parents})
(allow file-read-data {literals})
(allow file-write* (literal "/dev/null") (subpath "{base}/h") (subpath "{base}/t"))
(allow process-exec
  (literal "{base}/bin/matou-native-runtime") (literal "{base}/bin/node") (literal "/usr/bin/true"))
(allow network* (local unix-socket (subpath "{base}")) (remote unix-socket (subpath "{base}")))
(allow signal (target self) (target children))"""


def verify_stage(root, expected):
    require(
        not root.is_symlink()
        and root.stat().st_uid == os.getuid()
        and root.stat().st_mode & 0o077 == 0,
        "unsafe staging",
    )
    require(
        set(p.name for p in (root / "bin").iterdir()) == set(expected) | {"denied"},
        "unexpected staged file",
    )
    for name, sha in expected.items():
        f = regular(root.resolve() / "bin" / name)
        require(
            digest(f.read_bytes()) == sha and f.stat().st_mode & 0o777 == 0o500,
            "replaced " + name,
        )


def rejected(fn, reason):
    try:
        fn()
    except SystemExit as error:
        require(reason in str(error), str(error))
        print("rejected:", reason)
        return
    raise SystemExit("expected rejection " + reason)


def launch(mode):
    audit(generated())
    recorded = json.loads(regular(OUT / "manifest.json").read_text())
    require(recorded == manifest(), "product or configuration changed")
    root = Path(
        subprocess.check_output(
            ["/usr/bin/mktemp", "-d", "/tmp/m4XXXXXX"], env={}, text=True
        ).strip()
    )
    try:
        for name in ("h", "t", "bin"):
            (root / name).mkdir(mode=0o700)
        for name, path in products().items():
            with (root / "bin" / name).open("xb") as f:
                f.write(binary(path))
                os.fchmod(f.fileno(), 0o500)
        (root / "bin/denied").write_text("synthetic")
        expected = recorded["binaries"]
        verify_stage(root, expected)
        env = dict(
            HOME=str(root / "h"),
            TMPDIR=str(root / "t"),
            PATH=str(root / "bin"),
            MATOU_FOURCARDS="unseeded",
            MATOU_FOURCARDS_RUN=str(uuid.uuid4()),
            MATOU_PREVIEW="1",
            MATOU_DISABLE_LIVE_EGRESS="1",
            MATOU_COMPOSER_V1="1",
            MATOU_CONVERSATION_FIXTURES="1",
            MATOU_TEST_COMPOSER_CLI="1",
        )

        def invoke(reason=None, overrides=None):
            verify_stage(root, expected)
            flags = dict(env, **(overrides or {}))
            base = str(root.resolve())
            require(
                re.fullmatch("/private/tmp/m4[a-zA-Z0-9]{6}", base),
                "invalid staging path",
            )
            cmd = [str(root / "bin/isolated_window"), mode]
            result = subprocess.run(
                cmd,
                env=flags,
                cwd=root,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
            )
            print("exit", result.returncode, result.stdout, flush=True)
            if reason:
                require(
                    result.returncode > 0 and reason in result.stdout,
                    "negative failed " + reason,
                )
            else:
                require(
                    result.returncode == 0
                    and result.stdout.count("bodies=0") == 4
                    and "sandbox denied synthetic file" in result.stdout
                    and "child denied synthetic file" in result.stdout
                    and "synthetic search copy/cut/paste kept selection"
                    in result.stdout
                    and "catalog mask=15 draw=1" in result.stdout
                    and "supervisor joined" in result.stdout,
                    "incomplete isolated check",
                )

        if mode == "--check":
            for name in expected:
                p = root / "bin" / name
                saved = root / "saved"
                p.rename(saved)
                p.symlink_to(saved)
                rejected(lambda: verify_stage(root, expected), "unsafe file")
                p.unlink()
                p.write_bytes(b"synthetic replacement")
                p.chmod(0o500)
                rejected(lambda: verify_stage(root, expected), "replaced " + name)
                saved.replace(p)
            invoke("missing isolation flag", dict(MATOU_PREVIEW="0"))
            invoke("missing isolation flag", dict(MATOU_DISABLE_LIVE_EGRESS="0"))
            invoke("unexpected environment", dict(MATOU_TEST_PRIMARY_MODEL="synthetic"))
            occupied = root / "h/occupied"
            occupied.touch()
            invoke("nonempty")
            occupied.unlink()
        invoke()
    finally:
        shutil.rmtree(root)
        require(not root.exists(), "cleanup failed")
        print("removed", root)


if __name__ == "__main__":
    os.umask(0o077)
    require(
        sys.platform == "darwin" and sys.flags.isolated and not sys.flags.optimize,
        "use /usr/bin/python3 -I on macOS",
    )
    mode = sys.argv[1:] or ["--check"]
    require(mode in (["--build"], ["--check"], ["--gui"]), "one explicit mode only")
    if mode == ["--build"]:
        baseline()
        compile_copy()
    else:
        launch(mode[0])
