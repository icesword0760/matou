//! Zero-restart native CLI in-place model & reasoning-effort switching for
//! official subscriptions:
//! - Antigravity Google OAuth (`agy`): `/model <exact_slug>` + surgical restore
//!   of only the `"model"` key in `~/.gemini/antigravity-cli/settings.json`.
//! - Codex OpenAI Official (`codex`): `/model <slug> --reasoning=<effort>`
//!   (natively session-only; `~/.codex/config.toml` is never modified).
//!
//! Safety invariants:
//! - Security red line: official subscriptions NEVER route through any local proxy.
//! - Strict empty-prompt guard: inspect the live terminal `Screen` BEFORE writing a
//!   single byte. If user draft text or a modal/overlay is present, write ZERO bytes
//!   and return a clear error so drafts are never lost or submitted to the model.
//! - Two-phase PTY write: write the command text first, verify it echoed cleanly in
//!   the prompt box and let CLI autocomplete settle (~160ms), then send a single `\r`.
//! - `AgySettingsGuard` serializes concurrent official Antigravity switches on the
//!   same `settings.json` path and restores `"model"` both on completion and in `Drop`.

use super::*;
use crate::{
    antigravity_catalog, antigravity_launch,
    host::agent_switch::{
        official_agy::{self, CatalogLookup},
        official_codex,
    },
};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

const DRAFT_ERROR: &str = "检测到输入框中有未发送草稿，请先清空或复制后再切换模型";
const MODAL_ERROR: &str = "终端正处于弹窗或非空闲状态，请先关闭弹窗或回到主输入框后再切换";
const PROMPT_ERROR: &str = "未识别到空闲输入框，未执行切换；请回到终端输入框后再试";
const BUSY_SETTINGS_ERROR: &str = "另一张 Antigravity 卡片正在切换官方模型，请稍候重试";

const INSPECT_TIMEOUT: Duration = Duration::from_millis(600);
const ECHO_SETTLE: Duration = Duration::from_millis(160);
const ECHO_POST_SETTLE: Duration = Duration::from_millis(80);
const ECHO_TIMEOUT: Duration = Duration::from_millis(1500);
const CONFIRM_TIMEOUT: Duration = Duration::from_millis(3800);
const POLL_INTERVAL: Duration = Duration::from_millis(20);

fn locked_settings_paths() -> &'static Mutex<HashSet<PathBuf>> {
    static LOCKED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    LOCKED.get_or_init(|| Mutex::new(HashSet::new()))
}

fn next_tmp_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

/// Process-wide serialized snapshot & surgical restore guard for
/// `~/.gemini/antigravity-cli/settings.json`.
///
/// Only the top-level `"model"` key is restored so concurrent changes to other
/// keys (such as `trustedWorkspaces` or auth metadata) are preserved intact.
pub(super) struct AgySettingsGuard {
    path: PathBuf,
    had_file: bool,
    original_model: Option<Value>,
    valid_original_json: bool,
    restored: bool,
}

impl AgySettingsGuard {
    pub(super) fn acquire(path: PathBuf) -> Result<Self> {
        {
            let mut locked = locked_settings_paths()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            ensure!(locked.insert(path.clone()), "{BUSY_SETTINGS_ERROR}");
        }
        let result = (|| -> Result<Self> {
            if !path.exists() {
                return Ok(Self {
                    path: path.clone(),
                    had_file: false,
                    original_model: None,
                    valid_original_json: true,
                    restored: false,
                });
            }
            let raw = fs::read_to_string(&path)
                .with_context(|| format!("读取 {} 失败", path.display()))?;
            let (valid_original_json, original_model) =
                match serde_json::from_str::<Value>(&raw) {
                    Ok(Value::Object(map)) => (true, map.get("model").cloned()),
                    _ => (false, None),
                };
            Ok(Self {
                path: path.clone(),
                had_file: true,
                original_model,
                valid_original_json,
                restored: false,
            })
        })();
        if result.is_err() {
            locked_settings_paths()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&path);
        }
        result
    }

    pub(super) fn restore(&mut self) {
        if self.restored {
            return;
        }
        self.restored = true;
        let _ = self.restore_inner();
        locked_settings_paths()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.path);
    }

    fn restore_inner(&self) -> Result<()> {
        if !self.valid_original_json || !self.path.exists() {
            return Ok(());
        }
        let raw = fs::read_to_string(&self.path)?;
        let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(&raw) else {
            return Ok(());
        };
        if !self.had_file {
            map.remove("model");
            if map.is_empty() {
                let _ = fs::remove_file(&self.path);
                return Ok(());
            }
        } else {
            match &self.original_model {
                Some(val) => {
                    map.insert("model".into(), val.clone());
                }
                None => {
                    map.remove("model");
                }
            }
        }
        let serialized = format!("{}\n", serde_json::to_string_pretty(&Value::Object(map))?);
        let parent = self.path.parent().context("settings.json missing parent")?;
        let tmp = parent.join(format!(
            ".settings.json.matou-restore-{}-{}.tmp",
            std::process::id(),
            next_tmp_seq()
        ));
        fs::write(&tmp, serialized)?;
        if let Err(err) = fs::rename(&tmp, &self.path) {
            let _ = fs::remove_file(&tmp);
            return Err(err.into());
        }
        Ok(())
    }
}

