#[cfg(all(unix, debug_assertions, feature = "conversation-fake"))]
fn check_private_run(options: &LaunchOptions) -> Result<()> {
    use anyhow::ensure;
    use std::{fs, os::unix::fs::MetadataExt, path::PathBuf};
    ensure!(
        matches!(
            std::env::var("MATOU_FOURCARDS").as_deref(),
            Ok("1" | "unseeded")
        ),
        "missing isolation flag"
    );
    for key in [
        "MATOU_DISABLE_LIVE_EGRESS",
        "MATOU_CONVERSATION_FIXTURES",
        "MATOU_TEST_COMPOSER_CLI",
        "MATOU_COMPOSER_V1",
    ] {
        ensure!(
            std::env::var(key).as_deref() == Ok("1"),
            "missing isolation flag"
        );
    }
    for key in ["MATOU_TEST_PRIMARY_MODEL", "MATOU_TEST_ACP_MODEL"] {
        ensure!(std::env::var_os(key).is_none(), "unexpected override");
    }
    let home = PathBuf::from(std::env::var("HOME")?);
    let base = home.parent().context("private home")?;
    ensure!(
        base.parent() == Some(std::path::Path::new("/tmp"))
            && base
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("m4")
            && home == base.join("h")
            && std::env::temp_dir() == base.join("t")
            && options.data_root == home.join("data")
            && options.workspace == home.join("workspace")
            && options.shell_home == home
            && options.shell == std::path::Path::new("/usr/bin/true"),
        "wrong private root"
    );
    for p in [base, &home, &base.join("t")] {
        let m = fs::symlink_metadata(p)?;
        ensure!(
            m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0,
            "unsafe directory"
        );
    }
    let marker = home.join(".fourcards");
    let run = uuid::Uuid::parse_str(&std::env::var("MATOU_FOURCARDS_RUN")?)?;
    let owner = format!("{}-{run}", unsafe { libc::getppid() });
    if fs::read_dir(&home)?.next().is_none() {
        use std::io::Write;
        fs::File::create_new(marker)?.write_all(owner.as_bytes())?;
    } else {
        for p in [&options.data_root, &options.workspace] {
            let m = fs::symlink_metadata(p)?;
            ensure!(
                m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0,
                "unsafe reconnect"
            );
        }
        ensure!(
            fs::symlink_metadata(&marker)?.is_file() && fs::read_to_string(marker)? == owner,
            "foreign run"
        );
    }
    Ok(())
}
