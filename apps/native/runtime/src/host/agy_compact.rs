//! A one-shot print process owns the conversation only between two PTYs.
//! Neither its stdout (which may contain history) nor the environment is logged.
use super::*;
use std::{
    io::{BufRead, Read},
    process::{Command as Process, Stdio},
};

pub(super) struct Job {
    pub plan: antigravity_launch::LaunchPlan,
    pub home: PathBuf,
    pub windows: std::collections::BTreeMap<String, u64>,
}

impl Job {
    pub fn run(mut self, auto_root: Option<&Path>) -> Result<bool> {
        self.plan
            .use_shared_models(&self.home, &self.windows, &Value::Null)?;
        let id = self
            .plan
            .mode
            .conversation_id()
            .context("Missing original conversation")?;
        let target = &self.plan.route.as_ref().context("Missing summary route")?.0;
        // The default can be revoked while the original PTY is stopping.
        // Returning false follows the same recovery path as a missing checkpoint.
        if let Some(root) = auto_root {
            let store = ProviderConfigStore::new(root, ProviderConfigLocale::En);
            if !store.agy_auto_compaction(target)? {
                return Ok(false);
            }
        }
        let model = &target.model;
        let mut child = Process::new(&self.plan.executable)
            .args(&self.plan.argv)
            .args([
                "--output-format",
                "stream-json",
                "--print-timeout",
                "90s",
                "-p",
                "/compact",
            ])
            .env_clear()
            .envs(&self.plan.environment)
            .current_dir(&self.plan.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdout = child.stdout.take().context("Missing result stream")?;
        let (send, receive) = mpsc::channel();
        let read = thread::Builder::new()
            .name("agy-checkpoint".into())
            .spawn(move || {
                let mut out = Vec::new();
                if stdout.take(1024 * 1024 + 1).read_to_end(&mut out).is_ok()
                    && out.len() <= 1024 * 1024
                {
                    let _ = send.send(out);
                }
            });
        let deadline = Instant::now() + Duration::from_secs(100);
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(Some(_)) => return Ok(false),
                Ok(None) if read.is_ok() && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(40))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(false);
                }
            }
        }
        let data = receive.recv_timeout(Duration::from_secs(1))?;
        verify(&data, id, model)
    }
}

fn verify(data: &[u8], id: &str, model: &str) -> Result<bool> {
    let mut init = false;
    let mut checkpoint = false;
    let mut success = false;
    for line in data.lines() {
        let event: Value = serde_json::from_str(&line?)?;
        let kind = event["event"].as_str().context("Invalid event")?;
        let body = &event[kind];
        ensure!(
            !success
                && event.get("conversation_id").is_none_or(|v| v == id)
                && body.get("conversation_id").is_none_or(|v| v == id),
            "Conversation changed"
        );
        match kind {
            "init" => {
                ensure!(
                    !init && event["conversation_id"] == id && body["model"] == model,
                    "Unexpected compact model"
                );
                init = true;
            }
            "step_update" if init => match body["step_type"].as_str() {
                Some("checkpoint") => {
                    ensure!(body["conversation_id"] == id, "Unbound checkpoint");
                    checkpoint = true;
                }
                Some("error_message" | "agent_response" | "tool_call") => return Ok(false),
                _ => {}
            },
            "result" if checkpoint => {
                success = body["status"] == "SUCCESS" && body["conversation_id"] == id
            }
            _ => return Ok(false),
        }
    }
    Ok(success)
}
