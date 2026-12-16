mod activity;
mod adapter;
mod permissions;
mod process;
pub mod protocol;
mod turn;

pub use adapter::ClaudeAdapter;
pub use process::ClaudeLaunch;

// The native journal records both cancel and deny as a user rejection.
pub(super) const CANCELLED_REQUEST: &str = "User cancelled the request";

#[cfg(test)]
pub(super) fn write_test_peer(root: &std::path::Path) -> std::ffi::OsString {
    // The test can run on a machine without the build host's checkout.
    for (name, data) in [
        ("fake-claude.cjs", include_str!("../../../tests/fixtures/claude/fake-claude.cjs")),
        ("protocol.json", include_str!("../../../tests/fixtures/claude/protocol.json")),
        ("lifecycle.json", include_str!("../../../tests/fixtures/claude/lifecycle.json")),
    ] {
        std::fs::write(root.join(name), data).unwrap();
    }
    root.join("fake-claude.cjs").into_os_string()
}
