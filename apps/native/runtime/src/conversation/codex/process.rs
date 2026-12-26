use super::super::session_process::SessionProcess;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{ChildStdout, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    thread,
    time::Duration,
};

use super::super::AdapterError;
use super::protocol::{CodexInbound, CodexOutbound, decode_inbound, encode_outbound};

const MAX_FRAME_BYTES: u64 = 256 * 1024 * 1024;
const QUEUE_SIZE: usize = 32;
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub struct CodexLaunch {
    pub executable: PathBuf,
    pub args: Vec<OsString>,
    pub env: BTreeMap<OsString, OsString>,
    pub inherit_env: bool,
    pub settings: serde_json::Value,
    #[doc(hidden)]
    pub transports: Option<std::sync::Arc<dyn Send + Sync>>,
}

impl Default for CodexLaunch {
    fn default() -> Self {
        Self {
            executable: "codex".into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            inherit_env: true,
            settings: serde_json::Value::Null,
            transports: None,
        }
    }
}

/// Connection-local native notifications, recorded in wire order before routing.
/// A probe crossing an activity or permission change must be retried.
#[derive(Default)]
pub(super) struct PrivateObservations {
    pub revision: u64,
    pub settings: Option<serde_json::Value>,
    // Codex does not create a rollout until the first turn. Keep only the
    // native startup replies on this live connection until that point.
    pub reservation: Option<(serde_json::Value, serde_json::Value)>,
}

impl PrivateObservations {
    fn record(&mut self, frame: &CodexInbound) {
        let CodexInbound::Notification { method, params } = frame else { return };
        match method.as_str() {
            "thread/settings/updated" => {
                // Do not retain collaboration instructions or unrelated payloads.
                let mut notice = serde_json::json!({"threadSettings": {}});
                notice["threadId"] = params["threadId"].clone();
                if let Some(mode) = params["threadSettings"].get("collaborationMode")
                    && !mode.is_null()
                {
                    notice["threadSettings"]["collaborationMode"] =
                        serde_json::json!({"mode":mode["mode"].as_str()});
                }
                for key in ["cwd", "model", "modelProvider", "effort", "sandboxPolicy",
                    "approvalPolicy", "approvalsReviewer"] {
                    if let Some(value) = params["threadSettings"].get(key) {
                        notice["threadSettings"][key] = value.clone();
                    }
                }
                if let Some((_, start)) = &mut self.reservation
                    && start["thread"]["id"] == params["threadId"]
                {
                    for (to, from) in [
                        ("sandbox", "sandboxPolicy"),
                        ("reasoningEffort", "effort"),
                        ("model", "model"),
                        ("modelProvider", "modelProvider"),
                        ("approvalPolicy", "approvalPolicy"),
                        ("approvalsReviewer", "approvalsReviewer"),
                        ("activePermissionProfile", "activePermissionProfile"),
                        ("cwd", "cwd"),
                        ("serviceTier", "serviceTier"),
                    ] {
                        if let Some(value) = params["threadSettings"].get(from) {
                            start[to] = value.clone();
                        }
                    }
                }
                self.settings = Some(notice);
            }
            "account/updated" => self.settings = None,
            "turn/started" | "turn/completed" => self.reservation = None,
            "thread/goal/updated" | "thread/goal/cleared" | "thread/queue/changed" => (),
            _ => return,
        }
        self.revision += 1;
    }
}

struct WriteJob {
    line: String,
    reply: SyncSender<io::Result<()>>,
}

pub struct AppServer {
    observed: PrivateObservations,
    process: Option<SessionProcess>,
    input: Option<SyncSender<WriteJob>>,
    private: Option<private_transport::Workers>,
    output: Receiver<Result<CodexInbound, AdapterError>>,
}

impl AppServer {
    pub(super) fn register_reclaim(&self, signal: &super::super::ShutdownSignal) -> io::Result<()> {
        if let Some(process) = &self.process { process.register_reclaim(signal)?; }
        if let Some(private) = &self.private { private.register_reclaim(signal)?; }
        Ok(())
    }

