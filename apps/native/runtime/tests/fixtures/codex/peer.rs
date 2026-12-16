// A cross-built test binary cannot read the build host's checkout. Keep the
// simulated peer and its relative imports in the owning test's private root.
fn write_codex_peer(root: &std::path::Path) -> std::io::Result<std::ffi::OsString> {
    let dir = root.join("codex-fixture");
    std::fs::create_dir_all(&dir)?;
    for (name, body) in [
        ("fake-codex.cjs", include_str!("fake-codex.cjs")),
        ("handshake.json", include_str!("handshake.json")),
        ("approvals.json", include_str!("approvals.json")),
        ("questions.json", include_str!("questions.json")),
        ("lifecycle.json", include_str!("lifecycle.json")),
    ] {
        std::fs::write(dir.join(name), body)?;
    }
    Ok(dir.join("fake-codex.cjs").into_os_string())
}
