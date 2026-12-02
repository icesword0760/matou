use std::{
    ffi::OsStr,
    fs::{File, OpenOptions},
    io::Read,
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use matou_native_core::pty::ShellLaunch;
use serde_json::Value;

const MAX_STATE_BYTES: u64 = 256 * 1024;
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn resume_target(launch: &ShellLaunch) -> Option<&str> {
    if launch.argv.iter().any(|arg| arg == "--fork-session") {
        return None;
    }
    let target = &launch.argv.windows(2).find(|pair| pair[0] == "--resume")?[1];
    (target.len() == 36 && uuid::Uuid::parse_str(target).is_ok()).then_some(target.as_str())
}

pub(crate) fn job_for_resume(launch: &ShellLaunch, target: &str) -> Option<String> {
    let config = crate::owner::claude_config_dir_for(&launch.cwd, &launch.env)?;
    unique_job(&config, target)
}

fn unique_job(config: &Path, target: &str) -> Option<String> {
    let jobs = config.canonicalize().ok()?.join("jobs");
    if jobs.canonicalize().ok().as_ref() != Some(&jobs) {
        return None;
    }
    let mut matched = None;
    for entry in jobs.read_dir().ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let Some(id) = name.to_str().filter(|id| {
            id.len() == 8
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }) else {
            continue;
        };
        if !entry.file_type().ok()?.is_dir() {
            continue;
        }
        let directory = entry.path();
        if directory.canonicalize().ok().as_ref() != Some(&directory) {
            continue;
        }
        if job_matches(&directory.join("state.json"), target) {
            if matched.is_some() {
                return None;
            }
            matched = Some(id.to_owned());
        }
    }
    matched
}

fn open_state(path: &Path) -> Option<File> {
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_STATE_BYTES {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    (metadata.is_file() && metadata.len() <= MAX_STATE_BYTES).then_some(file)
}

fn job_matches(path: &Path, target: &str) -> bool {
    let Some(file) = open_state(path) else {
        return false;
    };
    let mut bytes = Vec::new();
    if file
        .take(MAX_STATE_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > MAX_STATE_BYTES
    {
        return false;
    }
    let Ok(state) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    let Some(session) = state["sessionId"].as_str().filter(|id| !id.is_empty()) else {
        return false;
    };
    state["state"]
        .as_str()
        .is_some_and(|state| !state.is_empty() && state != "stopped")
        && (session.eq_ignore_ascii_case(target)
            || state["resumeSessionId"]
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(target)))
}

pub(crate) struct BackgroundStop {
    cancelled: Arc<AtomicBool>,
    worker: JoinHandle<()>,
}

impl BackgroundStop {
    pub(crate) fn start(launch: &ShellLaunch, job: &str) -> std::io::Result<Self> {
        let mut command = Command::new(&launch.executable);
        command
            .args([OsStr::new("stop"), OsStr::new(job)])
            .current_dir(&launch.cwd)
            .env_clear()
            .envs(&launch.env)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }

        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel = Arc::clone(&cancelled);
        let worker = thread::Builder::new()
            .name("claude-background-stop".into())
            .spawn(move || {
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                let Ok(mut child) = command.spawn() else {
                    return;
                };
                let deadline = Instant::now() + STOP_TIMEOUT;
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => return,
                        Ok(None)
                            if !cancel.load(Ordering::Acquire) && Instant::now() < deadline =>
                        {
                            thread::sleep(
                                Duration::from_millis(20)
                                    .min(deadline.saturating_duration_since(Instant::now())),
                            );
                        }
                        _ => {
                            let _ = child.kill();
                            let _ = child.wait();
                            return;
                        }
                    }
                }
            })?;
        Ok(Self { cancelled, worker })
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.worker.is_finished()
    }
}

impl Drop for BackgroundStop {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, path::PathBuf};
    use tempfile::TempDir;

    fn job(config: &Path, id: &str, state: Value) -> PathBuf {
        let dir = config.join("jobs").join(id);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        fs::write(&path, state.to_string()).unwrap();
        path
    }

    #[test]
    fn only_a_unique_valid_unstopped_job_can_be_selected() {
        let config = TempDir::new().unwrap();
        let root = config.path();
        let target = "7ec4132a-f6f8-4b49-9f6d-4b07be37f5c2";
        let state = |value| json!({"state": value, "sessionId": target.to_uppercase()});
        job(root, "7ec4132a", state("stopped"));
        job(root, "deadBEEF", state("working"));
        job(root, "cafef00d", state(""));
        let malformed = job(root, "12345678", state("working"));
        fs::write(malformed, b"{").unwrap();
        let oversized = job(root, "abcdef12", state("working"));
        File::options()
            .write(true)
            .open(oversized)
            .unwrap()
            .set_len(MAX_STATE_BYTES + 1)
            .unwrap();
        assert_eq!(unique_job(root, target), None);
        job(
            root,
            "c0ffee00",
            json!({"state":"blocked", "sessionId":"different", "resumeSessionId":target.to_uppercase()}),
        );
        assert_eq!(unique_job(root, target).as_deref(), Some("c0ffee00"));
        job(root, "7ec4132a", state("done"));
        assert_eq!(unique_job(root, target), None);
    }

    #[cfg(unix)]
    #[test]
    fn ignores_symlinked_job_directories_and_state_files() {
        use std::os::unix::fs::symlink;

        let config = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let target = "7ec4132a-f6f8-4b49-9f6d-4b07be37f5c2";
        let state = job(
            outside.path(),
            "deadbeef",
            json!({"state":"done", "sessionId":target}),
        );
        let jobs = config.path().join("jobs");
        fs::create_dir_all(jobs.join("c0ffee00")).unwrap();
        symlink(state.parent().unwrap(), jobs.join("deadbeef")).unwrap();
        symlink(&state, jobs.join("c0ffee00/state.json")).unwrap();
        assert_eq!(unique_job(config.path(), target), None);

        let linked_config = TempDir::new().unwrap();
        symlink(
            outside.path().join("jobs"),
            linked_config.path().join("jobs"),
        )
        .unwrap();
        assert_eq!(unique_job(linked_config.path(), target), None);
    }
}
