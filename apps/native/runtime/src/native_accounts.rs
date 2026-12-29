//! Native CLI account managers for Codex (`~/.codex/auth.json` + `codex login`)
//! and Antigravity (`agy login --status`, `agy usage --json`, `agy logout`/`login`).
//!
//! Never logs or returns raw tokens/secrets to the desktop UI; only public
//! metadata (email, plan, quota percentages, status) crosses the IPC boundary.
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::Engine as _;
use matou_native_core::agent_cli::AgentCli;
#[cfg(unix)]
use matou_native_core::provider_launch::resolve_command_with_login_path;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::codex_launch::resolve_executable;

const STATUS_TIMEOUT: Duration = Duration::from_secs(6);
const USAGE_TIMEOUT: Duration = Duration::from_secs(20);
const LOGOUT_TIMEOUT: Duration = Duration::from_secs(8);
const USAGE_CACHE_TTL: Duration = Duration::from_secs(180);

// ---------------------------------------------------------------------------
// Public protocol types
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum CodexAccountCommand {
    List,
    Refresh,
    Switch { id: String },
    AddLogin,
    CancelLogin,
    Rename { id: String, name: String },
    Remove { id: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexAccount {
    pub id: String,
    pub name: String,
    pub email: String,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub needs_login: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexAccountsState {
    pub accounts: Vec<CodexAccount>,
    pub current_id: Option<String>,
    pub cli_available: bool,
    pub signed_in: bool,
    pub login_in_progress: bool,
    pub error: Option<String>,
    pub switched: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum AgyAccountCommand {
    Status,
    RefreshUsage,
    SwitchAccount,
    CancelLogin,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgyQuotaBucket {
    pub id: String,
    pub label: String,
    pub used_percent: f64,
    #[serde(default)]
    pub resets_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgyAccountState {
    pub cli_available: bool,
    pub signed_in: bool,
    pub email: Option<String>,
    pub quota: Vec<AgyQuotaBucket>,
    pub quota_loading: bool,
    pub login_in_progress: bool,
    pub error: Option<String>,
    pub switched: bool,
}

// ---------------------------------------------------------------------------
// Internal manifest + auth.json inspection
// ---------------------------------------------------------------------------

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexManifest {
    accounts: Vec<CodexAccount>,
    current_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedCodexAuth {
    email: Option<String>,
    plan: Option<String>,
    account_id: Option<String>,
    auth_mode: Option<String>,
    has_credentials: bool,
}

fn friendly_codex_plan(raw: &str) -> Option<String> {
    let label = raw.trim().to_ascii_lowercase();
    if label.is_empty() || label == "unknown" {
        return None;
    }
    let mapped = match label.as_str() {
        "free" => "Free",
        "go" => "Go",
        "plus" => "Plus",
        "prolite" => "Pro 100",
        "pro" => "Pro 200",
        "promax" => "Pro 500",
        "team" | "self_serve_business_usage_based" => "Business",
        "self_serve_business_prolite" => "Business Premium",
        "business" | "ent26" => "Enterprise",
        "edu" => "Edu",
        "edu_plus" => "Edu Plus",
        "edu_pro" => "Edu Pro",
        _ if label.starts_with("enterprise") => "Enterprise",
        _ => {
            return Some(
                label
                    .split(['_', '-', ' '])
                    .filter_map(|word| {
                        let mut chars = word.chars();
                        Some(chars.next()?.to_uppercase().collect::<String>() + chars.as_str())
                    })
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        }
    };
    Some(mapped.to_owned())
}

fn parse_codex_auth_bytes(bytes: &[u8]) -> Option<ParsedCodexAuth> {
    let root: Value = serde_json::from_slice(bytes).ok()?;
    let auth_mode = root["auth_mode"].as_str().map(str::to_owned);
    let tokens = &root["tokens"];
    let account_id = tokens["account_id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    let mut email = None;
    let mut plan = None;
    if let Some(id_token) = tokens["id_token"].as_str()
        && let Some(payload_b64) = id_token.split('.').nth(1)
        && let Ok(decoded) = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload_b64)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload_b64))
        && let Ok(claims) = serde_json::from_slice::<Value>(&decoded)
    {
        email = claims["email"]
            .as_str()
            .map(str::trim)
            .filter(|s| s.contains('@') && !s.chars().any(char::is_whitespace))
            .map(str::to_owned);
        plan = claims["https://api.openai.com/auth"]["chatgpt_plan_type"]
            .as_str()
            .and_then(friendly_codex_plan);
    }
    let has_tokens = tokens["access_token"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty())
        || tokens["id_token"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty());
    let has_api_key = root["OPENAI_API_KEY"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty());
    Some(ParsedCodexAuth {
        email,
        plan,
        account_id,
        auth_mode,
        has_credentials: has_tokens || has_api_key,
    })
}

fn codex_auth_path(env: &BTreeMap<OsString, OsString>) -> Option<PathBuf> {
    if let Some(codex_home) = env_string(env, "CODEX_HOME")
        .filter(|s| !s.trim().is_empty())
    {
        return Some(PathBuf::from(codex_home).join("auth.json"));
    }
    let home = env_string(env, "HOME")
        .or_else(|| env_string(env, "USERPROFILE"))
        .filter(|s| !s.trim().is_empty())?;
    Some(PathBuf::from(home).join(".codex").join("auth.json"))
}

fn env_string(env: &BTreeMap<OsString, OsString>, key: &str) -> Option<String> {
    env.iter()
        .find(|(k, _)| k.to_string_lossy().eq_ignore_ascii_case(key))
        .and_then(|(_, v)| v.to_str())
        .map(str::to_owned)
}

fn resolve_cli(cli: AgentCli, env: &BTreeMap<OsString, OsString>) -> Option<(PathBuf, BTreeMap<OsString, OsString>)> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let selected = cli.command(env);
    let command = selected.as_path();
    if let Some(exec) = resolve_executable(command, &cwd, env) {
        return Some((exec, env.clone()));
    }
    #[cfg(unix)]
    {
        let mut recovered = env.clone();
        if let Ok(exec) = resolve_command_with_login_path(command, &cwd, &mut recovered) {
            return Some((exec, recovered));
        }
    }
    None
}

fn write_private_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let tmp = path.with_extension(format!(
        "tmp-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    {
        use io::Write;
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all().ok();
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

fn spawn_cli_command(
    exec: &Path,
    args: &[&str],
    env: &BTreeMap<OsString, OsString>,
    capture_output: bool,
) -> io::Result<Child> {
    let mut cmd = Command::new(exec);
    cmd.args(args)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null());
    if capture_output {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    } else {
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd.spawn()
}

fn kill_child(child: &mut Child) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn run_capture_with_timeout(
    exec: &Path,
    args: &[&str],
    env: &BTreeMap<OsString, OsString>,
    timeout: Duration,
) -> io::Result<(Option<i32>, String)> {
    let mut child = spawn_cli_command(exec, args, env, true)?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stdout {
            let _ = io::Read::read_to_end(&mut s, &mut buf);
        }
        buf
    });
    let err_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stderr {
            let _ = io::Read::read_to_end(&mut s, &mut buf);
        }
        buf
    });
    let deadline = Instant::now() + timeout;
    let code = loop {
        match child.try_wait()? {
            Some(status) => break status.code(),
            None if Instant::now() >= deadline => {
                kill_child(&mut child);
                return Err(io::Error::new(io::ErrorKind::TimedOut, "command timed out"));
            }
            None => thread::sleep(Duration::from_millis(25)),
        }
    };
    let mut combined = out_reader.join().unwrap_or_default();
    let err_bytes = err_reader.join().unwrap_or_default();
    if !err_bytes.is_empty() {
        if !combined.is_empty() {
            combined.push(b'\n');
        }
        combined.extend_from_slice(&err_bytes);
    }
    Ok((code, String::from_utf8_lossy(&combined).into_owned()))
}

// ---------------------------------------------------------------------------
// Antigravity parsers
// ---------------------------------------------------------------------------

pub(crate) fn parse_agy_login_status(code: Option<i32>, output: &str) -> (bool, Option<String>) {
    if code != Some(0) {
        return (false, None);
    }
    // Typical output: "Signed in as icesword986@gmail.com (Google OAuth)."
    let email = output
        .split_whitespace()
        .map(|tok| tok.trim_matches(|c: char| matches!(c, '(' | ')' | '.' | ',' | '"' | '\'')))
        .find(|tok| tok.contains('@') && tok.contains('.') && tok.len() <= 160)
        .map(str::to_owned);
    (true, email)
}

pub(crate) fn parse_agy_usage_json(output: &str) -> Option<Vec<AgyQuotaBucket>> {
    // Strip any spinner/prefix text before the JSON object.
    let start = output.find('{')?;
    let end = output.rfind('}')?;
    let root: Value = serde_json::from_str(&output[start..=end]).ok()?;
    let groups = root["command"]["data"]["groups"].as_array()?;
    let mut buckets_raw = Vec::new();
    for group in groups {
        if let Some(items) = group["buckets"].as_array() {
            buckets_raw.extend(items.iter());
        }
    }
    let ordered = [
        ("gemini-5h", "Gemini 5h"),
        ("gemini-weekly", "Gemini 每周"),
        ("3p-5h", "Claude 5h"),
        ("3p-weekly", "Claude 每周"),
    ];
    let mut result = Vec::new();
    for (id, label) in ordered {
        let Some(bucket) = buckets_raw.iter().find(|b| b["id"] == id) else {
            continue;
        };
        let Some(rem) = bucket["remaining_fraction"].as_f64() else {
            continue;
        };
        let used_percent = ((1.0 - rem.clamp(0.0, 1.0)) * 100.0).clamp(0.0, 100.0);
        let resets_at = bucket["reset_time"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        result.push(AgyQuotaBucket {
            id: id.into(),
            label: label.into(),
            used_percent,
            resets_at,
        });
    }
    Some(result)
}

// ---------------------------------------------------------------------------
// Codex Manager
// ---------------------------------------------------------------------------

struct ActiveCodexLogin {
    request_id: u64,
    child: Child,
    previous_auth: Option<Vec<u8>>,
    previous_current_id: Option<String>,
}

struct CodexManager {
    dir: PathBuf,
    env: BTreeMap<OsString, OsString>,
    manifest: CodexManifest,
    cli_available: bool,
    signed_in: bool,
    active_login: Option<ActiveCodexLogin>,
}

impl CodexManager {
    fn new(data_root: &Path, env: BTreeMap<OsString, OsString>) -> Self {
        let dir = data_root.join("codex-accounts");
        let manifest = Self::read_manifest(&dir);
        Self {
            dir,
            env,
            manifest,
            cli_available: false,
            signed_in: false,
            active_login: None,
        }
    }

    fn manifest_path(dir: &Path) -> PathBuf {
        dir.join("manifest.json")
    }

    fn snapshot_path(&self, id: &str) -> PathBuf {
        self.dir.join("snapshots").join(format!("{id}.json"))
    }

    fn read_manifest(dir: &Path) -> CodexManifest {
        fs::read(Self::manifest_path(dir))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save_manifest(&self) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(&self.manifest)
            .map_err(|e| io::Error::other(e.to_string()))?;
        write_private_atomic(&Self::manifest_path(&self.dir), &bytes)
    }

    fn sync_from_disk(&mut self) {
        self.cli_available = resolve_cli(AgentCli::Codex, &self.env).is_some();
        let Some(auth_path) = codex_auth_path(&self.env) else {
            self.signed_in = false;
            return;
        };
        let Ok(bytes) = fs::read(&auth_path) else {
            self.signed_in = false;
            return;
        };
        let Some(parsed) = parse_codex_auth_bytes(&bytes) else {
            self.signed_in = false;
            return;
        };
        self.signed_in = parsed.has_credentials;
        if !parsed.has_credentials {
            return;
        }
        // Only auto-adopt ChatGPT OAuth logins (or identifiable emails/account_ids).
        if parsed.email.is_none() && parsed.account_id.is_none() {
            return;
        }
        let email = parsed
            .email
            .clone()
            .unwrap_or_else(|| parsed.account_id.clone().unwrap_or_else(|| "Codex".into()));
        let matched_idx = self.manifest.accounts.iter().position(|acct| {
            parsed
                .account_id
                .as_deref()
                .is_some_and(|aid| acct.account_id.as_deref() == Some(aid))
                || (!acct.email.is_empty() && acct.email.eq_ignore_ascii_case(&email))
        });
        let id = if let Some(idx) = matched_idx {
            let acct = &mut self.manifest.accounts[idx];
            acct.email = email;
            if parsed.plan.is_some() {
                acct.plan = parsed.plan;
            }
            if parsed.account_id.is_some() {
                acct.account_id = parsed.account_id;
            }
            acct.needs_login = false;
            acct.id.clone()
        } else {
            let id = Uuid::new_v4().to_string();
            let default_name = email
                .split('@')
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or("Codex")
                .to_owned();
            self.manifest.accounts.push(CodexAccount {
                id: id.clone(),
                name: default_name,
                email,
                plan: parsed.plan,
                account_id: parsed.account_id,
                needs_login: false,
            });
            id
        };
        let _ = write_private_atomic(&self.snapshot_path(&id), &bytes);
        self.manifest.current_id = Some(id);
        let _ = self.save_manifest();
    }

    fn state(&self, error: Option<String>, switched: bool) -> CodexAccountsState {
        CodexAccountsState {
            accounts: self.manifest.accounts.clone(),
            current_id: self.manifest.current_id.clone(),
            cli_available: self.cli_available,
            signed_in: self.signed_in,
            login_in_progress: self.active_login.is_some(),
            error,
            switched,
        }
    }

    fn switch_to(&mut self, id: &str) -> Result<bool, String> {
        let Some(auth_path) = codex_auth_path(&self.env) else {
            return Err("找不到本机 Codex 配置目录（~/.codex）。".into());
        };
        if !self.manifest.accounts.iter().any(|a| a.id == id) {
            return Err("目标 Codex 账号不存在。".into());
        }
        // Snapshot current auth.json before overwriting so rotated refresh tokens stay fresh.
        self.sync_from_disk();
        let snap_path = self.snapshot_path(id);
        let target_bytes = fs::read(&snap_path).map_err(|_| {
            "找不到该账号的本地凭据副本，请重新登录添加。".to_owned()
        })?;
        write_private_atomic(&auth_path, &target_bytes)
            .map_err(|e| format!("写入 ~/.codex/auth.json 失败：{e}"))?;
        self.manifest.current_id = Some(id.to_owned());
        self.signed_in = true;
        let _ = self.save_manifest();
        Ok(true)
    }

    fn start_add_login(&mut self, request_id: u64) -> Result<(), String> {
        if self.active_login.is_some() {
            return Err("已有正在进行的 Codex 登录，请先完成或取消。".into());
        }
        self.sync_from_disk();
        let Some((exec, env)) = resolve_cli(AgentCli::Codex, &self.env) else {
            return Err("未找到本机 `codex` 客户端。".into());
        };
        let previous_auth = codex_auth_path(&self.env).and_then(|p| fs::read(p).ok());
        let previous_current_id = self.manifest.current_id.clone();
        let child = spawn_cli_command(&exec, &["login"], &env, false)
            .map_err(|e| format!("无法启动 `codex login`：{e}"))?;
        self.active_login = Some(ActiveCodexLogin {
            request_id,
            child,
            previous_auth,
            previous_current_id,
        });
        Ok(())
    }

    fn cancel_login(&mut self) -> Option<u64> {
        let mut active = self.active_login.take()?;
        kill_child(&mut active.child);
        if let (Some(bytes), Some(path)) = (active.previous_auth, codex_auth_path(&self.env)) {
            let _ = write_private_atomic(&path, &bytes);
        }
        self.manifest.current_id = active.previous_current_id;
        let _ = self.save_manifest();
        self.sync_from_disk();
        Some(active.request_id)
    }

    fn poll_login(&mut self) -> Option<(u64, CodexAccountsState)> {
        let status = match self.active_login.as_mut()?.child.try_wait() {
            Ok(Some(status)) => Ok(status),
            Ok(None) => return None,
            Err(err) => Err(err),
        };
        let active = self.active_login.take()?;
        match status {
            Ok(exit) if exit.success() => {
                let before = active.previous_current_id.clone();
                self.sync_from_disk();
                let switched = self.manifest.current_id != before || self.signed_in;
                Some((active.request_id, self.state(None, switched)))
            }
            _ => {
                if let (Some(bytes), Some(path)) = (active.previous_auth, codex_auth_path(&self.env)) {
                    let _ = write_private_atomic(&path, &bytes);
                }
                self.manifest.current_id = active.previous_current_id;
                let _ = self.save_manifest();
                self.sync_from_disk();
                Some((
                    active.request_id,
                    self.state(
                        Some("Codex 登录未完成或已取消，已保留原有账号。".into()),
                        false,
                    ),
                ))
            }
        }
    }

    fn rename(&mut self, id: &str, name: &str) -> Result<(), String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("账号名称不能为空。".into());
        }
        let Some(acct) = self.manifest.accounts.iter_mut().find(|a| a.id == id) else {
            return Err("目标 Codex 账号不存在。".into());
        };
        acct.name = trimmed.to_owned();
        self.save_manifest().map_err(|e| format!("保存名称失败：{e}"))
    }

    fn remove(&mut self, id: &str) -> Result<bool, String> {
        let Some(pos) = self.manifest.accounts.iter().position(|a| a.id == id) else {
            return Err("目标 Codex 账号不存在。".into());
        };
        let was_current = self.manifest.current_id.as_deref() == Some(id);
        let fallback_id = if was_current {
            self.manifest
                .accounts
                .iter()
                .find(|a| a.id != id)
                .map(|a| a.id.clone())
        } else {
            None
        };
        let mut switched = false;
        if let Some(next_id) = fallback_id {
            switched = self.switch_to(&next_id)?;
        } else if was_current {
            self.manifest.current_id = None;
        }
        if let Some(idx) = self.manifest.accounts.iter().position(|a| a.id == id) {
            self.manifest.accounts.remove(idx);
        } else {
            let _ = pos;
        }
        let _ = fs::remove_file(self.snapshot_path(id));
        self.save_manifest().map_err(|e| format!("移除失败：{e}"))?;
        Ok(switched)
    }
}

// ---------------------------------------------------------------------------
// Antigravity Manager (Option 2A — official CLI commands only)
// ---------------------------------------------------------------------------

struct ActiveAgyLogin {
    request_id: u64,
    child: Child,
    previous_email: Option<String>,
}

struct AgyManager {
    env: BTreeMap<OsString, OsString>,
    state: AgyAccountState,
    last_usage_at: Option<Instant>,
    usage_rx: Option<(u64, mpsc::Receiver<Option<Vec<AgyQuotaBucket>>>)>,
    active_login: Option<ActiveAgyLogin>,
}

impl AgyManager {
    fn new(env: BTreeMap<OsString, OsString>) -> Self {
        Self {
            env,
            state: AgyAccountState::default(),
            last_usage_at: None,
            usage_rx: None,
            active_login: None,
        }
    }

    fn check_status(&mut self) {
        let Some((exec, env)) = resolve_cli(AgentCli::Agy, &self.env) else {
            self.state.cli_available = false;
            self.state.signed_in = false;
            self.state.email = None;
            self.state.quota.clear();
            return;
        };
        self.state.cli_available = true;
        match run_capture_with_timeout(&exec, &["login", "--status"], &env, STATUS_TIMEOUT) {
            Ok((code, out)) => {
                let (signed_in, email) = parse_agy_login_status(code, &out);
                if self.state.email != email {
                    self.state.quota.clear();
                    self.last_usage_at = None;
                }
                self.state.signed_in = signed_in;
                self.state.email = email;
                self.state.error = None;
            }
            Err(_) => {
                self.state.error = Some("检查 Antigravity 本机登录状态超时，请稍后重试。".into());
            }
        }
    }

    fn spawn_usage_if_needed(&mut self, request_id: u64, force: bool) {
        if !self.state.signed_in {
            self.state.quota_loading = false;
            return;
        }
        if !force
            && self
                .last_usage_at
                .is_some_and(|t| t.elapsed() < USAGE_CACHE_TTL)
            && !self.state.quota.is_empty()
        {
            self.state.quota_loading = false;
            return;
        }
        if self.usage_rx.is_some() {
            return;
        }
        let Some((exec, env)) = resolve_cli(AgentCli::Agy, &self.env) else {
            return;
        };
        self.state.quota_loading = true;
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("matou-agy-usage".into())
            .spawn(move || {
                let parsed = run_capture_with_timeout(
                    &exec,
                    &["usage", "--json"],
                    &env,
                    USAGE_TIMEOUT,
                )
                .ok()
                .and_then(|(code, out)| (code == Some(0)).then(|| parse_agy_usage_json(&out)).flatten());
                let _ = tx.send(parsed);
            })
            .ok();
        self.usage_rx = Some((request_id, rx));
    }

    fn start_switch(&mut self, request_id: u64) -> Result<(), String> {
        if self.active_login.is_some() {
            return Err("已有正在进行的 Antigravity 登录，请先完成或取消。".into());
        }
        let Some((exec, env)) = resolve_cli(AgentCli::Agy, &self.env) else {
            return Err("未找到本机 `agy` 客户端。".into());
        };
        let previous_email = self.state.email.clone();
        // Official switch path: logout current account first if signed in, then run `agy login`.
        if self.state.signed_in {
            let _ = run_capture_with_timeout(&exec, &["logout"], &env, LOGOUT_TIMEOUT);
        }
        let child = spawn_cli_command(&exec, &["login"], &env, false)
            .map_err(|e| format!("无法启动 `agy login`：{e}"))?;
        self.state.login_in_progress = true;
        self.state.error = None;
        self.state.switched = false;
        self.active_login = Some(ActiveAgyLogin {
            request_id,
            child,
            previous_email,
        });
        Ok(())
    }

    fn cancel_login(&mut self) -> Option<u64> {
        let mut active = self.active_login.take()?;
        kill_child(&mut active.child);
        self.state.login_in_progress = false;
        self.check_status();
        Some(active.request_id)
    }

    fn poll(&mut self) -> Vec<(u64, AgyAccountState)> {
        let mut out = Vec::new();
        if let Some((req_id, rx)) = &self.usage_rx {
            match rx.try_recv() {
                Ok(parsed) => {
                    let req_id = *req_id;
                    self.usage_rx = None;
                    self.state.quota_loading = false;
                    if let Some(buckets) = parsed {
                        self.state.quota = buckets;
                        self.last_usage_at = Some(Instant::now());
                    }
                    let mut snap = self.state.clone();
                    snap.switched = false;
                    out.push((req_id, snap));
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    let req_id = *req_id;
                    self.usage_rx = None;
                    self.state.quota_loading = false;
                    let mut snap = self.state.clone();
                    snap.switched = false;
                    out.push((req_id, snap));
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(active) = self.active_login.as_mut() {
            match active.child.try_wait() {
                Ok(Some(exit)) => {
                    let active = self.active_login.take().unwrap();
                    self.state.login_in_progress = false;
                    self.check_status();
                    if exit.success() && self.state.signed_in {
                        let switched =
                            self.state.email != active.previous_email || self.state.signed_in;
                        self.state.switched = switched;
                        self.state.error = None;
                        self.spawn_usage_if_needed(active.request_id, true);
                        out.push((active.request_id, self.state.clone()));
                        self.state.switched = false;
                    } else {
                        self.state.switched = false;
                        self.state.error = Some("Antigravity 登录未完成或已取消。".into());
                        out.push((active.request_id, self.state.clone()));
                    }
                }
                Ok(None) => {}
                Err(_) => {
                    let active = self.active_login.take().unwrap();
                    self.state.login_in_progress = false;
                    self.state.error = Some("Antigravity 登录进程异常退出。".into());
                    out.push((active.request_id, self.state.clone()));
                }
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Background Worker
// ---------------------------------------------------------------------------

pub enum NativeAccountRequest {
    Codex(u64, CodexAccountCommand),
    Agy(u64, AgyAccountCommand),
}

pub enum NativeAccountReply {
    Codex(u64, CodexAccountsState),
    Agy(u64, AgyAccountState),
}

pub struct NativeAccountWorker {
    requests: Option<mpsc::Sender<NativeAccountRequest>>,
    pub replies: mpsc::Receiver<NativeAccountReply>,
    thread: Option<thread::JoinHandle<()>>,
}

impl NativeAccountWorker {
    pub fn start(data_root: PathBuf, env: BTreeMap<OsString, OsString>) -> io::Result<Self> {
        let (req_tx, req_rx) = mpsc::channel::<NativeAccountRequest>();
        let (rep_tx, rep_rx) = mpsc::channel::<NativeAccountReply>();
        let thread = thread::Builder::new()
            .name("matou-native-accounts".into())
            .spawn(move || {
                let mut codex = CodexManager::new(&data_root, env.clone());
                let mut agy = AgyManager::new(env);
                loop {
                    if let Some((req_id, state)) = codex.poll_login()
                        && rep_tx.send(NativeAccountReply::Codex(req_id, state)).is_err()
                    {
                        break;
                    }
                    for (req_id, state) in agy.poll() {
                        if rep_tx.send(NativeAccountReply::Agy(req_id, state)).is_err() {
                            return;
                        }
                    }
                    let polling = codex.active_login.is_some()
                        || agy.active_login.is_some()
                        || agy.usage_rx.is_some();
                    let next = if polling {
                        req_rx.recv_timeout(Duration::from_millis(80))
                    } else {
                        req_rx
                            .recv()
                            .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
                    };
                    let req = match next {
                        Ok(req) => req,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    match req {
                        NativeAccountRequest::Codex(req_id, cmd) => {
                            let state = match cmd {
                                CodexAccountCommand::List | CodexAccountCommand::Refresh => {
                                    codex.sync_from_disk();
                                    codex.state(None, false)
                                }
                                CodexAccountCommand::Switch { id } => match codex.switch_to(&id) {
                                    Ok(switched) => codex.state(None, switched),
                                    Err(err) => codex.state(Some(err), false),
                                },
                                CodexAccountCommand::AddLogin => match codex.start_add_login(req_id) {
                                    Ok(()) => codex.state(None, false),
                                    Err(err) => codex.state(Some(err), false),
                                },
                                CodexAccountCommand::CancelLogin => {
                                    let _ = codex.cancel_login();
                                    codex.state(None, false)
                                }
                                CodexAccountCommand::Rename { id, name } => {
                                    match codex.rename(&id, &name) {
                                        Ok(()) => codex.state(None, false),
                                        Err(err) => codex.state(Some(err), false),
                                    }
                                }
                                CodexAccountCommand::Remove { id } => match codex.remove(&id) {
                                    Ok(switched) => codex.state(None, switched),
                                    Err(err) => codex.state(Some(err), false),
                                },
                            };
                            if rep_tx.send(NativeAccountReply::Codex(req_id, state)).is_err() {
                                break;
                            }
                        }
                        NativeAccountRequest::Agy(req_id, cmd) => {
                            let state = match cmd {
                                AgyAccountCommand::Status => {
                                    agy.check_status();
                                    agy.spawn_usage_if_needed(req_id, false);
                                    let mut snap = agy.state.clone();
                                    snap.switched = false;
                                    snap
                                }
                                AgyAccountCommand::RefreshUsage => {
                                    agy.check_status();
                                    agy.spawn_usage_if_needed(req_id, true);
                                    let mut snap = agy.state.clone();
                                    snap.switched = false;
                                    snap
                                }
                                AgyAccountCommand::SwitchAccount => match agy.start_switch(req_id) {
                                    Ok(()) => agy.state.clone(),
                                    Err(err) => {
                                        let mut snap = agy.state.clone();
                                        snap.error = Some(err);
                                        snap.switched = false;
                                        snap
                                    }
                                },
                                AgyAccountCommand::CancelLogin => {
                                    let _ = agy.cancel_login();
                                    let mut snap = agy.state.clone();
                                    snap.switched = false;
                                    snap
                                }
                            };
                            if rep_tx.send(NativeAccountReply::Agy(req_id, state)).is_err() {
                                break;
                            }
                        }
                    }
                }
                let _ = codex.cancel_login();
                let _ = agy.cancel_login();
            })?;
        Ok(Self {
            requests: Some(req_tx),
            replies: rep_rx,
            thread: Some(thread),
        })
    }

    pub fn send_codex(&self, request_id: u64, command: CodexAccountCommand) -> bool {
        self.requests
            .as_ref()
            .is_some_and(|tx| tx.send(NativeAccountRequest::Codex(request_id, command)).is_ok())
    }

    pub fn send_agy(&self, request_id: u64, command: AgyAccountCommand) -> bool {
        self.requests
            .as_ref()
            .is_some_and(|tx| tx.send(NativeAccountRequest::Agy(request_id, command)).is_ok())
    }
}

impl Drop for NativeAccountWorker {
    fn drop(&mut self) {
        self.requests.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fake_jwt(email: &str, plan: &str) -> String {
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"none"}"#);
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
            json!({
                "email": email,
                "https://api.openai.com/auth": { "chatgpt_plan_type": plan }
            })
            .to_string(),
        );
        format!("{header}.{payload}.sig")
    }

    fn fake_auth_bytes(email: &str, plan: &str, account_id: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "id_token": fake_jwt(email, plan),
                "access_token": "tok-placeholder",
                "account_id": account_id
            }
        }))
        .unwrap()
    }

    #[test]
    fn codex_manager_auto_adopts_switches_renames_and_removes() {
        let tmp = tempfile::tempdir().unwrap();
        let data_root = tmp.path().join("matou");
        let codex_home = tmp.path().join("codex");
        fs::create_dir_all(&codex_home).unwrap();
        let auth_file = codex_home.join("auth.json");
        fs::write(&auth_file, fake_auth_bytes("one@example.com", "promax", "acct-1")).unwrap();

        let mut env = BTreeMap::new();
        env.insert(OsString::from("CODEX_HOME"), codex_home.as_os_str().to_owned());

        let mut mgr = CodexManager::new(&data_root, env);
        mgr.sync_from_disk();
        let s1 = mgr.state(None, false);
        assert!(s1.signed_in);
        assert_eq!(s1.accounts.len(), 1);
        assert_eq!(s1.accounts[0].email, "one@example.com");
        assert_eq!(s1.accounts[0].plan.as_deref(), Some("Pro 500"));
        let id1 = s1.accounts[0].id.clone();

        // Simulate signing in a second account externally -> sync adopts it into pool.
        fs::write(&auth_file, fake_auth_bytes("two@example.com", "plus", "acct-2")).unwrap();
        mgr.sync_from_disk();
        let s2 = mgr.state(None, false);
        assert_eq!(s2.accounts.len(), 2);
        let id2 = s2.current_id.clone().unwrap();
        assert_ne!(id1, id2);

        // Switch back to account 1 -> auth.json bytes restore account 1.
        assert!(mgr.switch_to(&id1).unwrap());
        let after = parse_codex_auth_bytes(&fs::read(&auth_file).unwrap()).unwrap();
        assert_eq!(after.email.as_deref(), Some("one@example.com"));
        assert_eq!(after.plan.as_deref(), Some("Pro 500"));

        // Rename account 1.
        mgr.rename(&id1, "主力号").unwrap();
        assert_eq!(
            mgr.manifest.accounts.iter().find(|a| a.id == id1).unwrap().name,
            "主力号"
        );

        // Remove active account 1 -> automatically falls back to account 2.
        assert!(mgr.remove(&id1).unwrap());
        assert_eq!(mgr.manifest.accounts.len(), 1);
        assert_eq!(mgr.manifest.current_id.as_deref(), Some(id2.as_str()));
        let after_rm = parse_codex_auth_bytes(&fs::read(&auth_file).unwrap()).unwrap();
        assert_eq!(after_rm.email.as_deref(), Some("two@example.com"));
    }

    #[test]
    fn agy_parsers_extract_email_and_four_quota_buckets() {
        assert_eq!(
            parse_agy_login_status(Some(0), "Signed in as user@example.com (Google OAuth).\n"),
            (true, Some("user@example.com".into()))
        );
        assert_eq!(parse_agy_login_status(Some(1), "Not signed in"), (false, None));

        let sample = r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
            {"name":"Gemini Models","buckets":[
                {"id":"gemini-weekly","remaining_fraction":0.93,"reset_time":"2026-12-30T04:22:59Z"},
                {"id":"gemini-5h","remaining_fraction":0.71,"reset_time":"2026-12-29T09:56:37Z"}
            ]},
            {"name":"Claude and GPT models","buckets":[
                {"id":"3p-weekly","remaining_fraction":0.26,"reset_time":"2026-12-30T17:43:36Z"},
                {"id":"3p-5h","remaining_fraction":0.99,"reset_time":"2026-12-29T10:43:26Z"}
            ]}
        ]}}}"#;
        let buckets = parse_agy_usage_json(sample).unwrap();
        assert_eq!(buckets.len(), 4);
        assert_eq!(buckets[0].id, "gemini-5h");
        assert!((buckets[0].used_percent - 29.0).abs() < 0.01);
        assert_eq!(buckets[3].id, "3p-weekly");
        assert!((buckets[3].used_percent - 74.0).abs() < 0.01);
    }
}
