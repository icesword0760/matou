use std::{io::Write, thread, time::Duration};

const GRACE: Duration = Duration::from_secs(30);
const DIAGNOSTIC: &str =
    "[quit-watchdog] desktop still running 30s after confirmed quit; terminating";

/// Independent of the GPUI message loop and its quit callback.
/// A normal process exit discards this detached thread without waiting for it.
pub(super) fn arm() {
    if let Err(error) = thread::Builder::new()
        .name("quit-watchdog".into())
        .spawn(|| {
            thread::sleep(GRACE);
            let _ = writeln!(std::io::stderr(), "{DIAGNOSTIC}");

            // Avoid re-entering normal process teardown if it is already blocked.
            #[cfg(windows)]
            unsafe {
                use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
                TerminateProcess(GetCurrentProcess(), 1);
            }
            std::process::exit(1);
        })
    {
        let _ = writeln!(
            std::io::stderr(),
            "[quit-watchdog] failed to start: {error}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{process::Command, time::Instant};

    #[test]
    fn allows_normal_exit_and_terminates_a_stalled_child() {
        const MODE: &str = "MATOU_TEST_QUIT_WATCHDOG_CHILD";
        if let Ok(mode) = std::env::var(MODE) {
            arm();
            // Even a normal shutdown can outlast the old three-second grace.
            thread::sleep(Duration::from_secs(if mode == "stall" { 40 } else { 4 }));
            return;
        }

        for mode in ["normal", "stall"] {
            let start = Instant::now();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "quit_watchdog::tests::allows_normal_exit_and_terminates_a_stalled_child",
                    "--nocapture",
                ])
                .env(MODE, mode)
                .output()
                .unwrap();
            let elapsed = start.elapsed();
            let stderr = String::from_utf8_lossy(&output.stderr);
            eprintln!("{mode}: {elapsed:?}, {}, stderr={stderr:?}", output.status);
            if mode == "normal" {
                assert!(output.status.success(), "{stderr}");
                assert!(!stderr.contains(DIAGNOSTIC));
                assert!(elapsed < GRACE);
            } else {
                assert_eq!(output.status.code(), Some(1), "{stderr}");
                assert_eq!(stderr.matches(DIAGNOSTIC).count(), 1);
                assert!(elapsed >= Duration::from_secs(30));
            }
        }
    }
}
