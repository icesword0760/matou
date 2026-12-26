//! Explicit per-card transport. Only the proxy is disconnected at handoff;
//! keeping the owner retains the original server and its immutable launch context.
mod endpoint;
pub(in crate::conversation::codex) mod rendezvous;
mod native;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::isolated_launch;
mod websocket;

use super::*;
use endpoint::Endpoint;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

fn unavailable() -> AdapterError {
    failure(
        "private_transport_unavailable",
        "Codex private transport unavailable",
        true,
    )
}

struct Listener {
    process: Option<SessionProcess>,
    sealed: AtomicBool,
    endpoint: Endpoint,
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Some(process) = self.process.take() {
            let _ = stop_process(process, Vec::new());
        }
    }
}

/// Hold one per card, never serialize it or log its remote address. Use the
/// native executable, not a shell wrapper that could leave inherited pipes.
pub struct PrivateService {
    listener: Arc<Listener>,
    launch: CodexLaunch,
    cwd: PathBuf,
}

fn command(launch: &CodexLaunch, cwd: &Path) -> Command {
    let mut command = Command::new(&launch.executable);
    if !launch.inherit_env {
        command.env_clear();
    }
    command
        .args(&launch.args)
        .arg("app-server")
        .current_dir(cwd)
        .envs(&launch.env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

// Match the ordering and complete permission bundles emitted by codex_launch::prepare
// and ConversationLaunchPlan::prepare_codex. Do not accept arbitrary -c keys, extra
// subcommands or partial bundles.
fn valid_managed_config_override(value: &str) -> bool {
    if value == "check_for_update_on_startup=false"
        || value == r#"web_search="disabled""#
        || value == crate::codex_launch::MODEL_TITLE
        || value == r#"notice.model_migrations={"gpt-5.5"="gpt-6-sol"}"#
    {
        return true;
    }
    if let Some(line) = value.strip_prefix("tui.status_line=") {
        return serde_json::from_str::<Vec<String>>(line)
            .is_ok_and(|items| serde_json::json!(items).to_string() == line);
    }
    if let Some(effort) = value.strip_prefix("model_reasoning_effort=") {
        return serde_json::from_str::<String>(effort).is_ok_and(|level| {
            level != "follow"
                && (matou_native_core::provider_launch::EFFORTS.contains(&level.as_str())
                    || crate::host::agent_switch::official_codex::is_supported_effort(&level))
        });
    }
    if let Some(window) = value.strip_prefix("model_context_window=") {
        return window.parse::<u64>().is_ok_and(|n| n > 0);
    }
    if let Some(instructions) = value.strip_prefix("developer_instructions=") {
        return serde_json::from_str::<String>(instructions).is_ok();
    }
    if let Some(rest) = value.strip_prefix("shell_environment_policy.set.MATOU_") {
        let Some((name, encoded)) = rest.split_once('=') else {
            return false;
        };
        return !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            && serde_json::from_str::<String>(encoded).is_ok();
    }
    if let Some(provider) = value.strip_prefix("model_provider=") {
        return serde_json::from_str::<String>(provider).is_ok_and(|name| {
            name == crate::codex_launch::STABLE_PROVIDER
                || name.strip_prefix("matou_").is_some_and(|hex| {
                    hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit())
                })
        });
    }
    if let Some(rest) = value.strip_prefix("model_providers.matou_") {
        let Some((suffix, rhs)) = rest.split_once('=') else {
            return false;
        };
        let Some((id, field)) = suffix.split_once('.') else {
            return false;
        };
        let valid_id = id == "managed"
            || (id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()));
        if !valid_id {
            return false;
        }
        return match field {
            "name" | "base_url" | "env_key" | "wire_api" | "capabilities.remote_compaction" => {
                serde_json::from_str::<String>(rhs).is_ok()
            }
            "requires_openai_auth" | "supports_websockets" => matches!(rhs, "false" | "true"),
            "request_max_retries" | "stream_max_retries" => rhs.parse::<u64>().is_ok(),
            _ => false,
        };
    }
    if let Some(rest) = value.strip_prefix("mcp_servers.matou_web_") {
        let Some((suffix, rhs)) = rest.split_once('=') else {
            return false;
        };
        let Some((id, field)) = suffix.split_once('.') else {
            return false;
        };
        if id.len() != 12 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        return match field {
            "url" | "bearer_token_env_var" => serde_json::from_str::<String>(rhs).is_ok(),
            "required" => matches!(rhs, "true" | "false"),
            _ => false,
        };
    }
    false
}

