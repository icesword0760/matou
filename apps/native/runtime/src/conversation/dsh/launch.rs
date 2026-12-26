use super::super::session_process::SessionProcess;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{ChildStdout, Command, Stdio},
    sync::{
        Arc,
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::Duration,
};

use super::protocol::{DshInbound, DshOutbound, decode_inbound, encode_outbound};
use crate::conversation::AdapterError;

const MAX_FRAME_BYTES: u64 = 256 * 1024 * 1024;
const QUEUE_SIZE: usize = 64;
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

// The SDK profile does not honor the TUI's session-root override. Point the
// native persistence plugin at the same store the history reader will use.
fn composer_patch(launch: &DshLaunch, resume: bool) -> io::Result<Vec<u8>> {
    use serde_json::json;
    let mut entries = Vec::new();
    let mut inject = vec!["sdkAppStartup", "loader"];
    let root = crate::owner::dsh_history_root(Some(&launch.env));
    if resume || root.is_some() {
        let root = root.as_deref().filter(|path| path.is_absolute()).and_then(Path::to_str).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "DSH requires an absolute Unicode session root")
        })?;
        if resume {
            entries.push(json!({"id":"session-persistence-jsonl","disabled":true}));
            entries.push(json!({"insert":[{
                "id":"matou-resume","name":"./resume.mjs","config":{"root":root}
            }]}));
            inject.push("matouResume");
        } else {
            entries.push(json!({"id":"session-persistence-jsonl","config":{"root":root}}));
        }
    }
    entries.push(json!({"id":"sdk-jsonrpc-server","disabled":true}));
    let mut composer_entry = json!({
        "id": "matou-composer",
        "name": "./composer.mjs",
        "inject": inject,
    });
    if let Some(run_id) = launch.run_id.as_deref().filter(|id| !id.is_empty()) {
        composer_entry["config"] = json!({"runId": run_id});
    }
    entries.push(json!({"insert":[composer_entry]}));
    let mut yaml = String::new();
    for entry in entries {
        yaml.push_str("- ");
        yaml.push_str(&serde_json::to_string(&entry)?);
        yaml.push('\n');
    }
    if let Some(route_patch) = launch.route_patch.as_deref().filter(|s| !s.trim().is_empty()) {
        yaml.push_str(route_patch);
        if !yaml.ends_with('\n') {
            yaml.push('\n');
        }
    }
    Ok(yaml.into_bytes())
}

#[derive(Clone)]
pub struct DshLaunch {
    pub executable: PathBuf,
    pub args: Vec<OsString>,
    pub env: BTreeMap<OsString, OsString>,
    pub inherit_env: bool,
    pub provider: String,
    pub model: String,
    // The original text client also starts the native SDK with --profile sdk.
    // Only a negotiated composer may install the additional control channel.
    pub(crate) composer_v1: bool,
    pub(crate) expected_created: Option<u64>,
    pub(crate) route_patch: Option<String>,
    pub(crate) route_metadata: serde_json::Value,
    pub(crate) run_id: Option<String>,
    pub(crate) system_message: Option<String>,
    #[allow(dead_code)]
    pub(crate) transports: Option<Arc<dyn Send + Sync>>,
}

impl DshLaunch {
    pub fn new(executable: impl Into<PathBuf>, args: Vec<OsString>) -> Self {
        Self {
            executable: executable.into(),
            args,
            ..Self::default()
        }
    }

    pub fn with_environment(mut self, env: BTreeMap<OsString, OsString>) -> Self {
        self.env = env;
        self
    }

    pub fn with_provider_model(
        mut self,
        provider: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        self.provider = provider.into();
        self.model = model.into();
        self
    }

    pub fn sdk_profile() -> Self {
        Self::default()
    }
}

