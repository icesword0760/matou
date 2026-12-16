"""One-shot read-only four-card snapshot, separate sandboxed executables."""

import hashlib, json, os, runpy, shutil, signal, subprocess, sys, tempfile, uuid
from pathlib import Path

HERE = Path(__file__).resolve().parent
v = runpy.run_path(str(HERE.parent / "isolated.py"))
require, regular = v["require"], v["regular"]
OUT = v["SRC"] / "target/m4-split"
HOST = v["HOST"]
VIEW = "desktop/examples/card_display.rs"
os.umask(0o077)
require(
    sys.platform == "darwin" and sys.flags.isolated and not sys.flags.optimize,
    "Darwin python3 -I required",
)


def build(pkg, flag, name):
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="m4") as tmp:
        env = v["base_env"]()
        home = Path(env["HOME"])
        env.update(
            HOME=tmp,
            TMPDIR=tmp,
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
        for package in ("matou-native-runtime", "matou-native-desktop"):
            args += ["--config", f"profile.dev.package.{package}.opt-level=0"]
        subprocess.run(
            args
            + [
                "build",
                "--offline",
                "--locked",
                "-j2",
                "--features",
                "conversation-fake",
                "-p",
                pkg,
                flag,
            ]
            + ([name] if name else []),
            cwd=OUT,
            env=env,
            check=True,
        )


def initial():
    require(OUT.resolve() == OUT and not OUT.exists(), "existing or unsafe build root")
    files = v["generated"]()
    OUT.mkdir()
    v["write"](OUT, files)


def once(text, old, new):
    require(text.count(old) == 1, "source mismatch " + old)
    return text.replace(old, new)


def common():
    files = v["generated"]()
    require(
        v["fingerprint"](files)
        == "2cc79fd96323326ae3bca1f1042af8023990707681b8553829eb72446fd8700d",
        "v2 source drift",
    )

    def cut(name, start, end, body):
        lines = files[name].decode().splitlines(True)
        files[name] = "".join(lines[: start - 1] + [body + "\n"] + lines[end:]).encode()

    mac = v["MAC"]
    cut(
        mac + "platform.rs",
        525,
        538,
        "    fn hide_other_apps(&self) {}\n    fn unhide_other_apps(&self) {}",
    )
    cut(
        mac + "window.rs",
        1053,
        1092,
        """    fn mouse_position(&self) -> Point<Pixels> { Default::default() }
    fn modifiers(&self) -> Modifiers { Default::default() }
    fn capslock(&self) -> Capslock { Capslock { on: false } }""",
    )
    cut(
        mac + "window.rs",
        865,
        909,
        """    pub fn ordered_windows() -> Vec<AnyWindowHandle> { Vec::new() }
    pub fn get_user_tabbing_preference() -> Option<UserTabbingPreference> { None }""",
    )
    name = "vendor/gpui/src/window.rs"
    s = once(
        files[name].decode(),
        "    fn present(&self) {",
        """    #[cfg(feature = "test-support")]
    /// Last painted selector center in this test window.
    pub fn preview_center(&self, name: &str) -> Option<Point<Pixels>> {
        self.rendered_frame.debug_bounds.get(name).map(|bounds|bounds.center())
    }
    /// Send a synthetic event only to this preview window.
    pub fn preview_dispatch(&mut self, event: PlatformInput, cx: &mut App) { self.dispatch_event(event,cx); }
    /// Whether the single preview submitted a frame to the platform.
    pub fn preview_presented(&self) -> bool { PREVIEW_DRAW.load(std::sync::atomic::Ordering::Acquire) }
    fn present(&self) {""",
    )
    s = once(
        s,
        "self.platform_window.draw(&self.rendered_frame.scene);",
        """self.platform_window.draw(&self.rendered_frame.scene);
        PREVIEW_DRAW.store(true, std::sync::atomic::Ordering::Release);""",
    )
    # GPUI reuses two frames. Old selectors must not survive a frame clear.
    s = once(s,"        self.element_states.clear();", """        self.element_states.clear();
        #[cfg(feature = "test-support")]
        self.debug_bounds.clear();""")
    files[name] = (
        s
        + "\nstatic PREVIEW_DRAW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);\n"
    ).encode()
    return files


def update(files):
    for key, data in files.items():
        p = OUT / key
        require(
            p.resolve() == p and (not p.exists() or p.stat().st_nlink == 1),
            "unsafe source",
        )
        if not p.exists() or p.read_bytes() != data:
            p.write_bytes(data)


def generated():
    files = common()
    guard = regular(HERE / "guard.rs.in").read_text()
    runtime = "runtime/src/bin/matou-native-runtime.rs"
    files[runtime] = (
        once(
            files[runtime].decode(),
            "fn main() -> Result<()> {",
            "fn main() -> Result<()> {\n    policy_check(false)?;",
        )
        + guard
    ).encode()
    old = files[HOST].decode()
    bridge = old[: old.index("use gpui::{")].replace("println!", "eprintln!")
    bridge = once(
        bridge,
        "fn run(gui: bool) -> Result<()> {",
        """fn main() -> Result<()> {
    ensure!(env::args_os().skip(1).eq(["--snapshot"]));
    policy_check(false)?;""",
    )
    bridge = once(bridge, "    verify_sandbox(root)?;", "")
    bridge = (
        bridge[: bridge.index("    let inspected =")]
        + """    let mut slots = vec![vec![serde_json::Value::Null;3];4];
    let result=inspect(&bridge,&home,&mut slots);
"""
        + bridge[bridge.index("    bridge.shutdown()?;") :]
    )
    bridge = once(bridge, "let ids = result?;", "let (ids,generation) = result?;")
    bridge = once(bridge, "for id in ids {", "for id in &ids {")
    bridge = once(
        bridge,
        "fn inspect(bridge: &RuntimeBridge, home: &Path)",
        "fn inspect(bridge: &RuntimeBridge, home: &Path, slots: &mut [Vec<serde_json::Value>])",
    )
    bridge = once(
        bridge,
        "                match update {",
        """                let k=match &update {
                    ConversationUpdate::State(_) => Some(0),
                    ConversationUpdate::Composer(ComposerUpdate::Catalog{..}) => Some(1),
                    ConversationUpdate::Composer(ComposerUpdate::Discovery{..}) => Some(2),
                    _ => None
                };
                if let Some(k)=k {slots[i][k]=serde_json::to_value(&update)?;}
                match update {""",
    )
    bridge = once(
        bridge,
        "}) && cards[0].models.is_some()",
        "}) && slots.iter().flatten().all(|v|!v.is_null()) && cards[0].models.is_some()",
    )
    bridge = once(
        bridge,
        "    Ok(())\n}",
        """    let wire=serde_json::to_vec(&(run.to_string(), generation, ids, slots))?;
    ensure!(wire.len()<=65536);
    std::io::Write::write_all(&mut std::io::stdout(),&wire)?;
    Ok(())
}""",
    )
    files[HOST] = (bridge + guard).encode()
    board = old[old.index("struct Board") : old.index("fn apply(")]
    board = once(board, "&RuntimeCommands", "&ReadOnly").replace(
        "离线模拟", "离线模拟 · 只读不派发"
    )
    display = (
        old[: old.index("fn run(")]
        + old[old.index("use gpui::{") : old.index("fn main()")]
    )
    search = old[
        old.index("    let (search,") : old.index(
            "    let (board, wiring) = app.update"
        )
    ]
    display = display.replace(
        "use matou_native_desktop::runtime_bridge::{\n    BridgeEvent, Command, ConnectionPhase, Event, LaunchOptions, RuntimeBridge,\n};",
        "",
    ).replace("runtime_bridge::RuntimeCommands,", "")
    files[VIEW] = (
        display
        + guard
        + board
        + once(
            regular(HERE / "display.rs.in").read_text(), "    // SEARCH_CHECK", search
        )
    ).encode()
    for path in [v["MAC"] + "window.rs", v["MAC"] + "platform.rs", VIEW]:
        for forbidden in (
            "orderedWindows",
            "hideOtherApplications:",
            "unhideAllApplications:",
            "mouseLocationOutsideOfEventStream",
            "class!(NSEvent), modifierFlags",
            "CGWindowList",
            "CGEventPost",
            "CGEventTap",
            "generalPasteboard",
            "registerForDraggedTypes",
            "draggingPasteboard",
            "NSOpenPanel",
            "openURL:",
        ):
            require(
                forbidden.encode() not in files[path],
                "unsafe " + path + " " + forbidden,
            )
    require(
        b"RuntimeBridge" not in files[VIEW] and b"Application::new" not in files[HOST],
        "role confusion",
    )
    return files


def compile_all():
    files = generated()
    update(files)
    build("matou-native-runtime", "--bin", "matou-native-runtime")
    for example in ["isolated_window", "card_display"]:
        build("matou-native-desktop", "--example", example)


def products():
    debug = OUT / "target/debug"
    return {
        "node": Path(shutil.which("node")).resolve(),
        "matou-native-runtime": debug / "matou-native-runtime",
        "isolated_window": debug / "examples/isolated_window",
        "card_display": debug / "examples/card_display",
    }


def manifest():
    files = generated()
    require(OUT.resolve() == OUT and OUT.stat().st_mode & 0o077 == 0, "unsafe copy")
    for key, data in files.items():
        require(regular(OUT / key).read_bytes() == data, "drift " + key)
    for name in ("desktop", "runtime", "vendor", "terminal", "core"):
        for p in (OUT / name).rglob("*"):
            require(
                not p.is_symlink() and (p.is_dir() or str(p.relative_to(OUT)) in files),
                "unexpected " + str(p),
            )
    return dict(
        scripts=script_hashes(),
        source=v["PIN"],
        copy=v["fingerprint"](files),
        binaries=v["hashes"]({k: v["binary"](p) for k, p in products().items()}),
    )


def script_hashes():
    return v["hashes"](
        {
            str(p.relative_to(HERE.parent)): regular(p).read_bytes()
            for p in [
                HERE / "preview.py",
                HERE.parent / "isolated.py",
                HERE.parent / "v3/check.py",
                HERE.parent / "v3/policy.c",
            ]
        }
    )


def seal():
    import difflib

    before = v["source"]()
    with (OUT / "changes.diff").open("w") as log:
        for name, data in generated().items():
            if before.get(name) != data:
                log.writelines(
                    difflib.unified_diff(
                        before.get(name, b"").decode().splitlines(True),
                        data.decode().splitlines(True),
                        "original/" + name,
                        "split/" + name,
                    )
                )
    with (OUT / "manifest.json").open("x") as f:
        json.dump(manifest(), f, indent=2)


def policies(back, screen):
    base = str(back.resolve())
    view = str(screen.resolve())
    import re

    for path in (base, view):
        require(
            re.fullmatch("/private/tmp/m4[a-zA-Z0-9]{6}", path), "unsafe staging path"
        )
    policy = once(
        v["profile"]().replace(str(v["OUT"]), str(OUT)).replace("@PRIVATE@", base),
        "(allow process-exec",
        f'(allow process-exec (literal "{base}/bin/isolated_window")',
    )
    # Copy the tested display profile verbatim from the pinned v3 harness.
    text = regular(HERE.parent / "v3/check.py").read_text()
    template = text.split('common = f"""')[1].split('"""')[0]
    display = template.format(root=view, exe=view + "/bin/card_display")
    display += '\n(allow mach-lookup (global-name "com.apple.windowserver.active"))'
    require(
        "mach-lookup" not in policy and display.count("mach-lookup") == 1,
        "service change",
    )
    return policy, display


def gone(group):
    try:
        os.killpg(group, 0)
        return False
    except ProcessLookupError:
        return True


def supervise(root, cmd, env, policy, data=None, timeout=40, stall=False):
    import time

    p = subprocess.Popen(
        ["/usr/bin/sandbox-exec", "-p", policy, *cmd],
        env=env,
        cwd=root,
        start_new_session=True,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    try:
        if stall:
            # Withhold the only input frame and keep the write end open.
            try:
                p.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                return None
            raise SystemExit("display exited before timeout")
        out, err = p.communicate(input=data, timeout=timeout)
        return p.returncode, out, err.decode(errors="replace")
    finally:
        if not gone(p.pid):
            try:
                os.killpg(p.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                p.wait(timeout=2)
            except subprocess.TimeoutExpired:
                pass
            if not gone(p.pid):
                try:
                    os.killpg(p.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
        p.wait(timeout=3)
        for pipe in (p.stdin, p.stdout, p.stderr):
            pipe.close()
        for _ in range(50):
            if gone(p.pid):
                break
            time.sleep(0.02)
        require(gone(p.pid), "group remained")
        print("reaped", p.pid, flush=True)


def roots():
    return Path(
        subprocess.check_output(
            ["/usr/bin/mktemp", "-d", "/tmp/m4XXXXXX"], env={}, text=True
        ).strip()
    )


def stage(root, paths, hashes):
    for name in ("bin", "h", "t"):
        (root / name).mkdir()
    (root / "bin/denied").write_bytes(b"synthetic")
    for key in paths:
        p = root / "bin" / key
        with p.open("xb") as f:
            f.write(v["binary"](products()[key]))
            os.fchmod(f.fileno(), 0o500)
    expected = {k: hashes[k] for k in paths}
    verify = lambda: v["verify_stage"](root, expected)
    verify()
    for key in paths:
        p = root / "bin" / key
        saved = root / "saved"
        p.rename(saved)
        p.symlink_to(saved)
        v["rejected"](verify, "unsafe file")
        p.unlink()
        p.write_bytes(b"replacement")
        p.chmod(0o500)
        v["rejected"](verify, "replaced " + key)
        saved.replace(p)
    verify()
    return verify


def preview(gui):
    recorded = json.loads(regular(OUT / "manifest.json").read_text())
    require(recorded == manifest(), "manifest drift")
    subprocess.run(
        ["/usr/bin/python3", "-I", str(HERE.parent / "v3/check.py"), "--check"],
        check=True,
        env=v["base_env"](),
        timeout=100,
    )
    back = roots()
    try:
        screen = roots()
        try:
            run(back, screen, recorded, gui)
        finally:
            shutil.rmtree(screen)
            require(not screen.exists(), "display root retained")
            print("removed", screen)
    finally:
        shutil.rmtree(back)
        require(not back.exists(), "bridge root retained")
        print("removed", back)


def run(back, screen, recorded, gui):
    runtime_policy, display_policy = policies(back, screen)
    hashes = recorded["binaries"]
    check_back = stage(
        back, ["matou-native-runtime", "node", "isolated_window"], hashes
    )
    check_screen = stage(screen, ["card_display"], hashes)
    nonce = str(uuid.uuid4())

    def env(root):
        return dict(
            HOME=str(root / "h"),
            TMPDIR=str(root / "t"),
            PATH=str(root / "bin"),
            MATOU_FOURCARDS_RUN=nonce,
        )

    def backend(reason=None, **override):
        check_back()
        flags = env(back)
        flags.update(
            MATOU_PREVIEW="1",
            MATOU_DISABLE_LIVE_EGRESS="1",
            MATOU_FOURCARDS="unseeded",
            MATOU_CONVERSATION_FIXTURES="1",
            MATOU_TEST_COMPOSER_CLI="1",
            MATOU_COMPOSER_V1="1",
        )
        flags.update(override)
        code, out, err = supervise(
            back,
            [str(back / "bin/isolated_window"), "--snapshot"],
            flags,
            runtime_policy,
        )
        print(err, flush=True)
        if reason:
            require(code > 0 and reason in err and not out, "negative " + reason)
            return
        require(
            code == 0
            and err.count("display=false") == 2
            and err.count("bodies=0") == 4
            and "runtime PID=0, supervisor joined" in err
            and 0 < len(out) <= 65536,
            "snapshot failed",
        )
        return out

    child = [
        str(back.resolve() / "bin/matou-native-runtime"),
        "--data-root",
        str(back / "h/data"),
        "--workspace",
        str(back / "h/workspace"),
        "--shell-home",
        str(back / "h"),
        "--shell",
        "/usr/bin/true",
    ]
    code, out, err = supervise(back, child, env(back), runtime_policy)
    require(
        code > 0
        and not out
        and "display=false" in err
        and "missing isolation flag" in err,
        "runtime negative: " + err,
    )
    print("runtime rejected missing flags")
    backend("missing isolation flag", MATOU_PREVIEW="0")
    backend("missing isolation flag", MATOU_DISABLE_LIVE_EGRESS="0")
    backend("unexpected environment", MATOU_TEST_PRIMARY_MODEL="synthetic")
    occupied = back / "h/occupied"
    occupied.touch()
    backend("nonempty")
    occupied.unlink()
    wire = backend()
    packet = json.loads(wire)
    require(packet[0] == nonce and len(set(packet[2])) == 4, "snapshot identity")
    check_screen()
    display_env = dict(env(screen), MATOU_CARD_IDS=",".join(packet[2]))
    cmd = str(screen.resolve() / "bin/card_display")

    def display(data, reason=None, mode="--check"):
        check_screen()
        code, out, err = supervise(
            screen,
            [cmd, mode],
            display_env,
            display_policy,
            data,
            210 if mode == "--gui" else 20,
        )
        print(err, out.decode(errors="replace"), flush=True)
        require("display=true" in err, "missing display policy")
        if reason:
            require(
                code > 0 and reason in err and not out, "failed rejection " + reason
            )
            return
        required = [b"menu=1 cancel=1 focus=1", b"cards=4 catalogs=4 dispatch=0"]
        required += (
            [b"created=1", b"present=1", b"closed=1"]
            if mode == "--gui"
            else [b"headless", b"synthetic search copy/cut/paste kept selection"]
        )
        require(
            code == 0 and all(out.count(t) == 1 for t in required), "incomplete display"
        )

    # A missing display exception must be caught before any window or input.
    no_display = once(
        display_policy,
        '(allow mach-lookup (global-name "com.apple.windowserver.active"))',
        "",
    )
    code, out, err = supervise(screen, [cmd, "--check"], display_env, no_display, wire)
    require(
        code > 0 and not out and "wrong service policy" in err,
        "unsealed display policy",
    )
    print("missing active rejected")
    display(b"", "pipe length")
    display(wire[:1], "EOF")
    display(b"x" * 65537, "pipe length")
    for slot, reason in [(0, "wrong round"), (2, "wrong card"), (3, "wrong provider")]:
        bad = json.loads(wire)
        if slot == 0:
            bad[0] = str(uuid.uuid4())
        elif slot == 2:
            bad[2][0] = str(uuid.uuid4())
        else:
            bad[3].reverse()
        display(json.dumps(bad).encode(), reason)
    supervise(
        screen, [cmd, "--check"], display_env, display_policy, timeout=2, stall=True
    )
    print("stalled pipe timeout reaped")
    display(wire)
    if gui:
        require(recorded == manifest(), "post-check drift")
        display(wire, mode="--gui")


if __name__ == "__main__":
    mode = sys.argv[1:] or ["--check"]
    require(mode in (["--build"], ["--check"], ["--gui"]), "one mode only")
    if mode == ["--build"]:
        initial()
        compile_all()
        seal()
    else:
        preview(mode == ["--gui"])