impl Drop for AgySettingsGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Antigravity {
        settings_path: PathBuf,
        slug: String,
        display_name: String,
        window: u64,
        from_family: Option<(String, Option<String>)>,
        to_family: Option<(String, Option<String>)>,
    },
    Codex {
        slug: String,
        effort: Option<String>,
        window: u64,
        from_target: AgentTarget,
        from_effort: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PromptState {
    CleanEmpty,
    HasDraft,
    ModalOrBusy,
    Unrecognized,
}

enum Phase {
    InspectPrompt {
        started_at: Instant,
    },
    WaitingEcho {
        sent_at: Instant,
        echo_seen_at: Option<Instant>,
    },
    AwaitingConfirm {
        submitted_at: Instant,
    },
    Done {
        confirmed_window: Option<u64>,
    },
    Failed {
        reason: Option<&'static str>,
        error: String,
    },
}

pub(super) struct OfficialSwitcher {
    request_id: u64,
    run_id: String,
    binding: Option<ProviderBinding>,
    effort_only: bool,
    kind: Kind,
    command_text: String,
    phase: Phase,
    settings_guard: Option<AgySettingsGuard>,
    started_at: Instant,
    last_sequence: u64,
    last_poll: Instant,
    baseline_confirm_count: usize,
    baseline_last_confirm: Option<String>,
    baseline_agy_status_at: Option<Instant>,
    interrupted: bool,
}

fn write_pty(owner: &ShellOwner, id: &str, bytes: &[u8]) -> Result<()> {
    owner.send(
        id,
        WorkerCommand::Write {
            bytes: bytes.to_vec(),
            origin: InputOrigin::OfficialModelCommand,
            reply: mpsc::channel().0,
        },
    )
}

impl OfficialSwitcher {
    pub(super) fn run(&self) -> &str {
        &self.run_id
    }

    fn card_still_idle(&self, owner: &ShellOwner, id: &str) -> bool {
        owner.model_card_status(id).is_ok_and(|(run, status)| {
            run == self.run_id
                && (matches!(status.as_str(), "idle" | "error")
                    || (matches!(self.kind, Kind::Codex { .. })
                        && self.binding.is_none()
                        && status == "starting"))
        })
    }

    pub(super) fn interrupt(&mut self) {
        self.interrupted = true;
    }

    pub(super) fn needs_screen_poll(&mut self) -> bool {
        if matches!(self.phase, Phase::Done { .. } | Phase::Failed { .. }) {
            return false;
        }
        if self.last_poll.elapsed() >= POLL_INTERVAL {
            self.last_poll = Instant::now();
            return true;
        }
        false
    }

    /// Attempt to start an in-place Official Antigravity or Official Codex model switch.
    /// Returns `Ok(Some(switcher))` when the request is eligible for in-place switching,
    /// `Ok(None)` when it should fall through to the normal restart path, or `Err` on validation failure.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_start_model(
        owner: &mut ShellOwner,
        options: &LaunchOptions,
        menu: &Value,
        session_id: &str,
        request_id: u64,
        run_id: &str,
        binding_id: &str,
        revision: u64,
        target: &AgentTarget,
        sequence: u64,
    ) -> Result<Option<Self>> {
        let Some(agent) = menu["agent"].as_str() else {
            return Ok(None);
        };
        if !matches!(menu["workStatus"].as_str(), Some("idle" | "error"))
            || !menu["reason"].is_null()
        {
            return Ok(None);
        }
        let is_official_agy = agent == "antigravity"
            && menu["current"]["source"] == antigravity_launch::OAUTH
            && target.source == antigravity_launch::OAUTH;
        let is_official_codex = agent == "codex"
            && menu["officialCodex"] == true
            && target.source == crate::codex_launch::NATIVE;
        if !is_official_agy && !is_official_codex {
            return Ok(None);
        }
        let row_in_place = menu["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|g| g["source"] == target.source && g["providerId"] == target.provider_id)
            .and_then(|g| g["models"].as_array())
            .and_then(|rows| rows.iter().find(|m| m["id"] == target.model))
            .is_some_and(|m| m["officialInPlace"] == true && m["fits"] == true);
        if !row_in_place {
            return Ok(None);
        }
        ensure!(
            menu["runId"] == run_id
                && menu["bindingId"] == binding_id
                && menu["revision"] == revision
                && owner.official_tui_ready(session_id, run_id),
            "会话或模型状态已变化，请重新选择"
        );
        let current: AgentTarget =
            serde_json::from_value(menu["current"].clone()).context("Missing current model")?;
        ensure!(current != *target, "已是当前模型");

        if is_official_agy {
            Self::start_official_agy(
                owner,
                options,
                session_id,
                request_id,
                run_id,
                binding_id,
                &menu,
                &current,
                &target.model,
                false,
                sequence,
            )
            .map(Some)
        } else {
            Self::start_official_codex(
                owner,
                options,
                session_id,
                request_id,
                run_id,
                binding_id,
                &menu,
                &current,
                &target.model,
                None,
                false,
                sequence,
            )
            .map(Some)
        }
    }

    /// Attempt to start an in-place Official Antigravity or Official Codex effort switch
    /// on the currently active model.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_start_effort(
        owner: &mut ShellOwner,
        options: &LaunchOptions,
        menu: &Value,
        session_id: &str,
        request_id: u64,
        run_id: &str,
        binding_id: &str,
        revision: u64,
        target: &AgentTarget,
        level: Option<&str>,
        sequence: u64,
    ) -> Result<Option<Self>> {
        let Some(agent) = menu["agent"].as_str() else {
            return Ok(None);
        };
        if !matches!(menu["workStatus"].as_str(), Some("idle" | "error"))
            || !menu["reason"].is_null()
            || menu["hotEffort"] != true
        {
            return Ok(None);
        }
        let is_official_agy = agent == "antigravity"
            && target.source == antigravity_launch::OAUTH
            && menu["officialEffortOnly"] == true;
        let is_official_codex = agent == "codex"
            && menu["officialCodex"] == true
            && target.source == crate::codex_launch::NATIVE;
        if !is_official_agy && !is_official_codex {
            return Ok(None);
        }
        let level_str = level.context("官方订阅需要明确的推理强度档位")?;
        ensure!(
            menu["runId"] == run_id
                && menu["bindingId"] == binding_id
                && menu["revision"] == revision
                && menu["current"] == json!(target)
                && menu["currentEffort"] != json!(level_str)
                && owner.official_tui_ready(session_id, run_id)
                && menu["effortOptions"]
                    .as_array()
                    .is_some_and(|items| items.contains(&json!(level_str))),
            "会话或可用档位已变化，请重新选择"
        );
        if is_official_agy {
            let next_slug = menu["officialEffortTargets"][level_str]
                .as_str()
                .context("该模型不支持所选推理强度")?;
            Self::start_official_agy(
                owner,
                options,
                session_id,
                request_id,
                run_id,
                binding_id,
                &menu,
                target,
                next_slug,
                true,
                sequence,
            )
            .map(Some)
        } else {
            Self::start_official_codex(
                owner,
                options,
                session_id,
                request_id,
                run_id,
                binding_id,
                &menu,
                target,
                &target.model,
                Some(level_str.to_owned()),
                true,
                sequence,
            )
            .map(Some)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn start_official_agy(
        owner: &mut ShellOwner,
        options: &LaunchOptions,
        session_id: &str,
        request_id: u64,
        run_id: &str,
        binding_id: &str,
        menu: &Value,
        current: &AgentTarget,
        target_slug: &str,
        effort_only: bool,
        sequence: u64,
    ) -> Result<Self> {
        let session = owner.session(session_id)?.context("Missing card")?;
        let is_fresh = menu["freshCard"] == true;
        let binding = if is_fresh {
            ensure!(
                owner.antigravity_binding(session_id)?.is_none(),
                "会话已开始对话，请重新选择"
            );
            None
        } else {
            let b = owner
                .antigravity_binding(session_id)?
                .context("Missing Antigravity binding")?;
            ensure!(b.id == binding_id, "会话已变化，请重新选择");
            Some(b)
        };
        let plan = official_agy::status_plan(owner, options, Path::new(&session.cwd))
            .context("Google OAuth 身份未确认")?;
        let owner_digest = owner.agy_oauth_identity(session_id);
        let known_digest = owner_digest.as_deref().or_else(|| {
            binding
                .as_ref()
                .and_then(|b| b.metadata["agentOAuthIdentity"].as_str())
        });
        let digest = official_agy::lookup_oauth_identity(
            &plan,
            &options.shell_home,
            &options.data_root,
            known_digest,
        )
        .context("Google OAuth 身份未确认")?;
        let catalog = match official_agy::lookup_or_refresh_catalog(
            &plan,
            &options.shell_home,
            &options.data_root,
            &digest,
        ) {
            CatalogLookup::Ready(cat) => cat,
            _ => bail!("官方模型列表尚未就绪，请稍候重试"),
        };
        let target_entry = catalog
            .find(target_slug)
            .context("目标官方模型不可用")?;
        let used = menu["used"].as_u64().unwrap_or(0);
        ensure!(used < target_entry.context_window, "目标模型上下文窗口不足");

        let from_family = catalog
            .find(&current.model)
            .map(|e| (e.family_id.clone(), e.effort.clone()));
        let to_family = Some((target_entry.family_id.clone(), target_entry.effort.clone()));

        let settings_path = antigravity_catalog::catalog_root(
            &options.shell_home,
            &owner.launch_environment(),
        )
        .join("settings.json");

        let now = Instant::now();
        let baseline_agy_status_at = owner
            .agy_observed_official_status(session_id, run_id)
            .map(|(_, _, at)| at);
        let command_text = format!("/model {}", target_entry.slug);
        Ok(Self {
            request_id,
            run_id: run_id.to_owned(),
            binding,
            effort_only,
            kind: Kind::Antigravity {
                settings_path,
                slug: target_entry.slug.clone(),
                display_name: target_entry.display_name.clone(),
                window: target_entry.context_window,
                from_family,
                to_family,
            },
            command_text,
            phase: Phase::InspectPrompt { started_at: now },
            settings_guard: None,
            started_at: now,
            last_sequence: sequence,
            last_poll: now.checked_sub(POLL_INTERVAL).unwrap_or(now),
            baseline_confirm_count: 0,
            baseline_last_confirm: None,
            baseline_agy_status_at,
            interrupted: false,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn start_official_codex(
        owner: &mut ShellOwner,
        options: &LaunchOptions,
        session_id: &str,
        request_id: u64,
        run_id: &str,
        binding_id: &str,
        menu: &Value,
        current: &AgentTarget,
        target_slug: &str,
        explicit_effort: Option<String>,
        effort_only: bool,
        sequence: u64,
    ) -> Result<Self> {
        let is_fresh = menu["freshCard"] == true;
        let binding = if is_fresh {
            ensure!(
                owner.codex_binding(session_id)?.is_none(),
                "会话已开始对话，请重新选择"
            );
            None
        } else {
            let b = owner
                .codex_binding(session_id)?
                .context("Missing Codex binding")?;
            ensure!(b.id == binding_id, "会话已变化，请重新选择");
            Some(b)
        };
        let catalog = official_codex::load_catalog(&owner.launch_environment(), &options.shell_home)
            .context("未找到 Codex 官方模型目录")?;
        let entry = catalog
            .find(target_slug)
            .context("目标官方 Codex 模型不可用")?;
        let window = catalog.effective_window(entry);
        let used = menu["used"].as_u64().unwrap_or(0);
        ensure!(used < window, "目标模型上下文窗口不足");

        let next_effort = if let Some(level) = explicit_effort {
            ensure!(
                entry.supported_efforts.iter().any(|v| v == &level),
                "当前模型不支持该推理强度"
            );
            Some(level)
        } else {
            let target = official_codex::official_target(&entry.slug);
            let remembered = owner
                .card_effort(session_id, "codex", &target)?
                .flatten()
                .filter(|v| entry.supported_efforts.iter().any(|s| s == v));
            remembered.or_else(|| catalog.default_effort_for(entry))
        };

        let command_text = match &next_effort {
            Some(level) => format!("/model {} --reasoning={level}", entry.slug),
            None => format!("/model {}", entry.slug),
        };
        let now = Instant::now();
        Ok(Self {
            request_id,
            run_id: run_id.to_owned(),
            binding,
            effort_only,
            kind: Kind::Codex {
                slug: entry.slug.clone(),
                effort: next_effort,
                window,
                from_target: current.clone(),
                from_effort: menu["currentEffort"].as_str().map(str::to_owned),
            },
            command_text,
            phase: Phase::InspectPrompt { started_at: now },
            settings_guard: None,
            started_at: now,
            last_sequence: sequence,
            last_poll: now.checked_sub(POLL_INTERVAL).unwrap_or(now),
            baseline_confirm_count: 0,
            baseline_last_confirm: None,
            baseline_agy_status_at: None,
            interrupted: false,
        })
    }

    pub(super) fn frame(
        &mut self,
        owner: &ShellOwner,
        id: &str,
        screen: &Screen,
        sequence: u64,
    ) {
        if screen.cols == 0 || matches!(self.phase, Phase::Done { .. } | Phase::Failed { .. }) {
            return;
        }
        if self.interrupted {
            self.phase = Phase::Failed {
                reason: None,
                error: "切换已取消".into(),
            };
            return;
        }
        if !owner.official_tui_ready(id, &self.run_id) || !self.card_still_idle(owner, id) {
            self.phase = Phase::Failed {
                reason: None,
                error: "会话状态已变化，请重新选择".into(),
            };
            return;
        }
        self.last_sequence = self.last_sequence.max(sequence);
        let rows = screen_rows(screen);

        match &mut self.phase {
            Phase::InspectPrompt { started_at } => {
                let state = match &self.kind {
                    Kind::Antigravity { .. } => agy_prompt_state(&rows),
                    Kind::Codex { .. } => codex_prompt_state(&rows),
                };
                match state {
                    PromptState::CleanEmpty => {
                        self.baseline_confirm_count = self.count_confirmations(&rows);
                        self.baseline_last_confirm = self.last_confirmation_above_prompt(&rows);
                        if let Kind::Antigravity { settings_path, .. } = &self.kind {
                            match AgySettingsGuard::acquire(settings_path.clone()) {
                                Ok(guard) => self.settings_guard = Some(guard),
                                Err(err) => {
                                    self.phase = Phase::Failed {
                                        reason: None,
                                        error: err.to_string(),
                                    };
                                    return;
                                }
                            }
                        }
                        if let Err(err) = write_pty(owner, id, self.command_text.as_bytes()) {
                            self.phase = Phase::Failed {
                                reason: None,
                                error: format!("写入终端失败：{err}"),
                            };
                            return;
                        }
                        self.phase = Phase::WaitingEcho {
                            sent_at: Instant::now(),
                            echo_seen_at: None,
                        };
                    }
                    PromptState::HasDraft => {
                        self.phase = Phase::Failed {
                            reason: Some("official-draft-present"),
                            error: DRAFT_ERROR.into(),
                        };
                    }
                    PromptState::ModalOrBusy => {
                        self.phase = Phase::Failed {
                            reason: Some("official-modal-open"),
                            error: MODAL_ERROR.into(),
                        };
                    }
                    PromptState::Unrecognized => {
                        if started_at.elapsed() >= INSPECT_TIMEOUT {
                            self.phase = Phase::Failed {
                                reason: Some("official-modal-open"),
                                error: PROMPT_ERROR.into(),
                            };
                        }
                    }
                }
            }
            Phase::WaitingEcho {
                sent_at,
                echo_seen_at,
            } => {
                if echo_seen_at.is_none() {
                    let echoed = match &self.kind {
                        Kind::Antigravity { .. } => agy_command_echoed(&rows, &self.command_text),
                        Kind::Codex { .. } => codex_command_echoed(&rows, &self.command_text),
                    };
                    if echoed {
                        *echo_seen_at = Some(Instant::now());
                    }
                }
                if let Some(seen_at) = *echo_seen_at
                    && sent_at.elapsed() >= ECHO_SETTLE
                    && seen_at.elapsed() >= ECHO_POST_SETTLE
                {
                    if let Err(err) = write_pty(owner, id, b"\r") {
                        self.phase = Phase::Failed {
                            reason: None,
                            error: format!("提交切换命令失败：{err}"),
                        };
                        return;
                    }
                    self.phase = Phase::AwaitingConfirm {
                        submitted_at: Instant::now(),
                    };
                }
            }
            Phase::AwaitingConfirm { .. } => {
                if let Some(err) = self.detect_cli_error(&rows) {
                    self.phase = Phase::Failed {
                        reason: None,
                        error: err,
                    };
                    return;
                }
                let prompt_clean = match &self.kind {
                    Kind::Antigravity { .. } => agy_prompt_state(&rows) == PromptState::CleanEmpty,
                    Kind::Codex { .. } => codex_prompt_state(&rows) == PromptState::CleanEmpty,
                };
                if !prompt_clean {
                    return;
                }
                if let Some(win) = self.check_confirmed(owner, id, &rows) {
                    self.phase = Phase::Done {
                        confirmed_window: win,
                    };
                }
            }
            Phase::Done { .. } | Phase::Failed { .. } => {}
        }
    }

    pub(super) fn tick(&mut self, owner: &ShellOwner, id: &str) {
        if matches!(self.phase, Phase::Done { .. } | Phase::Failed { .. }) {
            return;
        }
        if self.interrupted {
            self.phase = Phase::Failed {
                reason: None,
                error: "切换已取消".into(),
            };
            return;
        }
        if !owner.official_tui_ready(id, &self.run_id) || !self.card_still_idle(owner, id) {
            self.phase = Phase::Failed {
                reason: None,
                error: "会话状态已变化，请重新选择".into(),
            };
            return;
        }
        match self.phase {
            Phase::InspectPrompt { started_at } => {
                if started_at.elapsed() >= INSPECT_TIMEOUT {
                    self.phase = Phase::Failed {
                        reason: Some("official-modal-open"),
                        error: PROMPT_ERROR.into(),
                    };
                }
            }
            Phase::WaitingEcho {
                sent_at,
                echo_seen_at,
            } => {
                if let Some(seen_at) = echo_seen_at
                    && sent_at.elapsed() >= ECHO_SETTLE
                    && seen_at.elapsed() >= ECHO_POST_SETTLE
                {
                    if let Err(err) = write_pty(owner, id, b"\r") {
                        self.phase = Phase::Failed {
                            reason: None,
                            error: format!("提交切换命令失败：{err}"),
                        };
                    } else {
                        self.phase = Phase::AwaitingConfirm {
                            submitted_at: Instant::now(),
                        };
                    }
                } else if sent_at.elapsed() >= ECHO_TIMEOUT {
                    self.phase = Phase::Failed {
                        reason: None,
                        error: "等待终端回显超时，未提交命令".into(),
                    };
                }
            }
            Phase::AwaitingConfirm { submitted_at } => {
                if submitted_at.elapsed() >= CONFIRM_TIMEOUT {
                    self.phase = Phase::Failed {
                        reason: None,
                        error: "CLI 未在超时内确认切换结果，请检查终端状态".into(),
                    };
                }
            }
            Phase::Done { .. } | Phase::Failed { .. } => {}
        }
    }

    pub(super) fn is_finished(&self) -> bool {
        matches!(self.phase, Phase::Done { .. } | Phase::Failed { .. })
    }

    /// Commit confirmed state to `ShellOwner` + SQLite, restore `settings.json`,
    /// and build the `agentModelResults` payload.
    pub(super) fn finish(mut self, owner: &mut ShellOwner, id: &str) -> (bool, Value) {
        let confirmed_window = match &self.phase {
            Phase::Done { confirmed_window } => Some(*confirmed_window),
            Phase::Failed { reason, error } => {
                if let Some(guard) = self.settings_guard.as_mut() {
                    guard.restore();
                }
                return (
                    false,
                    json!({
                        "requestId": self.request_id,
                        "sessionId": id,
                        "state": "blocked",
                        "reason": reason,
                        "error": error,
                    }),
                );
            }
            _ => None,
        };
        let Some(confirmed_window) = confirmed_window else {
            if let Some(guard) = self.settings_guard.as_mut() {
                guard.restore();
            }
            return (
                false,
                json!({
                    "requestId": self.request_id,
                    "sessionId": id,
                    "state": "blocked",
                    "error": "切换未完成",
                }),
            );
        };

        if let Some(guard) = self.settings_guard.as_mut() {
            guard.restore();
        }

        let commit_res = match &self.kind {
            Kind::Antigravity {
                slug,
                display_name,
                window,
                from_family,
                to_family,
                ..
            } => {
                if let Some((fam, Some(lvl))) = from_family {
                    let key = AgentTarget {
                        source: antigravity_launch::OAUTH.into(),
                        provider_id: String::new(),
                        model: fam.clone(),
                    };
                    let _ = owner.remember_effort(id, "antigravity", &key, Some(lvl));
                }
                if let Some((fam, Some(lvl))) = to_family {
                    let key = AgentTarget {
                        source: antigravity_launch::OAUTH.into(),
                        provider_id: String::new(),
                        model: fam.clone(),
                    };
                    let _ = owner.remember_effort(id, "antigravity", &key, Some(lvl));
                }
                let effective_window = confirmed_window.filter(|w| *w > 0).unwrap_or(*window);
                owner.apply_official_agy_in_place(
                    id,
                    &self.run_id,
                    self.binding.as_ref(),
                    slug,
                    display_name,
                    effective_window,
                )
            }
            Kind::Codex {
                slug,
                effort,
                window,
                from_target,
                from_effort,
            } => {
                if !self.effort_only {
                    let _ = owner.remember_effort(id, "codex", from_target, from_effort.as_deref());
                }
                let target = official_codex::official_target(slug);
                if let Some(lvl) = effort.as_deref() {
                    let _ = owner.remember_effort(id, "codex", &target, Some(lvl));
                }
                owner.apply_official_codex_in_place(
                    id,
                    &self.run_id,
                    self.binding.as_ref(),
                    slug,
                    effort.clone(),
                    *window,
                )
            }
        };

        match commit_res {
            Ok(()) => (
                true,
                json!({
                    "requestId": self.request_id,
                    "sessionId": id,
                    "state": if self.effort_only { "effort-set" } else { "model-set" },
                }),
            ),
            Err(err) => (
                false,
                json!({
                    "requestId": self.request_id,
                    "sessionId": id,
                    "state": "blocked",
                    "error": err.to_string(),
                }),
            ),
        }
    }

    fn count_confirmations(&self, rows: &[String]) -> usize {
        match &self.kind {
            Kind::Antigravity {
                slug, display_name, ..
            } => count_agy_confirmations(rows, display_name, slug),
            Kind::Codex { slug, effort, .. } => {
                count_codex_confirmations(rows, slug, effort.as_deref())
            }
        }
    }

    fn last_confirmation_above_prompt(&self, rows: &[String]) -> Option<String> {
        match &self.kind {
            Kind::Antigravity { .. } => last_agy_confirmation(rows),
            Kind::Codex { .. } => last_codex_confirmation(rows),
        }
    }

    fn check_confirmed(
        &self,
        owner: &ShellOwner,
        id: &str,
        rows: &[String],
    ) -> Option<Option<u64>> {
        match &self.kind {
            Kind::Antigravity {
                slug, display_name, ..
            } => {
                // Path 1: live `agy` statusline hook reported the target official model after start.
                if let Some((reported, win, observed_at)) =
                    owner.agy_observed_official_status(id, &self.run_id)
                {
                    let fresh = observed_at > self.started_at
                        && self
                            .baseline_agy_status_at
                            .is_none_or(|prev| observed_at > prev);
                    let matched = reported == *slug || reported == *display_name;
                    if fresh && matched {
                        return Some(Some(win));
                    }
                }
                // Path 2: terminal printed `Model set to <display_name>` / `Model already set to ...`
                let count = count_agy_confirmations(rows, display_name, slug);
                let last = last_agy_confirmation(rows);
                let last_matches = last
                    .as_deref()
                    .is_some_and(|line| agy_confirm_line_matches(line, display_name, slug));
                if count > self.baseline_confirm_count
                    || (last_matches && last != self.baseline_last_confirm)
                {
                    let live_win = owner
                        .agy_observed_official_status(id, &self.run_id)
                        .filter(|(reported, _, _)| reported == slug || reported == display_name)
                        .map(|(_, w, _)| w);
                    return Some(live_win);
                }
                None
            }
            Kind::Codex { slug, effort, .. } => {
                let count = count_codex_confirmations(rows, slug, effort.as_deref());
                let last = last_codex_confirmation(rows);
                let last_matches = last
                    .as_deref()
                    .is_some_and(|line| codex_confirm_line_matches(line, slug, effort.as_deref()));
                if count > self.baseline_confirm_count
                    || (last_matches && last != self.baseline_last_confirm)
                {
                    return Some(None);
                }
                None
            }
        }
    }

    fn detect_cli_error(&self, rows: &[String]) -> Option<String> {
        let tail = rows
            .iter()
            .rev()
            .take(12)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" ");
        let lower = tail.to_ascii_lowercase();
        match &self.kind {
            Kind::Antigravity { .. } => {
                if lower.contains("generating...") || lower.contains("thinking...") {
                    return Some("检测到 Antigravity 进入生成状态，已中止本次切换".into());
                }
                if lower.contains("unknown model")
                    || lower.contains("model not found")
                    || lower.contains("failed to set model")
                    || lower.contains("not available")
                {
                    return Some("Antigravity 拒绝了目标模型，未完成切换".into());
                }
            }
            Kind::Codex { .. } => {
                if lower.contains("unknown model")
                    || lower.contains("unsupported reasoning")
                    || lower.contains("invalid reasoning")
                    || lower.contains("failed to change model")
                {
                    return Some("Codex 拒绝了目标模型或推理强度，未完成切换".into());
                }
            }
        }
        None
    }
}

fn screen_rows(screen: &Screen) -> Vec<String> {
    let mut rows: Vec<String> = screen
        .cells
        .chunks(screen.cols)
        .map(|cells| {
            cells
                .iter()
                .map(|c| c.text.as_str())
                .collect::<String>()
                .trim()
                .to_owned()
        })
        .collect();
    while rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    rows
}

fn is_border_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.len() >= 12 && trimmed.chars().all(|c| matches!(c, '─' | '━' | '═' | '-'))
}

fn agy_box_bounds(rows: &[String]) -> Option<(usize, usize)> {
    let borders: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter_map(|(i, line)| is_border_line(line).then_some(i))
        .collect();
    // Scan from the bottom up for the lowest border pair enclosing a `>` / `❯` prompt line,
    // so autocomplete popups or footers with borders below the prompt cannot confuse detection.
    for pair in borders.windows(2).rev() {
        let (top, bottom) = (pair[0], pair[1]);
        if bottom > top + 1
            && bottom - top <= 12
            && rows[top + 1..bottom]
                .iter()
                .any(|line| line.starts_with('>') || line.starts_with('❯'))
        {
            return Some((top, bottom));
        }
    }
    None
}

fn agy_placeholder_text(rest: &str) -> bool {
    let trimmed = rest.trim();
    trimmed.is_empty()
        || trimmed.starts_with("Auto mode:")
        || trimmed.starts_with("Plan mode:")
        || trimmed.starts_with("Accept edits")
        || trimmed.starts_with("Type @ to mention")
        || trimmed.starts_with("Type your message")
        || trimmed.starts_with("Ask anything")
}

fn agy_has_modal_or_busy(rows: &[String], bottom: usize) -> bool {
    let below = &rows[bottom + 1..];
    for line in below {
        let lower = line.to_ascii_lowercase();
        if lower.contains("switch model")
            || lower.contains("keyboard shortcuts")
            || lower.contains("esc to cancel")
            || lower.contains("↑/↓")
            || lower.contains("enter to select")
            || lower.contains("do you trust")
            || lower.contains("terms of service")
            || lower.contains("allow once")
            || lower.contains("allow for this session")
            || lower.contains("generating...")
            || lower.contains("thinking...")
        {
            return true;
        }
    }
    // Also check lines immediately above the prompt box for active generation spinners.
    let above_start = bottom.saturating_sub(6);
    for line in &rows[above_start..bottom] {
        let lower = line.to_ascii_lowercase();
        if lower.contains("generating...")
            || lower.contains("esc to cancel")
            || lower.contains("do you trust")
            || lower.contains("switch model")
        {
            return true;
        }
    }
    false
}

fn agy_prompt_state(rows: &[String]) -> PromptState {
    let Some((top, bottom)) = agy_box_bounds(rows) else {
        return PromptState::Unrecognized;
    };
    if agy_has_modal_or_busy(rows, bottom) {
        return PromptState::ModalOrBusy;
    }
    let inside: Vec<&str> = rows[top + 1..bottom]
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect();
    if inside.is_empty() {
        return PromptState::Unrecognized;
    }
    let Some(first) = inside.first() else {
        return PromptState::Unrecognized;
    };
    let Some(rest) = first
        .strip_prefix('>')
        .or_else(|| first.strip_prefix('❯'))
    else {
        return PromptState::Unrecognized;
    };
    if inside.len() > 1 {
        // Multi-line draft inside the prompt box, unless it's a wrapped placeholder.
        let joined = inside.join(" ");
        let joined_rest = joined
            .strip_prefix('>')
            .or_else(|| joined.strip_prefix('❯'))
            .unwrap_or("");
        return if agy_placeholder_text(joined_rest) {
            PromptState::CleanEmpty
        } else {
            PromptState::HasDraft
        };
    }
    if agy_placeholder_text(rest) {
        PromptState::CleanEmpty
    } else {
        PromptState::HasDraft
    }
}

fn agy_command_echoed(rows: &[String], command: &str) -> bool {
    let Some((top, bottom)) = agy_box_bounds(rows) else {
        return false;
    };
    let parts: Vec<&str> = rows[top + 1..bottom]
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return false;
    }
    let joined_spaced = parts.join(" ");
    let joined_compact = parts.concat();
    fn strip(s: &str) -> &str {
        s.strip_prefix('>')
            .or_else(|| s.strip_prefix('❯'))
            .map(str::trim)
            .unwrap_or("")
    }
    let norm_cmd = normalize_spaces(command);
    normalize_spaces(strip(&joined_spaced)) == norm_cmd
        || normalize_spaces(strip(&joined_compact)) == norm_cmd
}

fn codex_prompt_row(rows: &[String]) -> Option<usize> {
    let start = rows.len().saturating_sub(24);
    rows[start..]
        .iter()
        .rposition(|line| line.starts_with('›') || line.starts_with('»'))
        .map(|rel| start + rel)
}

fn codex_placeholder_text(rest: &str) -> bool {
    let trimmed = rest.trim();
    trimmed.is_empty() || trimmed.starts_with("Ask Codex")
}

fn codex_prompt_state(rows: &[String]) -> PromptState {
    let window_start = rows.len().saturating_sub(16);
    for line in &rows[window_start..] {
        let lower = line.to_ascii_lowercase();
        if lower.contains("select model")
            || lower.contains("select reasoning")
            || lower.contains("esc to cancel")
            || lower.contains("esc back")
            || lower.contains("enter select")
            || lower.contains("enter confirm")
            || lower.contains("enter to confirm")
            || lower.contains("trust this folder")
            || lower.contains("do you trust")
            || lower.contains("approve")
            || lower.contains("ctrl+c to interrupt")
        {
            return PromptState::ModalOrBusy;
        }
    }
    let Some(prompt_idx) = codex_prompt_row(rows) else {
        return PromptState::Unrecognized;
    };
    let below = &rows[prompt_idx + 1..];
    for line in below {
        let lower = line.to_ascii_lowercase();
        if lower.contains("tab to queue message") {
            return PromptState::HasDraft;
        }
    }
    let line = &rows[prompt_idx];
    let rest = line
        .strip_prefix('›')
        .or_else(|| line.strip_prefix('»'))
        .unwrap_or("");
    if !codex_placeholder_text(rest) {
        return PromptState::HasDraft;
    }
    PromptState::CleanEmpty
}

fn codex_command_echoed(rows: &[String], command: &str) -> bool {
    let Some(prompt_idx) = codex_prompt_row(rows) else {
        return false;
    };
    let norm_cmd = normalize_spaces(command);
    let mut parts = Vec::new();
    let first = rows[prompt_idx]
        .strip_prefix('›')
        .or_else(|| rows[prompt_idx].strip_prefix('»'))
        .unwrap_or("")
        .trim();
    if !first.is_empty() {
        parts.push(first);
    }
    // Support narrow terminals where `/model <slug> --reasoning=<level>` wraps across 2-3 lines.
    for next in rows[prompt_idx + 1..].iter().take(3) {
        let trimmed = next.trim();
        let lower = trimmed.to_ascii_lowercase();
        if trimmed.is_empty()
            || lower.contains("for shortcuts")
            || lower.contains("tab to queue")
            || lower.contains("enter/esc")
            || lower.contains("warnings")
            || trimmed.starts_with('/')
            || trimmed.starts_with("Standard")
            || trimmed.starts_with("←")
            || is_border_line(trimmed)
        {
            break;
        }
        parts.push(trimmed);
    }
    let joined_spaced = normalize_spaces(&parts.join(" "));
    let joined_compact = normalize_spaces(&parts.concat());
    joined_spaced == norm_cmd || joined_compact == norm_cmd
}

fn normalize_spaces(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn agy_confirm_line_matches(line: &str, display_name: &str, slug: &str) -> bool {
    let norm = normalize_spaces(line);
    let Some(after) = norm
        .split_once("Model set to ")
        .or_else(|| norm.split_once("Model already set to "))
        .map(|(_, rest)| rest.trim())
    else {
        return false;
    };
    after.starts_with(display_name) || after.starts_with(slug)
}

fn agy_confirmation_candidates(rows: &[String]) -> Vec<String> {
    let limit = agy_box_bounds(rows).map_or(rows.len(), |(top, _)| top);
    let mut out = Vec::new();
    for (idx, line) in rows[..limit].iter().enumerate() {
        if line.contains("Model set to ") || line.contains("Model already set to ") {
            let mut combined = line.clone();
            if let Some(next) = rows[..limit].get(idx + 1)
                && !next.is_empty()
                && !next.contains("Model ")
                && !is_border_line(next)
            {
                combined.push(' ');
                combined.push_str(next);
            }
            out.push(normalize_spaces(&combined));
        }
    }
    out
}

fn count_agy_confirmations(rows: &[String], display_name: &str, slug: &str) -> usize {
    agy_confirmation_candidates(rows)
        .into_iter()
        .filter(|line| agy_confirm_line_matches(line, display_name, slug))
        .count()
}

fn last_agy_confirmation(rows: &[String]) -> Option<String> {
    agy_confirmation_candidates(rows).into_iter().last()
}

fn codex_confirm_line_matches(line: &str, slug: &str, effort: Option<&str>) -> bool {
    let norm = normalize_spaces(line);
    let Some((_, rest)) = norm.split_once("Model changed to ") else {
        return false;
    };
    let rest = rest.trim();
    let Some(after_slug) = rest.strip_prefix(slug) else {
        return false;
    };
    if !after_slug.is_empty() && !after_slug.starts_with(' ') {
        return false;
    }
    match effort {
        Some(level) => after_slug
            .trim_start()
            .split_whitespace()
            .next()
            .is_some_and(|tok| tok.eq_ignore_ascii_case(level)),
        None => true,
    }
}

fn codex_confirmation_candidates(rows: &[String]) -> Vec<String> {
    let limit = codex_prompt_row(rows).unwrap_or(rows.len());
    let mut out = Vec::new();
    for (idx, line) in rows[..limit].iter().enumerate() {
        if line.contains("Model changed to ") {
            let mut combined = line.clone();
            if let Some(next) = rows[..limit].get(idx + 1)
                && !next.is_empty()
                && !next.contains("Model changed to ")
                && !next.starts_with('›')
                && !next.starts_with('»')
            {
                combined.push(' ');
                combined.push_str(next);
            }
            out.push(normalize_spaces(&combined));
        }
    }
    out
}

fn count_codex_confirmations(rows: &[String], slug: &str, effort: Option<&str>) -> usize {
    codex_confirmation_candidates(rows)
        .into_iter()
        .filter(|line| codex_confirm_line_matches(line, slug, effort))
        .count()
}

fn last_codex_confirmation(rows: &[String]) -> Option<String> {
    codex_confirmation_candidates(rows).into_iter().last()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(|l| l.trim().to_owned()).collect()
    }

    #[test]
    fn agy_prompt_guard_distinguishes_clean_draft_and_modal() {
        let clean = lines(
            "Antigravity CLI 1.6.1
────────────────────────────────────────
> Auto mode: edits & safe commands auto-approved.
────────────────────────────────────────",
        );
        assert_eq!(agy_prompt_state(&clean), PromptState::CleanEmpty);

        let clean_empty = lines(
            "────────────────────────────────────────
>
────────────────────────────────────────",
        );
        assert_eq!(agy_prompt_state(&clean_empty), PromptState::CleanEmpty);

        let draft = lines(
            "────────────────────────────────────────
> please refactor the auth middleware
────────────────────────────────────────",
        );
        assert_eq!(agy_prompt_state(&draft), PromptState::HasDraft);

        let multiline_draft = lines(
            "────────────────────────────────────────
> line one
line two
────────────────────────────────────────",
        );
        assert_eq!(agy_prompt_state(&multiline_draft), PromptState::HasDraft);

        let modal = lines(
            "────────────────────────────────────────
> Auto mode: edits & safe commands auto-approved.
────────────────────────────────────────
Switch Model  ↑/↓ Navigate · esc to cancel",
        );
        assert_eq!(agy_prompt_state(&modal), PromptState::ModalOrBusy);
    }

    #[test]
    fn codex_prompt_guard_distinguishes_clean_draft_and_modal() {
        let clean_fresh = lines(
            "OpenAI Codex (v0.169.1)
» Ask Codex to do anything
← for agents · ? for shortcuts",
        );
        assert_eq!(codex_prompt_state(&clean_fresh), PromptState::CleanEmpty);

        let clean_interrupted = lines(
            "■ Conversation interrupted - use /feedback if something
↓ Back to bottom · esc
› Ask Codex to do anything

Standard
enter/esc latest  △ 18 warnings · f2 to view",
        );
        assert_eq!(
            codex_prompt_state(&clean_interrupted),
            PromptState::CleanEmpty
        );

        let draft = lines(
            "» explain this bug in router.rs
tab to queue message",
        );
        assert_eq!(codex_prompt_state(&draft), PromptState::HasDraft);

        let draft_without_hint = lines(
            "› fix login",
        );
        assert_eq!(
            codex_prompt_state(&draft_without_hint),
            PromptState::HasDraft
        );

        let modal = lines(
            "Select Model
› 1. gpt-6.3-astra
esc to cancel",
        );
        assert_eq!(codex_prompt_state(&modal), PromptState::ModalOrBusy);
    }

    #[test]
    fn detects_exact_command_echo_including_wrapped_narrow_lines() {
        let agy_echo = lines(
            "────────────────────────────────────────
> /model gemini-4-carbon-high
────────────────────────────────────────",
        );
        assert!(agy_command_echoed(&agy_echo, "/model gemini-4-carbon-high"));
        assert!(!agy_command_echoed(&agy_echo, "/model gemini-4-carbon-low"));

        let codex_wrapped = lines(
            "» /model gpt-6.2-sol
--reasoning=medium
← for agents · ? for shortcuts",
        );
        assert!(codex_command_echoed(
            &codex_wrapped,
            "/model gpt-6.2-sol --reasoning=medium"
        ));
        assert!(!codex_command_echoed(
            &codex_wrapped,
            "/model gpt-6.2-sol --reasoning=high"
        ));
    }

    #[test]
    fn confirmation_matching_handles_wrapping_and_repeated_switches() {
        let agy_rows = lines(
            "⎿  Model set to Gemini Carbon (High)
⎿  Model set to Gemini Carbon (Low)
────────────────────────────────────────
> Auto mode: edits & safe commands auto-approved.
────────────────────────────────────────",
        );
        assert_eq!(
            count_agy_confirmations(&agy_rows, "Gemini Carbon (High)", "gemini-4-carbon-high"),
            1
        );
        assert_eq!(
            last_agy_confirmation(&agy_rows).as_deref(),
            Some("⎿ Model set to Gemini Carbon (Low)")
        );

        let codex_rows = lines(
            "• Model changed to gpt-6.2-sol
medium for this session only
› Ask Codex to do anything",
        );
        assert_eq!(
            count_codex_confirmations(&codex_rows, "gpt-6.2-sol", Some("medium")),
            1
        );
        assert_eq!(
            count_codex_confirmations(&codex_rows, "gpt-6.2-sol", Some("high")),
            0
        );
    }

    #[test]
    fn agy_settings_guard_surgically_restores_only_model_key_and_drops_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            r#"{"model": "Gemini Neon (High)", "selectedAuthType": "oauth"}"#,
        )
        .unwrap();

        {
            let mut guard = AgySettingsGuard::acquire(path.clone()).unwrap();
            // Concurrent acquisition on the same path must be rejected cleanly.
            assert!(AgySettingsGuard::acquire(path.clone()).is_err());

            // Simulate agy overwriting "model" AND adding "trustedWorkspaces".
            fs::write(
                &path,
                r#"{"model": "Gemini Carbon (Low)", "selectedAuthType": "oauth", "trustedWorkspaces": ["/tmp/demo"]}"#,
            )
            .unwrap();

            guard.restore();
        }

        let after: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(after["model"], "Gemini Neon (High)");
        assert_eq!(after["selectedAuthType"], "oauth");
        assert_eq!(after["trustedWorkspaces"], json!(["/tmp/demo"]));

        // Lock released after restore/drop; can acquire again.
        let path2 = dir.path().join("missing-settings.json");
        {
            let _guard = AgySettingsGuard::acquire(path2.clone()).unwrap();
            // Simulate agy creating settings.json with only "model".
            fs::write(&path2, r#"{"model": "Gemini Carbon (High)"}"#).unwrap();
            // Drop without explicit restore must still clean up!
        }
        assert!(!path2.exists());
    }
}