fn strip_trailing_managed_configs<'a>(mut rest: &'a [&'a str]) -> &'a [&'a str] {
    while let [head @ .., "-c", value] = rest {
        if matches!(
            *value,
            "sandbox_mode=\"read-only\""
                | "default_permissions=\":read-only\""
                | "sandbox_mode=\"workspace-write\""
                | "default_permissions=\":workspace\""
                | "sandbox_mode=\"danger-full-access\""
                | "default_permissions=\":danger-full-access\""
                | "approvals_reviewer=\"user\""
        ) || !valid_managed_config_override(value)
        {
            break;
        }
        rest = head;
    }
    rest
}

fn prepared_args(args: &[OsString]) -> bool {
    if args.is_empty() {
        return true;
    }
    let Some(text) = args.iter().map(|a| a.to_str()).collect::<Option<Vec<_>>>() else {
        return false;
    };
    let mut rest = text.as_slice();
    let mut saw_update_disable = false;
    while let ["-c", value, tail @ ..] = rest {
        if !valid_managed_config_override(value) {
            return false;
        }
        saw_update_disable |= *value == "check_for_update_on_startup=false";
        rest = tail;
    }
    if !saw_update_disable {
        return false;
    }
    if let ["--model", model, tail @ ..] = rest {
        if model.is_empty()
            || model.starts_with('-')
            || model.contains(char::is_whitespace)
            || model.contains(char::is_control)
        {
            return false;
        }
        rest = tail;
    }
    while let ["-c", value, tail @ ..] = rest {
        if !valid_managed_config_override(value) {
            break;
        }
        rest = tail;
    }
    let rest = strip_trailing_managed_configs(rest);
    matches!(
        rest,
        [
            "--ask-for-approval",
            "on-request" | "never" | "untrusted" | "on-failure",
            "--sandbox",
            "read-only" | "workspace-write" | "danger-full-access"
        ] | [
            "--ask-for-approval",
            "on-request" | "untrusted",
            "-c",
            "sandbox_mode=\"read-only\"",
            "-c",
            "default_permissions=\":read-only\"",
            "-c",
            "approvals_reviewer=\"user\""
        ] | [
            "--ask-for-approval",
            "on-request",
            "-c",
            "sandbox_mode=\"workspace-write\"",
            "-c",
            "default_permissions=\":workspace\"",
            "-c",
            "approvals_reviewer=\"user\""
        ] | [
            "--ask-for-approval",
            "on-request",
            "-c",
            "sandbox_mode=\"danger-full-access\"",
            "-c",
            "default_permissions=\":danger-full-access\"",
            "-c",
            "approvals_reviewer=\"user\""
        ] | ["--approve-for-me"]
            | [crate::shell_input::CODEX_BYPASS]
    )
}

impl PrivateService {
    #[cfg(target_os = "macos")]
    pub(crate) fn resolve_executable(launch: &mut CodexLaunch) {
        if let Some(native) = native::npm_binary(&launch.executable) {
            launch.executable = native;
        }
    }

    pub(crate) fn supported(launch: &CodexLaunch, root: &Path) -> bool {
        prepared_args(&launch.args) && native::verify(&launch.executable).is_ok()
            && endpoint::validate_root(root).is_ok()
            && endpoint::socket_address(&root.join("mt-00000000000000000000000000000000/s")).is_ok()
    }

    /// No retry or implicit fallback. A successful bind is not an RPC handshake.
    pub fn start(launch: CodexLaunch, cwd: &Path, timeout: Duration) -> Result<Self, AdapterError> {
        let root = endpoint::default_root().map_err(|_| unavailable())?;
        Self::start_in(launch, cwd, &root, timeout)
    }

    /// Windows requires an explicit local root. Never infer it from the account.
    pub fn start_in(
        launch: CodexLaunch,
        cwd: &Path,
        root: &Path,
        timeout: Duration,
    ) -> Result<Self, AdapterError> {
        Self::start_prepared(launch, cwd, root, timeout, None)
    }

    pub(in crate::conversation::codex) fn start_prepared(
        mut launch: CodexLaunch,
        cwd: &Path,
        root: &Path,
        timeout: Duration,
        resume_approval: Option<usize>,
    ) -> Result<Self, AdapterError> {
        if !prepared_args(&launch.args) || !cwd.is_absolute() || timeout.is_zero() {
            return Err(unavailable());
        }
        if let Some(index) = resume_approval {
            // 0.169.1 only accepts this policy on thread/resume. Validate the
            // entire prepared bundle above, then move only this exact pair.
            let Some(pair) = launch.args.get(index..).and_then(|s| s.get(..2)) else { return Err(unavailable()) };
            if pair[0] != "--ask-for-approval" || pair[1] != "untrusted" { return Err(unavailable()); }
            launch.args.drain(index..index + 2);
        }
        let started = Instant::now();
        launch.executable = native::verify(&launch.executable).map_err(|_| unavailable())?;
        let endpoint = Endpoint::new(root).map_err(|_| unavailable())?;
        let process =
            SessionProcess::spawn(command(&launch, cwd).arg("--listen").arg(&endpoint.address))
                .map_err(|_| unavailable())?;
        let mut service = Self {
            listener: Arc::new(Listener {
                process: Some(process),
                endpoint,
                sealed: AtomicBool::new(false),
            }),
            launch,
            cwd: cwd.into(),
        };
        loop {
            service.check_idle()?;
            if started.elapsed() >= timeout {
                return Err(unavailable());
            }
            if service
                .listener
                .endpoint
                .path
                .try_exists()
                .map_err(|_| unavailable())?
            {
                return Ok(service);
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn check_idle(&mut self) -> Result<(), AdapterError> {
        let listener = Arc::get_mut(&mut self.listener).ok_or_else(|| {
            failure(
                "client_attached",
                "Disconnect the current Codex client first",
                false,
            )
        })?;
        // Acquire exclusive ownership first: a concurrent drop may seal the
        // listener immediately before releasing the final client reference.
        if listener.sealed.load(Ordering::Acquire) {
            return Err(stop_unconfirmed());
        }
        if listener
            .process
            .as_mut()
            .ok_or_else(unavailable)?
            .child
            .try_wait()
            .map_err(|_| unavailable())?
            .is_some()
        {
            return Err(unavailable());
        }
        Ok(())
    }

    /// For `resume --remote <address> <verified thread id>` only. The caller
    /// remains responsible for confirming TUI exit before the next attach.
    pub fn remote(&mut self) -> Result<&str, AdapterError> {
        self.check_idle()?;
        if !self.listener.endpoint.path.exists() {
            return Err(unavailable());
        }
        Ok(&self.listener.endpoint.address)
    }

    /// Returns a raw RPC transport. The adapter must still initialize and
    /// check identity, permissions and model before permitting any writes.
    pub fn attach(&mut self, timeout: Duration) -> Result<AppServer, AdapterError> {
        self.remote()?;
        native::verify(&self.launch.executable).map_err(|_| unavailable())?;
        // Settings belong to the listener only; proxy is just a byte pipe.
        let mut proxy = self.launch.clone();
        proxy.args.clear();
        let mut command = command(&proxy, &self.cwd);
        command
            .args(["proxy", "--sock"])
            .arg(&self.listener.endpoint.path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let process = SessionProcess::spawn(&mut command).map_err(|_| unavailable())?;
        self.connect(process, timeout)
    }

    fn connect(
        &self,
        process: SessionProcess,
        timeout: Duration,
    ) -> Result<AppServer, AdapterError> {
        let mut client = AppServer {
            process: Some(process),
            input: None,
            output: mpsc::channel().1,
            observed: Default::default(),
            private: Some(Workers {
                threads: Vec::new(),
                listener: self.listener.clone(),
                confirmed: false,
            }),
        };
        // Install the drop guard before any fallible pipe or thread setup.
        if let Err(error) = Self::open_pipes(&mut client, timeout) {
            client.shutdown()?;
            return Err(error);
        }
        Ok(client)
    }

    fn open_pipes(client: &mut AppServer, timeout: Duration) -> Result<(), AdapterError> {
        let process = client.process.as_mut().ok_or_else(unavailable)?;
        let workers = client.private.as_mut().ok_or_else(unavailable)?;
        let mut stdin = process.child.stdin.take().ok_or_else(unavailable)?;
        let mut stdout = BufReader::new(process.child.stdout.take().ok_or_else(unavailable)?);
        let (ready, wait) = mpsc::sync_channel(1);
        let (frames, output) = mpsc::sync_channel(QUEUE_SIZE);
        let reader = thread::Builder::new()
            .name("matou-codex-proxy-read".into())
            .spawn(move || {
                if websocket::handshake(&mut stdin, &mut stdout).is_err() {
                    return;
                }
                let pipe = Arc::new(Mutex::new(stdin));
                if ready.send(pipe.clone()).is_err() {
                    return;
                }
                loop {
                    let frame = websocket::message(&mut stdout, |data| {
                        let mut pipe = pipe.lock().map_err(|_| io::ErrorKind::Other)?;
                        websocket::send(&mut *pipe, 10, data)
                    })
                    .map_err(|_| unavailable())
                    .and_then(|text| {
                        decode_inbound(&text).map_err(|_| invalid_frame("Invalid Codex response"))
                    });
                    let failed = frame.is_err();
                    if frames.send(frame).is_err() || failed {
                        break;
                    }
                }
            })
            .map_err(|_| unavailable())?;
        workers.threads.push(reader);
        let (write, jobs) = mpsc::sync_channel::<WriteJob>(1);
        let writer = wait
            .recv_timeout(timeout)
            .map_err(|_| unavailable())
            .and_then(|pipe| {
                thread::Builder::new()
                    .name("matou-codex-proxy-write".into())
                    .spawn(move || {
                        for job in jobs {
                            let result = pipe
                                .lock()
                                .map_err(|_| io::Error::from(io::ErrorKind::Other))
                                .and_then(|mut stdin| {
                                    websocket::send(&mut *stdin, 1, job.line.trim_end().as_bytes())
                                });
                            let failed = result.is_err();
                            if job.reply.send(result).is_err() || failed {
                                break;
                            }
                        }
                    })
                    .map_err(|_| unavailable())
            });
        workers.threads.push(writer?);
        client.input = Some(write);
        client.output = output;
        Ok(())
    }
}

fn stop_unconfirmed() -> AdapterError {
    failure("stop_unconfirmed", "Codex proxy stop unconfirmed", false)
}

// SessionProcess::terminate (including its Unix drop fallback) may wait for
// the OS. Transfer ownership so even that wait cannot block the caller.
fn stop_process(
    mut process: SessionProcess,
    threads: Vec<thread::JoinHandle<()>>,
) -> Result<(), AdapterError> {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("matou-codex-reap".into())
        .spawn(move || {
            let stopped = process.terminate().is_ok();
            drop(process);
            // A descendant can keep a pipe open indefinitely. The owner waits
            // only on the bounded receipt, never on these joins directly.
            let deadline = Instant::now() + Duration::from_millis(500);
            let drained = stopped
                && threads.into_iter().all(|worker| {
                    while !worker.is_finished() {
                        if Instant::now() >= deadline {
                            return false;
                        }
                        thread::sleep(Duration::from_millis(5));
                    }
                    worker.join().is_ok()
                });
            let _ = tx.send(drained);
        })
        .map_err(|_| stop_unconfirmed())?;
    match rx.recv_timeout(Duration::from_secs(2)) {
        Ok(true) => Ok(()),
        _ => Err(stop_unconfirmed()),
    }
}

pub(super) struct Workers {
    threads: Vec<thread::JoinHandle<()>>,
    listener: Arc<Listener>,
    confirmed: bool,
}

impl Workers {
    pub(super) fn register_reclaim(&self, signal: &crate::conversation::ShutdownSignal) -> io::Result<()> {
        if let Some(process) = &self.listener.process { process.register_reclaim(signal)?; }
        Ok(())
    }

    pub(super) fn stop(mut self, process: SessionProcess) -> Result<(), AdapterError> {
        stop_process(process, std::mem::take(&mut self.threads))?;
        self.confirmed = true;
        Ok(())
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        if !self.confirmed {
            self.listener.sealed.store(true, Ordering::Release);
        }
    }
}
