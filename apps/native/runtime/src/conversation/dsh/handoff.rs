//! A read-only profile probe runs before releasing the current writer. The
//! actual TUI must pass the same guarded open and attest its live settings.
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    conversation::{
        ProviderId,
        restore::{Baseline, Launch},
        session_process::SessionProcess,
    },
    dsh_launch::DshLaunchPlan,
    protocol::PermissionFact,
};

fn default_dsh_provider() -> String {
    "deepseek-official".into()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Settings {
    pub session_id: String,
    #[serde(default = "default_dsh_provider")]
    pub provider: String,
    credential_source: String,
    created: u64,
    cwd: std::path::PathBuf,
    pub model: String,
    pub effort: Option<String>,
    permission: String,
    plan: bool,
}

impl Settings {
    pub fn from_snapshot(snapshot: &Baseline) -> Result<Self> {
        let facts = &snapshot.facts;
        ensure!(
            facts.provider == ProviderId::Dsh
                && snapshot.matches_handoff(snapshot)
                && crate::dsh_catalog::is_session_id(&facts.id),
            "Missing native DSH settings"
        );
        let Some(PermissionFact::Dsh {
            workspace_write,
            full_access,
            plan,
        }) = facts.permission
        else {
            anyhow::bail!("Unverified DSH permissions")
        };
        let provider = facts
            .route
            .clone()
            .unwrap_or_else(default_dsh_provider);
        let managed = crate::conversation::restore::is_managed_dsh_provider(&provider);
        ensure!(
            provider == "deepseek-official" || managed,
            "Unverified DSH provider"
        );
        let effort = if managed {
            facts.effort.clone()
        } else {
            Some(facts.effort.clone().context("Missing DSH effort")?)
        };
        Ok(Self {
            session_id: facts.id.clone(),
            provider,
            credential_source: facts
                .token_source
                .clone()
                .context("Missing DSH account source")?,
            created: facts.dsh_created.context("Missing DSH creation time")?,
            cwd: facts.cwd.clone().context("Missing DSH project")?,
            model: facts.model.clone().context("Missing DSH model")?,
            effort,
            permission: if full_access {
                "danger-full-access"
            } else if workspace_write {
                "workspace-write"
            } else {
                "read-only"
            }
            .into(),
            plan,
        })
    }

    fn readback(self, before: &Baseline) -> Option<Baseline> {
        let original = Self::from_snapshot(before).ok()?;
        let managed = crate::conversation::restore::is_managed_dsh_provider(&self.provider);
        let valid_model_and_effort = if managed {
            !self.model.trim().is_empty()
                && self.effort.as_deref().is_none_or(|e| !e.trim().is_empty())
        } else {
            self.provider == "deepseek-official"
                && matou_native_core::dispatch_roles::model_options("dsh")
                    .iter()
                    .any(|(id, _)| *id == self.model)
                && matches!(self.effort.as_deref(), Some("off" | "low" | "high" | "max"))
        };
        if self.session_id != original.session_id
            || self.provider != original.provider
            || self.credential_source != original.credential_source
            || self.created != original.created
            || self.cwd != original.cwd
            || !valid_model_and_effort
        {
            return None;
        }
        let (workspace_write, full_access) = match self.permission.as_str() {
            "read-only" => (false, false),
            "workspace-write" => (true, false),
            "danger-full-access" => (true, true),
            _ => return None,
        };
        let mut actual = before.clone();
        actual.facts.permission = Some(PermissionFact::Dsh {
            workspace_write,
            full_access,
            plan: self.plan,
        });
        actual.facts.model = Some(self.model);
        actual.facts.effort = self.effort;
        actual.matches_handoff(&actual).then_some(actual)
    }
}

// DSH keeps its own managed login. A profile replacement must invalidate
// a live handoff just like an environment change. Never open the store or
// include its path, content or identifiers in the settings sent to the UI.
pub(crate) fn profile_revision(
    env: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
) -> Option<String> {
    let get = |key| {
        matou_native_core::pty::get_var(env, key)
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
    };
    let home = get("DSH_HOME").or_else(|| {
        let base = get("HOME");
        #[cfg(windows)]
        let base = base.or_else(|| get("USERPROFILE"));
        base.map(|p| p.join(".dsh"))
    })?;
    let path = home.join(".credentials.yaml");
    let meta = path.symlink_metadata().ok()?;
    if !path.is_absolute() || !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    #[cfg(unix)]
    let node = std::os::unix::fs::MetadataExt::ino(&meta);
    #[cfg(not(unix))]
    let node = 0;
    Some(format!(
        "{:?}/{node}/{}/{}",
        home.canonicalize().ok()?,
        meta.len(),
        modified.as_nanos()
    ))
}

pub(crate) fn check_launch(plan: &DshLaunchPlan, expected: &Baseline) -> Result<Baseline> {
    let env = &plan.environment;
    let actual = Launch::from_environment(ProviderId::Dsh, &plan.cwd, env)
        .snapshot(&plan.cwd, expected.facts.clone());
    ensure!(
        plan.mode.expected_session_id() == Some(&expected.facts.id)
            && actual.matches_handoff(expected)
            && match expected.facts.token_source.as_deref() {
                Some("file") => profile_revision(env).is_some(),
                Some("env") => matou_native_core::pty::get_var(env, "DEEPSEEK_API_KEY")
                    .is_some_and(|v| !v.is_empty()),
                Some("managed") => expected
                    .facts
                    .route
                    .as_deref()
                    .is_some_and(crate::conversation::restore::is_managed_dsh_provider),
                _ => false,
            },
        "DSH account, project or history location changed"
    );
    Ok(actual)
}

// The bridge only transports the live values. The owner holds the account
// fingerprint, expected identity and the single-use return challenge.
pub(crate) struct Guard {
    pub initial: Baseline,
    pub store: std::path::PathBuf,
    pub admitted: bool,
    request: Option<String>,
    last_nonce: Option<String>,
    last_state: Value,
    answer: Option<Result<Baseline, ()>>,
}

impl Guard {
    pub fn new(initial: Baseline, store: std::path::PathBuf) -> Self {
        Self {
            initial,
            store,
            admitted: false,
            request: None,
            last_nonce: None,
            last_state: Value::Null,
            answer: None,
        }
    }
    pub fn challenge(&mut self, directory: &Path) -> Result<()> {
        ensure!(
            self.admitted,
            "DSH terminal has not confirmed the original session"
        );
        let nonce = uuid::Uuid::new_v4().to_string();
        fs::write(directory.join("request"), &nonce)?;
        self.request = Some(nonce);
        self.answer = None;
        Ok(())
    }
    pub fn observe(&mut self, run: &str, payload: &Value) -> Option<Baseline> {
        if self.answer.is_some() {
            return None;
        }
        let proof = &payload["handoff"];
        let nonce = self.request.as_deref().or(self.last_nonce.as_deref()).unwrap_or(run);
        if proof["nonce"] != nonce
            || payload["event_type"] != "ready"
            || payload["session_id"] != self.initial.facts.id
            || payload["persisted"] != true
            || payload["ready"] != true
            || payload["foreground"] != true
        {
            return None;
        }
        if self.admitted && self.request.is_none() && proof["state"] == self.last_state {
            return None;
        }
        let actual = (payload["agent_status"] == "idle" && payload["pending_count"] == 0)
            .then(|| serde_json::from_value::<Settings>(proof["state"].clone()).ok())
            .flatten()
            .and_then(|s| s.readback(&self.initial));
        if self.request.is_some() {
            self.answer = Some(actual.ok_or(()));
            return None;
        }
        let actual = actual.filter(|b| self.admitted || b.matches_handoff(&self.initial))?;
        self.last_state = proof["state"].clone();
        self.admitted = true;
        Some(actual)
    }
    pub fn answer(&mut self) -> Option<Result<Baseline, ()>> {
        let result = self.answer.take()?;
        self.last_nonce = self.request.take();
        Some(result)
    }
}

pub(crate) fn write_profile(
    dir: &Path,
    root: &Path,
    expected: &Settings,
    run: Option<&str>,
    terminal: bool,
) -> Result<Vec<Value>> {
    ensure!(
        root.is_absolute() && root.to_str().is_some(),
        "Invalid DSH history location"
    );
    for (name, source) in [
        (
            "resume.mjs",
            include_str!("../../../control-assets/providers/dsh/resume.mjs"),
        ),
        (
            "writer.mjs",
            include_str!("../../../control-assets/providers/dsh/writer.mjs"),
        ),
        (
            "handoff.mjs",
            include_str!("../../../control-assets/providers/dsh/handoff.mjs"),
        ),
    ] {
        fs::write(dir.join(name), source)?;
    }
    // Windows' default TUI profile can otherwise select unrestricted writes
    // and no approvals. Never inherit those defaults from the target.
    let mut entries = vec![
        json!({"id":"session-persistence-jsonl", "disabled":true}),
        json!({"id":"sandbox-policy","config":{"mode":expected.permission,"workspaceRoot":expected.cwd}}),
        json!({"id":"approval","config":{"policy":"ask"}}),
        json!({"insert":[
            {"id":"matou-resume","name":"./dsh/resume.mjs","config":{"root":root}},
            {"id":"matou-handoff","name":"./dsh/handoff.mjs",
                "config":{"expected":expected,"probe":run.is_none(),"terminal":terminal,"runId":run}}
        ]}),
    ];
    if terminal {
        entries.push(json!({"id":"plan-mode","disabled":false}));
    }
    if run.is_none() {
        if terminal {
            entries.push(json!({"id":"dsh-tui-webserver","disabled":true}));
        }
        entries.push(
            json!({"id":if terminal {"dsh-tui"} else {"sdk-jsonrpc-server"}, "disabled":true}),
        );
    }
    Ok(entries)
}

#[derive(Debug)]
pub(crate) struct ProbeError(pub &'static str);

impl std::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

pub(crate) fn probe(
    data_root: &Path,
    plan: &DshLaunchPlan,
    before: &Baseline,
    terminal_dump: Option<&str>,
    route_patch: Option<&str>,
) -> Result<Baseline> {
    let candidate = check_launch(plan, before)
        .context(ProbeError("DSH 账号、项目目录或历史位置已变化"))?;
    let settings = Settings::from_snapshot(&candidate)?;
    let root =
        crate::owner::dsh_history_root(Some(&plan.environment)).context("Missing DSH history")?;
    let temp = tempfile::Builder::new()
        .prefix("dsh-check-")
        .tempdir_in(data_root)?;
    let dir = temp.path().join("dsh");
    fs::create_dir(&dir)?;
    let patch = temp.path().join("probe.yml");
    let entries = write_profile(&dir, &root, &settings, None, terminal_dump.is_some())?;
    let mut overlay = entries
        .iter()
        .map(|item| format!("- {item}\n"))
        .collect::<String>();
    if let Some(dump) = terminal_dump {
        overlay.push_str(&crate::dsh_launch::terminal_compatibility(dump));
        if settings.provider == "deepseek-official" {
            overlay.push_str(&crate::dsh_launch::managed_defaults(dump, &settings)?);
        }
    }
    if let Some(route_overlay) = route_patch {
        overlay.push_str(route_overlay);
        if !overlay.ends_with('\n') {
            overlay.push('\n');
        }
    }
    fs::write(&patch, overlay)?;
    let mut command = Command::new(&plan.executable);
    if terminal_dump.is_some() {
        command.arg("dsh-tui");
    } else {
        command.args(["--profile", "sdk"]);
    }
    command
        .arg("--patch")
        .arg(patch)
        .current_dir(&plan.cwd)
        .env_clear()
        .envs(&plan.environment)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut process = SessionProcess::spawn(&mut command)
        .context(ProbeError("无法启动 DSH 设置检查"))?;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(status) = process.child.try_wait()? {
            let stage = fs::read_to_string(dir.join("probe-stage")).unwrap_or_default();
            if !status.success() || stage != "complete" {
                // Only report fixed stage names. Profile output may include
                // user content, locations and provider configuration.
                eprintln!("[switch] DSH profile check exited with {status}");
                let reason = match stage.as_str() {
                    "route" => "服务连接或项目目录不一致",
                    "permission" => "无法沿用当前权限",
                    "model" => "无法沿用当前模型",
                    "history" => "未能核实原会话记录或仍有任务未完成",
                    "effort" => "无法沿用原会话的模型和推理强度",
                    "terminal" => "终端组件未能加载，请检查 DSH 终端安装",
                    "shutdown" => "DSH 组件未能正常就绪",
                    "complete" => "DSH 设置已核实，但检查程序未正常退出",
                    _ => "目标端未能启动，请检查 DSH 安装",
                };
                return Err(anyhow::Error::msg(ProbeError(reason)));
            }
            return Ok(candidate);
        }
        ensure!(
            Instant::now() < deadline,
            ProbeError("DSH 启动检查超时，请检查终端组件及项目目录的访问权限")
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
