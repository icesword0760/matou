//! Cross-platform process supervisor for ACP stdio children.
//! Owns the launcher and its descendants (Windows Job Object / Unix process group)
//! while using `blocking::Unblock` (`AtomicWaker`) + `ByteStreams` so `futures::future::Shared`
//! polling inside the ACP SDK never triggers `async-io`'s replaced-waker busy-spin loop.
use super::*;
use crate::conversation::session_process::SessionProcess;
use agent_client_protocol::{ByteStreams, ConnectTo};
use blocking::Unblock;
use std::{
    io,
    process::{Command, Stdio},
};
use tokio::time::{interval, timeout};

const GRACE: Duration = Duration::from_secs(1);
#[cfg(unix)]
const TERMINATE_GRACE: Duration = Duration::from_secs(2);
type ProtocolResult = Result<Result<(), AdapterError>, AcpError>;

// A launcher can exit while its descendants still own both pipe ends. Conversely,
// the foreground can finish with an outstanding write to an unresponsive agent.
// Bound the remaining SDK work in either case, never the live conversation.
pub(super) async fn drive(
    protocol: impl Future<Output = ProtocolResult>,
    mut finished: oneshot::Receiver<()>,
    mut exited: impl FnMut() -> std::io::Result<bool>,
) -> Result<(), AdapterError> {
    let mut protocol = pin!(protocol);
    let mut check = interval(Duration::from_millis(100));
    if let Some(result) = poll_fn(|cx| -> Poll<std::io::Result<_>> {
        if let Poll::Ready(result) = protocol.as_mut().poll(cx) {
            return Poll::Ready(Ok(Some(result)));
        }
        if std::pin::Pin::new(&mut finished).poll(cx).is_ready() {
            return Poll::Ready(Ok(None));
        }
        // Only a pending tick registers the next wake if ACP stays silent.
        while check.poll_tick(cx).is_ready() {
            if exited()? {
                return Poll::Ready(Ok(None));
            }
        }
        Poll::Pending
    })
    .await
    .map_err(worker_gone)?
    {
        return result.map_err(worker_gone)?;
    }
    timeout(GRACE, protocol)
        .await
        .map_err(|_| worker_gone("ACP transport did not finish after shutdown or process exit"))?
        .map_err(worker_gone)?
}

#[cfg(unix)]
struct UnixProcessGroup(i32);

#[cfg(unix)]
impl UnixProcessGroup {
    fn signal(&self, sig: libc::c_int) {
        if self.0 > 0 {
            unsafe {
                let _ = libc::killpg(self.0, sig);
            }
        }
    }
}

#[cfg(unix)]
impl Drop for UnixProcessGroup {
    fn drop(&mut self) {
        self.signal(libc::SIGKILL);
    }
}

pub(super) struct Process {
    owner: SessionProcess,
    #[cfg(unix)]
    group: UnixProcessGroup,
    stderr: blocking::Task<String>,
}

pub(super) fn spawn(
    config: &AcpAgentConfig,
) -> io::Result<(impl ConnectTo<Client>, Process)> {
    let mut cmd = Command::new(config.command());
    cmd.args(config.arguments())
        .envs(config.environment())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // Put the child in its own process group so wrapper scripts (`npx`/`uvx`/`sh`)
        // cannot orphan grandchildren holding inherited stdio pipes open.
        cmd.process_group(0);
    }
    let mut owner = SessionProcess::spawn(&mut cmd)?;
    #[cfg(unix)]
    let group = UnixProcessGroup(i32::try_from(owner.child.id()).unwrap_or(0));
    let stdin = owner
        .child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("missing ACP stdin"))?;
    let stdout = owner
        .child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing ACP stdout"))?;
    let stderr = owner
        .child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("missing ACP stderr"))?;
    // Bound staging per pipe, not the size of an ACP frame.
    const PIPE_BUFFER: usize = 64 * 1024;
    let streams = ByteStreams::new(
        Unblock::with_capacity(PIPE_BUFFER, stdin),
        Unblock::with_capacity(PIPE_BUFFER, stdout),
    );
    let stderr = blocking::unblock(move || stderr_tail(stderr));
    Ok((
        streams,
        Process {
            owner,
            #[cfg(unix)]
            group,
            stderr,
        },
    ))
}

impl Process {
    pub(super) fn register_reclaim(&self, signal: &crate::conversation::ShutdownSignal) -> io::Result<()> {
        self.owner.register_reclaim(signal)
    }

    pub(super) async fn run(
        mut self,
        protocol: impl Future<Output = ProtocolResult>,
        finished: oneshot::Receiver<()>,
    ) -> Result<(), AdapterError> {
        let result = drive(protocol, finished, || {
            self.owner.child.try_wait().map(|s| s.is_some())
        })
        .await;
        // ByteStreams has closed stdin. Give cooperative agents the SDK's
        // exit grace, but never treat a wrapper's exit alone as group completion.
        let mut check = interval(Duration::from_millis(5));
        let status = timeout(GRACE, async {
            loop {
                check.tick().await;
                if let Some(status) = self.owner.child.try_wait().map_err(worker_gone)? {
                    return Ok::<_, AdapterError>(status);
                }
            }
        })
        .await
        .ok()
        .transpose();

        #[cfg(unix)]
        if matches!(status, Ok(None)) {
            self.group.signal(libc::SIGTERM);
            let _ = timeout(TERMINATE_GRACE, async {
                loop {
                    check.tick().await;
                    if matches!(self.owner.child.try_wait(), Ok(Some(_)) | Err(_)) {
                        break;
                    }
                }
            })
            .await;
        }
        #[cfg(unix)]
        self.group.signal(libc::SIGKILL);

        let stopped = self.owner.terminate();
        #[cfg(unix)]
        drop(self.group);
        drop(self.owner); // kill-on-close fallback, before joining the pipe reader
        let stderr = timeout(GRACE, self.stderr).await.unwrap_or_default();
        stopped.map_err(stop_unconfirmed)?;
        if let Some(status) = status?
            && !status.success()
        {
            let detail = if stderr.is_empty() {
                String::new()
            } else {
                format!(": {stderr}")
            };
            return Err(worker_gone(format!("Process exited with {status}{detail}")));
        }
        result
    }
}

pub(super) fn stderr_tail(mut reader: impl std::io::Read) -> String {
    use std::io;
    const LIMIT: usize = 64 * 1024;
    let mut tail = VecDeque::new();
    let mut truncated = false;
    let mut bytes = [0; 8192];
    loop {
        match reader.read(&mut bytes) {
            Ok(0) => break,
            Ok(n) => {
                let remove = (tail.len() + n).saturating_sub(LIMIT);
                truncated |= remove != 0;
                tail.drain(..remove);
                tail.extend(&bytes[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(tail.make_contiguous());
    if truncated {
        format!("[stderr truncated; showing last {LIMIT} bytes]\n{text}")
    } else {
        text.into_owned()
    }
}
