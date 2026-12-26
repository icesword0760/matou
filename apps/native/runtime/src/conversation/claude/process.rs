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
use super::protocol::{ClaudeOutbound, encode_line};

const MAX_LINE_BYTES: usize = 64 * 1024 * 1024;
const PIPE_QUEUE: usize = 64;
const PIPE_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

struct WriteJob {
    line: String,
    guard: Option<Box<dyn Fn() -> bool + Send>>,
    receipt: SyncSender<io::Result<()>>,
}

#[derive(Clone)]
pub struct ClaudeLaunch {
    pub executable: PathBuf,
    pub args: Vec<OsString>,
    pub env: BTreeMap<OsString, OsString>,
    pub inherit_env: bool,
}

pub(super) struct ClaudeProcess {
    process: SessionProcess,
    stdin: SyncSender<WriteJob>,
    stdout: Receiver<io::Result<Vec<u8>>>,
}

impl ClaudeProcess {
    pub(super) fn register_reclaim(&self, signal: &crate::conversation::ShutdownSignal) -> io::Result<()> {
        self.process.register_reclaim(signal)
    }

    pub(super) fn spawn(
        launch: &ClaudeLaunch,
        cwd: &Path,
        flag: &str,
        session_id: &str,
    ) -> Result<Self, AdapterError> {
        let mut command = Command::new(&launch.executable);
        if !launch.inherit_env {
            command.env_clear();
        }
        // Opt into the same session state markers as the fixed SDK.
        command.env("CLAUDE_CODE_SDK_READS_SESSION_STATE", "1");
        command
            .args(&launch.args)
            .args([
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--print",
                "--include-partial-messages",
                "--permission-prompt-tool",
                "stdio",
                flag,
                session_id,
            ])
            .current_dir(cwd)
            .envs(&launch.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut process = SessionProcess::spawn(&mut command)
            .map_err(|error| adapter_error("spawn_failed", error.to_string(), true))?;

        let pipes = process.child.stdin.take().zip(process.child.stdout.take());
        let Some((stdin, stdout)) = pipes else {
            return Err(adapter_error(
                "pipe_open_failed",
                "Claude stdio unavailable",
                true,
            ));
        };
        let (tx, stdout_rx) = mpsc::sync_channel(PIPE_QUEUE);
        if let Err(error) = thread::Builder::new()
            .name("matou-claude-stdout".into())
            .spawn(move || read_stdout(stdout, tx))
        {
            return Err(adapter_error("pipe_open_failed", error.to_string(), true));
        }
        let (stdin_tx, jobs) = mpsc::sync_channel(PIPE_QUEUE);
        if let Err(error) = thread::Builder::new()
            .name("matou-claude-stdin".into())
            .spawn(move || write_stdin(stdin, jobs))
        {
            return Err(adapter_error("pipe_open_failed", error.to_string(), true));
        }
        Ok(Self {
            process,
            stdin: stdin_tx,
            stdout: stdout_rx,
        })
    }

    pub(super) fn write(&mut self, frame: &ClaudeOutbound) -> Result<(), AdapterError> {
        Self::wait_for_write(self.queue_write(frame)?)
    }

    pub(super) fn wait_for_write(receipt: Receiver<io::Result<()>>) -> Result<(), AdapterError> {
        receipt
            .recv_timeout(PIPE_WRITE_TIMEOUT)
            .map_err(|error| adapter_error("pipe_write_failed", error.to_string(), true))?
            .map_err(|error| adapter_error("pipe_write_failed", error.to_string(), true))
    }

    pub(super) fn queue_write(
        &mut self,
        frame: &ClaudeOutbound,
    ) -> Result<Receiver<io::Result<()>>, AdapterError> {
        self.queue_guarded(frame, None)
    }

    pub(super) fn queue_guarded(
        &mut self,
        frame: &ClaudeOutbound,
        guard: Option<Box<dyn Fn() -> bool + Send>>,
    ) -> Result<Receiver<io::Result<()>>, AdapterError> {
        let line = encode_line(frame)
            .map_err(|error| adapter_error("invalid_frame", error.to_string(), false))?;
        let (receipt, response) = mpsc::sync_channel(1);
        self.stdin
            .try_send(WriteJob { line, guard, receipt })
            .map_err(|_| adapter_error("write_not_queued", "Claude input was not queued", false))?;
        Ok(response)
    }

    pub(super) fn read(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, AdapterError> {
        match self.stdout.recv_timeout(timeout) {
            Ok(Ok(line)) => Ok(Some(line)),
            Ok(Err(error)) => Err(adapter_error("pipe_read_failed", error.to_string(), true)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => match self.process.child.try_wait() {
                Ok(Some(status)) => Err(adapter_error("process_exited", status.to_string(), true)),
                Ok(None) => Err(adapter_error(
                    "process_exited",
                    "Claude closed stdout",
                    true,
                )),
                Err(error) => Err(adapter_error("pipe_read_failed", error.to_string(), true)),
            },
        }
    }

    pub(super) fn shutdown(&mut self) -> Result<(), AdapterError> {
        self.process
            .terminate()
            .map_err(|error| adapter_error("stop_unconfirmed", error.to_string(), true))
    }
}

fn write_stdin(mut stdin: impl Write, jobs: Receiver<WriteJob>) {
    for job in jobs {
        // Large image frames may outlive their grant while encoding or queued.
        if job.guard.is_some_and(|valid| !valid()) {
            let _ = job.receipt.send(Err(io::ErrorKind::PermissionDenied.into()));
            continue;
        }
        let result = stdin.write_all(job.line.as_bytes());
        let failed = result.is_err();
        let _ = job.receipt.send(result);
        if failed {
            return;
        }
    }
}

fn read_stdout(stdout: ChildStdout, tx: SyncSender<io::Result<Vec<u8>>>) {
    let mut reader = BufReader::new(stdout);
    loop {
        let mut line = Vec::new();
        match reader
            .by_ref()
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut line)
        {
            Ok(0) => return,
            Ok(_) if line.len() <= MAX_LINE_BYTES && line.ends_with(b"\n") => {
                if tx.send(Ok(line)).is_err() {
                    return;
                }
            }
            Ok(_) => {
                let _ = tx.send(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Claude stdout frame is oversized or incomplete",
                )));
                return;
            }
            Err(error) => {
                let _ = tx.send(Err(error));
                return;
            }
        }
    }
}

pub(super) fn adapter_error(
    code: &str,
    message: impl Into<String>,
    retryable: bool,
) -> AdapterError {
    AdapterError {
        code: code.into(),
        message: message.into(),
        retryable,
    }
}

#[cfg(test)]
#[path = "checked_tests.rs"]
mod checked_tests;

#[test]
fn direct_flash_revoked_queue_never_reaches_stdin() {
    let (tx, rx) = mpsc::sync_channel(2);
    let (receipt, result) = mpsc::sync_channel(2);
    for (line, valid) in [("image", false), ("next", true)] {
        tx.send(WriteJob { line: line.into(), guard: Some(Box::new(move || valid)), receipt: receipt.clone() }).unwrap();
    }
    drop(tx);
    let mut out = Vec::new();
    write_stdin(&mut out, rx);
    assert_eq!(out, b"next");
    assert!(result.recv().unwrap().is_err());
    assert!(result.recv().unwrap().is_ok());
}