impl Default for DshLaunch {
    fn default() -> Self {
        Self {
            executable: std::env::var_os("MATOU_DSH_SDK_COMMAND")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("dsh")),
            args: vec!["--profile".into(), "sdk".into()],
            env: BTreeMap::new(),
            inherit_env: true,
            provider: std::env::var("MATOU_DSH_PROVIDER")
                .unwrap_or_else(|_| "deepseek-official".into()),
            model: std::env::var("MATOU_DSH_MODEL")
                .unwrap_or_else(|_| matou_native_core::dispatch_roles::model_options("dsh")[0].0.into()),
            composer_v1: false,
            expected_created: None,
            route_patch: None,
            route_metadata: serde_json::Value::Null,
            run_id: None,
            system_message: None,
            transports: None,
        }
    }
}

struct WriteJob {
    line: String,
    guard: Option<Box<dyn Fn() -> bool + Send>>,
    reply: SyncSender<io::Result<()>>,
}

pub(super) struct DshProcess {
    process: SessionProcess,
    input: SyncSender<WriteJob>,
    output: Receiver<Result<DshInbound, AdapterError>>,
    _assets: Option<tempfile::TempDir>,
}

impl DshProcess {
    pub(super) fn register_reclaim(&self, signal: &crate::conversation::ShutdownSignal) -> io::Result<()> {
        self.process.register_reclaim(signal)
    }

    pub(super) fn spawn(launch: &DshLaunch, cwd: &Path, resume: bool) -> Result<Self, AdapterError> {
        let mut command = Command::new(&launch.executable);
        if !launch.inherit_env {
            command.env_clear();
        }
        command.args(&launch.args);
        let assets = if launch.composer_v1 {
            let prepare = || -> io::Result<_> {
                let dir = tempfile::Builder::new().prefix("matou-sdk-").tempdir()?;
                std::fs::write(dir.path().join("composer.mjs"),
                    include_str!("../../../control-assets/providers/dsh/composer.mjs"))?;
                std::fs::write(dir.path().join("writer.mjs"),
                    include_str!("../../../control-assets/providers/dsh/writer.mjs"))?;
                std::fs::write(dir.path().join("instructions.mjs"),
                    include_str!("../../../control-assets/providers/dsh/instructions.mjs"))?;
                std::fs::write(dir.path().join("skills.mjs"),
                    include_str!("../../../control-assets/providers/dsh/skills.mjs"))?;
                std::fs::write(dir.path().join("goals.mjs"),
                    include_str!("../../../control-assets/providers/dsh/goals.mjs"))?;
                std::fs::write(dir.path().join("archive.mjs"),
                    include_str!("../../../control-assets/providers/dsh/archive.mjs"))?;
                if let Some(system_message) = launch.system_message.as_deref() {
                    std::fs::write(dir.path().join("dsh-system-message.md"), system_message)?;
                }
                if resume {
                    std::fs::write(dir.path().join("resume.mjs"),
                        include_str!("../../../control-assets/providers/dsh/resume.mjs"))?;
                }
                let patch = dir.path().join("composer.patch.yml");
                std::fs::write(&patch, composer_patch(launch, resume)?)?;
                Ok((dir, patch))
            };
            let (dir, patch) = prepare().map_err(|e| failure("composer_unavailable", e, true))?;
            command.arg("--patch").arg(patch);
            Some(dir)
        } else if let Some(route_patch) = launch.route_patch.as_deref().filter(|s| !s.trim().is_empty()) {
            let prepare = || -> io::Result<_> {
                let dir = tempfile::Builder::new().prefix("matou-sdk-route-").tempdir()?;
                let patch = dir.path().join("route.patch.yml");
                std::fs::write(&patch, route_patch)?;
                Ok((dir, patch))
            };
            let (dir, patch) = prepare().map_err(|e| failure("composer_unavailable", e, true))?;
            command.arg("--patch").arg(patch);
            Some(dir)
        } else { None };
        command
            .current_dir(cwd)
            .envs(&launch.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut process = SessionProcess::spawn(&mut command)
            .map_err(|error| failure("spawn_failed", error, true))?;
        let Some((mut stdin, stdout)) = process.child.stdin.take().zip(process.child.stdout.take())
        else {
            return Err(failure(
                "pipe_open_failed",
                "DSH SDK stdio unavailable",
                true,
            ));
        };
        let (input, jobs) = mpsc::sync_channel::<WriteJob>(1);
        let (frames, output) = mpsc::sync_channel(QUEUE_SIZE);
        let threads = thread::Builder::new()
            .name("matou-dsh-stdout".into())
            .spawn(move || read_stdout(stdout, frames))
            .and_then(|_| {
                thread::Builder::new()
                    .name("matou-dsh-stdin".into())
                    .spawn(move || {
                        for job in jobs {
                            if job.guard.is_some_and(|current| !current()) {
                                let _ = job.reply.send(Err(io::ErrorKind::PermissionDenied.into()));
                                continue;
                            }
                            let result = stdin
                                .write_all(job.line.as_bytes())
                                .and_then(|_| stdin.flush());
                            let closed = result.is_err();
                            let _ = job.reply.send(result);
                            if closed {
                                break;
                            }
                        }
                    })
            });
        if let Err(error) = threads {
            return Err(failure("pipe_open_failed", error, true));
        }
        Ok(Self {
            _assets: assets,
            process,
            input,
            output,
        })
    }

    pub(super) fn write(&self, frame: &DshOutbound) -> Result<(), AdapterError> {
        self.write_checked(frame, None)
    }

    pub(super) fn write_checked(
        &self, frame: &DshOutbound, guard: Option<Box<dyn Fn() -> bool + Send>>,
    ) -> Result<(), AdapterError> {
        let line =
            encode_outbound(frame).map_err(|error| failure("invalid_frame", error, false))?;
        let (reply, receipt) = mpsc::sync_channel(1);
        self.input
            .try_send(WriteJob { line, guard, reply })
            .map_err(|error| failure("pipe_write_failed", error, true))?;
        receipt
            .recv_timeout(WRITE_TIMEOUT)
            .map_err(|error| failure("pipe_write_failed", error, true))?
            .map_err(|error| failure("pipe_write_failed", error, true))
    }

    pub(super) fn read(&mut self, timeout: Duration) -> Result<Option<DshInbound>, AdapterError> {
        match self.output.recv_timeout(timeout) {
            Ok(frame) => frame.map(Some),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                let status = self
                    .process
                    .child
                    .try_wait()
                    .map_err(|error| failure("pipe_read_failed", error, true))?;
                let detail = status.map_or_else(
                    || "DSH SDK closed stdout".into(),
                    |status| status.to_string(),
                );
                Err(failure("process_exited", detail, true))
            }
        }
    }