    pub(super) fn spawn(launch: &CodexLaunch, cwd: &Path) -> Result<Self, AdapterError> {
        let mut command = Command::new(&launch.executable);
        if !launch.inherit_env {
            command.env_clear();
        }
        command
            .args(&launch.args)
            .arg("app-server")
            .current_dir(cwd)
            .envs(&launch.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut process = SessionProcess::spawn(&mut command)
            .map_err(|error| failure("spawn_failed", error, true))?;
        let pipes = process.child.stdin.take().zip(process.child.stdout.take());
        let Some((mut stdin, stdout)) = pipes else {
            return Err(failure("pipe_open_failed", "Codex stdio unavailable", true));
        };
        let (write, jobs) = mpsc::sync_channel::<WriteJob>(1);
        let (frames, read) = mpsc::sync_channel(QUEUE_SIZE);
        let threads = thread::Builder::new()
            .name("matou-codex-stdout".into())
            .spawn(move || read_stdout(stdout, frames))
            .and_then(|_| {
                thread::Builder::new()
                    .name("matou-codex-stdin".into())
                    .spawn(move || {
                        for job in jobs {
                            let result = stdin.write_all(job.line.as_bytes());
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
            process: Some(process),
            input: Some(write),
            observed: Default::default(),
            private: None,
            output: read,
        })
    }

    pub fn write(&self, frame: &CodexOutbound) -> Result<(), AdapterError> {
        self.write_line(encode_outbound(frame).map_err(invalid_frame)?)
    }

    pub(super) fn write_line(&self, line: String) -> Result<(), AdapterError> {
        let (reply, receipt) = mpsc::sync_channel(1);
        self.input
            .as_ref()
            .ok_or_else(|| failure("pipe_write_failed", "Codex disconnected", true))?
            .try_send(WriteJob { line, reply })
            .map_err(|error| failure("pipe_write_failed", error, true))?;
        receipt
            .recv_timeout(WRITE_TIMEOUT)
            .map_err(|error| failure("pipe_write_failed", error, true))?
            .map_err(|error| failure("pipe_write_failed", error, true))
    }

    pub fn read(&mut self, timeout: Duration) -> Result<Option<CodexInbound>, AdapterError> {
        match self.output.recv_timeout(timeout) {
            Ok(frame) => {
                let frame = frame?;
                self.observed.record(&frame);
                Ok(Some(frame))
            }
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                let status = self
                    .process
                    .as_mut()
                    .ok_or_else(|| failure("process_exited", "Codex disconnected", false))?
                    .child
                    .try_wait()
                    .map_err(|error| failure("pipe_read_failed", error, true))?;
                let detail = status
                    .map_or_else(|| "Codex closed stdout".into(), |status| status.to_string());
                Err(failure("process_exited", detail, true))
            }
        }
    }

    pub(super) fn reserve_empty(&mut self, init: &serde_json::Value, start: &serde_json::Value) {
        if self.private.is_some()
            && start["thread"]["turns"]
                .as_array()
                .is_some_and(Vec::is_empty)
            && start["thread"]["path"]
                .as_str()
                .is_some_and(|p| matches!(std::path::Path::new(p).try_exists(), Ok(false)))
        {
            self.observed.reservation = Some((init.clone(), start.clone()));
        }
    }

    pub(super) fn reservation(&self) -> Option<&(serde_json::Value, serde_json::Value)> {
        self.observed.reservation.as_ref()
    }

    pub(super) fn observations(&self) -> Option<&PrivateObservations> {
        Some(&self.observed)
    }

    pub fn shutdown(&mut self) -> Result<(), AdapterError> {
        if let Some(workers) = self.private.take() {
            self.input.take();
            self.output = mpsc::channel().1;
            return workers.stop(self.process.take().expect("live proxy"));
        }
        if let Some(process) = self.process.as_mut() {
            process
                .terminate()
                .map_err(|error| failure("stop_unconfirmed", error, true))?;
        }
        Ok(())
    }
}

fn read_stdout(stdout: ChildStdout, frames: SyncSender<Result<CodexInbound, AdapterError>>) {
    let mut reader = BufReader::new(stdout);
    loop {
        let mut line = Vec::new();
        let frame = match reader
            .by_ref()
            .take(MAX_FRAME_BYTES + 1)
            .read_until(b'\n', &mut line)
        {
            Ok(0) => return,
            Ok(n) if n as u64 > MAX_FRAME_BYTES => Err(invalid_frame("Codex frame too large")),
            Ok(_) if !line.ends_with(b"\n") => Err(invalid_frame("truncated Codex frame")),
            Ok(_) => std::str::from_utf8(&line)
                .map_err(invalid_frame)
                .and_then(|text| decode_inbound(text).map_err(invalid_frame)),
            Err(error) => Err(failure("pipe_read_failed", error, true)),
        };
        let failed = frame.is_err();
        if frames.send(frame).is_err() || failed {
            return;
        }
    }
}

fn invalid_frame(error: impl std::fmt::Display) -> AdapterError {
    failure("invalid_frame", error, false)
}

pub(super) fn failure(code: &str, error: impl std::fmt::Display, retryable: bool) -> AdapterError {
    AdapterError {
        code: code.into(),
        message: error.to_string(),
        retryable,
    }
}

mod private_transport;
pub use private_transport::PrivateService;
pub(super) use private_transport::rendezvous;
#[cfg(test)]
pub(crate) use private_transport::isolated_launch;

impl Drop for AppServer {
    fn drop(&mut self) {
        if self.private.is_some() {
            let _ = self.shutdown();
        }
    }
}
