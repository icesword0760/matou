#[cfg(all(target_os = "macos", debug_assertions, feature = "conversation-fake"))]
#[path = "support/composer_check.rs"]
mod check;

#[cfg(all(target_os = "macos", debug_assertions, feature = "conversation-fake"))]
fn main() -> anyhow::Result<()> {
    anyhow::ensure!(
        std::env::args_os().skip(1).eq(["--check"]),
        "only --check, GUI disabled"
    );
    check::run()
}

#[cfg(not(all(target_os = "macos", debug_assertions, feature = "conversation-fake")))]
fn main() {
    eprintln!("requires macOS debug + conversation-fake, GUI disabled");
    std::process::exit(2);
}