    pub(super) fn shutdown(&mut self) -> Result<(), AdapterError> {
        self.process
            .terminate()
            .map_err(|error| failure("stop_unconfirmed", error, true))
    }
}

fn read_stdout(stdout: ChildStdout, frames: SyncSender<Result<DshInbound, AdapterError>>) {
    let mut reader = BufReader::new(stdout);
    loop {
        let mut line = Vec::new();
        let frame = match reader
            .by_ref()
            .take(MAX_FRAME_BYTES + 1)
            .read_until(b'\n', &mut line)
        {
            Ok(0) => return,
            Ok(n) if n as u64 > MAX_FRAME_BYTES => {
                Err(failure("invalid_frame", "DSH SDK frame too large", false))
            }
            Ok(_) if !line.ends_with(b"\n") => {
                Err(failure("invalid_frame", "truncated DSH SDK frame", false))
            }
            Ok(_) => std::str::from_utf8(&line)
                .map_err(|error| failure("invalid_frame", error, false))
                .and_then(|text| {
                    decode_inbound(text).map_err(|error| failure("invalid_frame", error, false))
                }),
            Err(error) => Err(failure("pipe_read_failed", error, true)),
        };
        let failed = frame.is_err();
        if frames.send(frame).is_err() || failed {
            return;
        }
    }
}

pub(super) fn failure(code: &str, error: impl std::fmt::Display, retryable: bool) -> AdapterError {
    AdapterError {
        code: code.into(),
        message: error.to_string(),
        retryable,
    }
}
