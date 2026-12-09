use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    thread,
    time::Duration,
};

use super::protocol::{DshInbound, DshOutbound, decode_inbound, encode_outbound};
use crate::conversation::AdapterError;

const MAX_FRAME_BYTES: u64 = 32 * 1024 * 1024;
const QUEUE_SIZE: usize = 64;
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub struct DshLaunch {
    pub executable: PathBuf,
    pub args: Vec<OsString>,
    pub env: BTreeMap<OsString, OsString>,
    pub inherit_env: bool,
    pub provider: String,
    pub model: String,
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
            model: std::env::var("MATOU_DSH_MODEL").unwrap_or_else(|_| "deepseek-chat".into()),
        }
    }
}

struct WriteJob {
    line: String,
    reply: SyncSender<io::Result<()>>,
}

pub(super) struct DshProcess {
    child: Child,
    input: SyncSender<WriteJob>,
    output: Receiver<Result<DshInbound, AdapterError>>,
}

impl DshProcess {
    pub(super) fn spawn(launch: &DshLaunch, cwd: &Path) -> Result<Self, AdapterError> {
        let mut command = Command::new(&launch.executable);
        if !launch.inherit_env {
            command.env_clear();
        }
        let mut child = command
            .args(&launch.args)
            .current_dir(cwd)
            .envs(&launch.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| failure("spawn_failed", error, true))?;
        let Some((mut stdin, stdout)) = child.stdin.take().zip(child.stdout.take()) else {
            let _ = terminate(&mut child);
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
            let _ = terminate(&mut child);
            return Err(failure("pipe_open_failed", error, true));
        }
        Ok(Self {
            child,
            input,
            output,
        })
    }

    pub(super) fn write(&self, frame: &DshOutbound) -> Result<(), AdapterError> {
        let line =
            encode_outbound(frame).map_err(|error| failure("invalid_frame", error, false))?;
        let (reply, receipt) = mpsc::sync_channel(1);
        self.input
            .try_send(WriteJob { line, reply })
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
        terminate(&mut self.child).map_err(|error| failure("stop_unconfirmed", error, true))
    }
}

impl Drop for DshProcess {
    fn drop(&mut self) {
        let _ = terminate(&mut self.child);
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

fn terminate(child: &mut Child) -> io::Result<()> {
    if child.try_wait()?.is_none() {
        if let Err(error) = child.kill()
            && child.try_wait()?.is_none()
        {
            return Err(error);
        }
        child.wait()?;
    }
    Ok(())
}

pub(super) fn failure(code: &str, error: impl std::fmt::Display, retryable: bool) -> AdapterError {
    AdapterError {
        code: code.into(),
        message: error.to_string(),
        retryable,
    }
}
