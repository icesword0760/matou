use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU8, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::conversation::restore;
use crate::protocol::{RestoreReason, RestoreStatus};
mod restore_gate;
mod agent_view;
mod conversation_hud;
mod dsh_switch;
mod antigravity_switch;
use crate::conversation::antigravity::handoff as ag_handoff;
use antigravity_switch::AgTransfer;
use restore_gate::RestoreGate;
use anyhow::{Context, Result, ensure};
use matou_native_core::{
    backup::{BackupService, CLEAN_EXIT_BACKUP_TIMEOUT},
    dispatch_roles::{DispatchRolesStore, format_roles_markdown},
    fork_source::{self, ForkBinding},
    git_repo::{self, Head},
    hierarchy::{
        self, HierarchyIds, HierarchyResult, Scene, Session as StoredSession, Task, Workspace,
        canvas, cards, tabs, tasks, workspaces,
    },
    journal::checkpoint::CheckpointCandidate,
    ownership::DatabaseOwner,
    provider_launch::{
        ClaudeGatewayProjection, ClaudeGatewayRefresh, ClaudeModelSelection, EFFORTS,
        attach_claude_settings, is_claude_gateway_selector,
    },
    pty::{LaunchProfile, ShellLaunch, get_var, set_var},
    session_graph,
    sessions::{
        self, ClaudeBinding, ClaudeFork, ClaudeRestore, ProviderBinding, SessionRun, StartRunInput,
    },
    shell_history,
    storage::{CommandMetadata, DomainCommit},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    ScreenRecoveryOptions, SessionEvent, SessionOptions,
    agent_hud_projection::{
        AgentHudProjection, ConfigCounts, HudProvider, HudSnapshot, RunningTool, TaskStatus,
        ToolActivity, ToolStatus, project_teammates, timestamp_ms,
    },
    agent_hud_sources::{self, ExternalAgents},
    antigravity_catalog::Catalog as AntigravityCatalog,
    antigravity_events::{
        self, Outcome as AntigravityOutcome, RecoveryState as AntigravityRecovery,
    },
    antigravity_launch::{
        self, LaunchMode as AntigravityMode, PermissionMode as AntigravityPermission,
    },
    claude_request_gateway::{Gateway, ProxyEnvironment},
    codex_events::{self, title as codex_title},
    codex_fork::{
        CodexForkAuthority, CodexForkCandidate, CodexForkHook, CodexForkSettings, CodexForkSource,
        CodexForkTarget, CodexForks,
    },
    codex_launch::CodexLaunch,
    codex_resume::{self, Resume as CodexResume},
    handoff::{
        HandoffBrief, HandoffCapabilities, HandoffContentMode, HandoffOptions, SessionHandoffState,
        git_context as rescue,
    },
    derived::{CwdTracker, WorkStatusTracker, terminal_summary_lines, utf16_tail},
    dsh_catalog::{self, DshSessionCatalog},
    dsh_events::{DshEventOutcome, DshEvents, DshWorkStatus},
    dsh_launch::{self, DshLaunchInput, DshLaunchPlan},
    dsh_resume::{BeginOutcome, DshResume, ResumeFailure},
    egress_probe::{self, EgressMonitor, EgressSample, Family, RuleMode, SessionEffect},
    fork_worktree::{ForkIdentity, ForkLease, ForkStage, NewWorktree, WorktreeBinding},
    host_control::{RunControl, clear_control_environment},
    provider_catalog::{self, LiveTranscript, VerifiedClaudeContinuation},
    provider_hook::{
        HOOK_QUEUE_CAPACITY, HookMessage, HookSetup, IDENTITY_TIMEOUT, NotificationKind,
        Observation, ProviderHookServer, Registration, Scope,
    },
    provider_resume::{
        self, FORK_REBUILD_FAILED, IDENTITY_MISMATCH, ResumeMonitor, SESSION_NOT_FOUND,
    },
    session::InputOrigin,
    shell_input::ShellInput,
    subscription_service::{
        LaunchIssue, PreparedClaudeLaunch, SessionSubscriptions, SubscriptionService,
    },
    worker::{CurrentScreen, SessionWorker, WorkerCommand, WorkerEvent},
};

use crate::{
    conversation::{
        self, ControllerError, EngineState, ProviderId, SendDestination, SendInput, SendIntent,
        SendReceipt, StartSpec as ConversationStartSpec, Timeline,
        WorkerCommand as ConversationWorkerCommand, WorkerEvent as ConversationWorkerEvent,
        WorkerHandle as ConversationWorkerHandle,
        history::{
            ClaudeHistory, HistoryGapKind, HistoryOffset, HistoryPage, HistoryResult,
            ReplayBinding, ReplayReads, ReplayRequest, ReplayScope, ReplaySource,
        },
    },
    protocol::{ConversationAction, ConversationDraft, ConversationUpdate},
};

// Enter is not proof of a new turn (e.g. /model, /status, or a multiline paste).
// Keep only the switch guard closed while the local prompt hook is in flight.
const CLAUDE_SUBMISSION_GUARD: Duration = Duration::from_secs(1);
// Only repair a previously confirmed running turn after sustained idle evidence.
const PROVIDER_IDLE_RECOVERY: Duration = Duration::from_secs(15);
const DSH_EXIT_BEFORE_READY: &str = "DSH exited before confirming the restored session";

pub(crate) struct DshLaunch {
    pub bridges: crate::dsh_bridges::Bridges,
    pub search: Option<(
        matou_native_core::provider_config::AgentRoute,
        crate::agent_search::Router,
    )>,
    pub switch: bool,
    pub route: Option<matou_native_core::provider_config::AgentRoute>,
    pub plan: DshLaunchPlan,
    pub config_dump: String,
    pub catalog_root: Option<PathBuf>,
    pub environment_handoff: bool,
}

pub(crate) enum DshObservation {
    Fresh(DshEvents),
    Resume(DshResume, String),
}

impl DshObservation {
    fn observe<'a>(&mut self, run: &str, payload: &'a Value) -> DshEventOutcome<'a> {
        match self {
            Self::Fresh(events) => events.ingest(payload),
            Self::Resume(resume, _) => resume.observe(run, payload),
        }
    }
}

mod agy_auto;

struct AntigravityObservation {
    auto: agy_auto::Turn,
    verify_source: bool,
    live_route: Option<(String, String, u64)>,
    empty_route: Option<(String, String, u64)>,
    /// Always recorded when an untouched official card reports a valid native statusline,
    /// even if the cold-start OAuth login probe timed out. Promoted to `empty_route` as
    /// soon as OAuth identity is confirmed on demand.
    observed_native: Option<(String, String, u64)>,
    /// Most recent verified official Google OAuth statusline `(raw_model_id, window, received_at)`.
    last_official_status: Option<(String, u64, Instant)>,
    setup_output: Option<String>,
    setup_approval: Option<crate::provider_resume::AgySetupApproval>,
    initializing: bool,
    official_window: Option<u64>,
    oauth_candidate: Option<String>,
    run: antigravity_events::Run,
    binding: Option<String>,
    catalog_root: PathBuf,
    transcript: LiveTranscript,
    transcript_path: Option<PathBuf>,
    transcript_poll: Instant,
    title_check: Option<(Instant, Instant)>,
    fork_pending: bool,
    startup: Vec<(Scope, antigravity_events::Source, Value, Instant)>,
}

enum SpecialLaunch {
    Antigravity {
        verify_source: bool,
        official_window: Option<u64>,
        oauth_candidate: Option<String>,
        mode: AntigravityMode,
        permission: AntigravityPermission,
        binding: Option<String>,
    },
    Dsh {
        route_patch: Option<String>,
        switch: bool,
        config_dump: String,
        catalog_root: Option<PathBuf>,
        binding: Option<ProviderBinding>,
        environment_handoff: bool,
        guard: Option<Box<conversation::dsh::handoff::Guard>>,
    },
    CodexFork {
        key: String,
        authority: CodexForkAuthority,
    },
}

fn claude_status_version_supported(version: &str) -> bool {
    let mut parts = version.split('.').map(|part| {
        part.split(|c: char| !c.is_ascii_digit())
            .next()
            .and_then(|digits| (!digits.is_empty()).then(|| digits.parse::<u32>().ok()))
            .flatten()
    });
    let (Some(Some(major)), Some(Some(minor)), Some(Some(patch))) =
        (parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    (major, minor, patch) >= (2, 1, 337)
}

// Only this release family has a verified session-only picker contract.
// Same-line patches must still pass the live screen checks before selection.
fn claude_picker_candidate(version: &str) -> bool {
    version.strip_prefix("2.1.").is_some_and(|s|
        s.parse::<u32>().is_ok_and(|patch| patch >= 348 && patch.to_string() == s))
}

// A repeat selection (notably none -> the CLI's existing low) produces
// no effort change event. Only accept a fresh local CLI receipt from this
// card, never normal user text, an old transcript or an assistant reply.
fn claude_effort_receipt<'a>(
    row: &'a Value, submitted: Option<f64>, selector: &str, native: &'a str,
) -> Option<&'a str> {
    if row["type"] != "user" || row["rowSource"] != "local"
        || row["isSidechain"] == true || row["is_sidechain"] == true
        || timestamp_ms(&row["timestamp"])? < submitted?
    {
        return None;
    }
    let text = row["message"]["content"].as_str()?
        .strip_prefix("<local-command-stdout>")?.strip_suffix("</local-command-stdout>")?;
    let level = if let Some(rest) = text.strip_prefix("Set effort level to ") {
        rest.split_whitespace().next()?.trim_end_matches(':')
    } else {
        let rest = text.strip_prefix("Set model to `")?.strip_prefix(selector)?.strip_prefix("` ")?;
        match rest.rsplit_once(" with `") {
            Some((_, value)) => value.strip_suffix("` effort")?,
            None => native,
        }
    };
    (level == native && EFFORTS.contains(&level)).then_some(level)
}

// Some cancelled tool requests and failed API calls do not produce Stop.
// Only a terminal record produced by Claude itself can finish the last turn.
fn claude_turn_ended(row: &Value, submitted: Option<f64>, waiting: Option<f64>) -> bool {
    let Some(at) = timestamp_ms(&row["timestamp"]) else {
        return false;
    };
    if row["isSidechain"] == true || row["is_sidechain"] == true
        || submitted.is_some_and(|sent| at < sent)
        || waiting.is_some_and(|since| at < since)
    {
        return false;
    }
    match row["type"].as_str() {
        Some("user") => waiting.is_some()
            && row["rowSource"] == "harness"
            && row["message"]["content"][0]["text"] == "[Request interrupted by user for tool use]",
        Some("assistant") => submitted.is_some()
            && row["message"]["model"] == "<synthetic>"
            && row["isApiErrorMessage"] == true,
        _ => false,
    }
}

fn claude_empty_status(body: &Value) -> bool {
    let window = &body["context_window"];
    body["version"]
        .as_str()
        .is_some_and(claude_status_version_supported)
        && window["context_window_size"]
            .as_u64()
            .is_some_and(|n| n > 0)
        && window["current_usage"].is_null()
        && ["total_input_tokens", "total_output_tokens"]
            .iter()
            .all(|k| window[*k].is_null() || window[*k] == 0)
}

fn claude_status_usage(body: &Value) -> Option<u64> {
    if !body["version"]
        .as_str()
        .is_some_and(claude_status_version_supported)
    {
        return None;
    }
    let usage = &body["context_window"]["current_usage"];
    [
        "input_tokens",
        "output_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
    ]
    .into_iter()
    .try_fold(0u64, |sum, key| sum.checked_add(usage[key].as_u64()?))
    .filter(|n| *n > 0)
}

struct RunningShell {
    ag_guard: Option<ag_handoff::Guard>,
    // Only a native readback for this PTY run can populate these. Hook IDs,
    // launch flags and persisted bindings do not attest the current sandbox.
    handoff_settings: Option<restore::Baseline>,
    prepared_conversation: Option<restore::Baseline>,
    worker: SessionWorker,
    run_id: String,
    cwd: String,
    is_shell: bool,
    #[cfg(any(unix, windows))]
    alias_preheat: Option<ShellInput>,
    restore_history: bool,
    cwd_tracker: CwdTracker,
    work_tracker: WorkStatusTracker,
    emitted_output: bool,
    last_output: Option<Instant>,
    ended: bool,
    exit_error: Option<String>,
    retiring: bool,
    stop_completion: Option<mpsc::Sender<Result<()>>>,
    catalog_stop: bool,
    environment_stop: bool,
    provider_startup_pending: bool,
    promoted_permission: Option<&'static str>,
    terminal_edited: std::sync::atomic::AtomicBool,
    switch_submission_pending: std::sync::atomic::AtomicBool,
    promotion_process_check: Option<Arc<OnceLock<Result<()>>>>,
    cwd_capture: Option<(Instant, bool)>,
    hook: Option<RunHook>,
    gateway: Option<Gateway>,
    codex_router: Option<crate::codex_launch::compaction::Router>,
    search_router: Option<crate::agent_search::Router>,
    dsh_adapter: Option<crate::dsh_bridges::Bridges>,
}

impl RunningShell {
    fn promotion_process_result(&self) -> Option<&Result<()>> {
        self.promotion_process_check.as_ref()?.get()
    }

    fn promotion_verified(&self) -> bool {
        !self.retiring && self.promotion_process_result().is_some_and(Result::is_ok)
    }

    fn live_git_cwd(&self) -> Option<&Path> {
        let hook = self.hook.as_ref()?;
        hook.hud
            .cwd()
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .or_else(|| Some(Path::new(&self.cwd)).filter(|path| path.is_absolute()))
    }
}

pub(crate) mod codex_model;
pub(crate) mod native_selection;

#[derive(Clone, Debug)]
pub(crate) struct CodexNativeStatus {
    pub is_fresh: bool,
    pub emitted_output: bool,
    pub launch_metadata: Value,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub used: Option<u64>,
    pub permission_mode: Option<String>,
}

struct HotOverride {
    launch_model: String,
    model: String,
    window: u64,
}

struct OfficialCodexOverride {
    model: String,
    effort: Option<String>,
    window: u64,
}

struct RunHook {
    codex_model: Option<codex_model::Live>,
    hot_override: Option<HotOverride>,
    official_codex_override: Option<OfficialCodexOverride>,
    official_tui_ready: bool,
    official_tui_tail: String,
    model_root: PathBuf,
    _registration: Registration,
    profile: LaunchProfile,
    codex: Option<codex_events::Run>,
    codex_resume: Option<CodexResume>,
    launch_metadata: Value,
    claude_catalog_load: bool,
    secrets: Vec<String>,
    direct_footer_source: Option<crate::subscription_footer::Source>,
    default_claude_login: bool,
    deadline: Option<Instant>,
    last_observation: Option<Observation>,
    claude_continuation_sources: HashSet<String>,
    claude_model_statusline: Option<(String, ClaudeModelSelection)>,
    claude_has_model_switch_hook: bool,
    claude_native_effort: Option<String>,
    claude_initial_effort: Option<String>,
    claude_picker_ready: bool,
    claude_verified_start: Option<String>,
    claude_priced: Option<u64>,
    claude_switch: bool,
    claude_empty_switch: bool,
    claude_startup: bool,
    claude_empty_status: bool,
    claude_pending_start: Option<Observation>,
    claude_pending_status: Option<Observation>,
    claude_early_status: Option<(Scope, Observation, Instant)>,
    pending_claude_model: Option<ClaudeModelSelection>,
    idle_while_running_since: Option<Instant>,
    pending_claude_input: Option<Instant>,
    last_submission: Option<Instant>,
    claude_startup_processes: BTreeSet<u32>,
    resume: Option<ResumeMonitor>,
    claude_fork_rebuild: Option<ClaudeForkRebuild>,
    reported_missing: bool,
    pending_startup_observations: Vec<(Scope, Observation, Instant)>,
    hud: AgentHudProjection,
    context_guard: SessionHandoffState,
    rescue_ready: bool,
    context_session_ended: bool,
    dsh_compacted_percent: Option<f64>,
    codex_context_tools: Vec<RunningTool>,
    codex_context_last_tool: Option<ToolActivity>,
    codex_context_percent: Option<f64>,
    gateway_context: Option<Arc<Mutex<(Option<u64>, Option<u64>)>>>,
    external_agents: Option<(PathBuf, ExternalAgents)>,
    antigravity_config: Vec<PathBuf>,
    hud_config: Option<(PathBuf, Instant, Value)>,
    git_status: Option<(PathBuf, Instant, bool)>,
    dsh: Option<DshObservation>,
    antigravity: Option<AntigravityObservation>,
    dsh_pending: Vec<(Scope, Value)>,
    dsh_empty: Option<Instant>,
    dsh_switch: bool,
    dsh_standard: bool,
    standard_pending: Option<Instant>,
    dsh_usage: Option<(String, u64, Instant)>,
    fork: Option<(String, CodexForkAuthority)>,
    codex_handoff: Option<CodexHandoffStartup>,
    codex_fork_ready: bool,
    dsh_status: Option<DshWorkStatus>,
    claude_projects: Option<PathBuf>,
    claude_transcript: Option<PathBuf>,
    claude_live: LiveTranscript,
    claude_waiting_since_ms: Option<f64>,
    claude_transcript_activity_at_ms: Option<f64>,
    claude_transcript_poll: Option<Instant>,
    claude_observed_title: Option<String>,
    permission_identity_error: Option<String>,
}

#[derive(Default)]
struct CodexHandoffStartup {
    output_tail: String,
    waiting_for_trust: bool,
    rollout_hint: Option<(String, Instant)>,
    confirmed: bool,
}

impl CodexHandoffStartup {
    fn observe_output(&mut self, data: &str) -> bool {
        if self.confirmed {
            return false;
        }
        static TITLE_ID: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(
                r"\x1b\](?:0|2);([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{4,12})(?:\.\.\.|…)?(?:\x07|\x1b\\)",
            ).expect("Codex terminal title pattern")
        });
        static ANSI: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").expect("terminal CSI pattern")
        });
        let recent = &mut self.output_tail;
        recent.push_str(data);
        let keep = recent.ceil_char_boundary(recent.len().saturating_sub(8192));
        recent.drain(..keep);
        if let Some(capture) = TITLE_ID.captures(recent) {
            let prefix = &capture[1];
            if self.rollout_hint.as_ref().is_none_or(|(previous, _)| previous != prefix) {
                self.rollout_hint = Some((prefix.to_owned(), Instant::now()));
            }
            recent.clear();
            return std::mem::take(&mut self.waiting_for_trust);
        }
        if self.waiting_for_trust {
            return false;
        }
        let plain = ANSI.replace_all(recent, "");
        let compact = plain
            .split(|ch: char| ch.is_control() || ch.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        if compact.contains("trustthisfolder?")
            && compact.contains("trustandcontinue")
            && (compact.contains("openrestricted") || compact.contains("backtoagentcommandcenter"))
        {
            self.waiting_for_trust = true;
        }
        false
    }
}

impl RunHook {
    // Both footer projections must use the verified live model. The last
    // completed turn can still be from the previous process after a resume.
    fn codex_footer(&self) -> Option<Value> {
        let safe = |value: &str| safe_hook_text(value, &self.secrets).is_some();
        let mut hud = self.codex.as_ref()?.hud_projection(safe);
        if self.launch_metadata["agentCodexStable"] == true
            && let Some(live) = &self.codex_model
        {
            if let Some((model,level))=&live.outside {
                hud["model"]=json!(model);
                hud["effort"]=json!(level);
            } else if let Some(hot) = &self.hot_override {
                hud["model"] = json!(hot.model);
                hud["effort"] = self.launch_metadata["agentEffort"].clone();
            } else if let Some(model)=self.launch_metadata["model"].as_str().filter(|m|safe(m))
                && live.empty_model(model) {
                hud["model"]=json!(model);
                hud["effort"]=self.launch_metadata["agentEffort"].clone();
            }
        } else if let Some(ov) = &self.official_codex_override {
            if safe(&ov.model) {
                hud["model"] = json!(ov.model);
            }
            if let Some(level) = &ov.effort {
                hud["effort"] = json!(level);
            }
            if ov.window > 0 {
                hud["contextWindowSize"] = json!(ov.window);
            }
        } else if self.launch_metadata["providerSource"] == crate::codex_launch::NATIVE {
            if hud["model"].is_null()
                && let Some(model) = self.launch_metadata["model"]
                    .as_str()
                    .filter(|m| !m.is_empty() && safe(m))
            {
                hud["model"] = json!(model);
            }
            if hud["effort"].is_null() && self.launch_metadata["agentEffort"].is_string() {
                hud["effort"] = self.launch_metadata["agentEffort"].clone();
            }
        }
        if hud["model"].is_null()
            && let Some(model) = self
                .last_observation
                .as_ref()
                .and_then(|observation| observation.model.as_deref())
                .filter(|model| safe(model))
        {
            hud["model"] = json!(model);
        }
        Some(hud)
    }

    fn observe_official_tui(&mut self, data: &str) {
        if self.official_tui_ready {
            return;
        }
        static ANSI: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)")
                .expect("terminal escape pattern")
        });
        let plain = ANSI.replace_all(data, "");
        self.official_tui_tail.push_str(&plain);
        let cut = self
            .official_tui_tail
            .ceil_char_boundary(self.official_tui_tail.len().saturating_sub(2048));
        self.official_tui_tail.drain(..cut);
        let ready = match self.profile {
            LaunchProfile::Antigravity => self.official_tui_tail.contains("Antigravity CLI"),
            LaunchProfile::Codex => {
                self.official_tui_tail.contains("OpenAI Codex")
                    || self.official_tui_tail.contains("Ask Codex to do anything")
            }
            _ => false,
        };
        if ready {
            self.official_tui_ready = true;
            self.official_tui_tail.clear();
        }
    }


    fn sync_gateway_context(&self) {
        if let Some(context) = &self.gateway_context {
            *context.lock().unwrap() = self.hud.context_usage();
        }
    }

    fn observe_context_usage(
        &mut self,
        gateway: Option<&Gateway>,
    ) -> (Option<f64>, Option<u64>, Option<u64>) {
        let sample = gateway.and_then(Gateway::context_usage).filter(|sample| {
            sample
                .observed_at_ms
                .is_some_and(|at| self.hud.accepts_request_usage(at))
        });
        let (percent, used, window) = self.hud.context_metrics(sample);
        let mut percent = self.codex_context_percent.or(percent);
        if let Some(before) = self.dsh_compacted_percent {
            match percent {
                Some(current) if current == before => percent = None,
                Some(_) => self.dsh_compacted_percent = None,
                None => {}
            }
        }
        self.context_guard.set_used_tokens(used);
        if self.context_guard.context_percent() != percent {
            self.context_guard.on_context_percent(percent);
        }
        (percent, used, window)
    }

    fn context_tools<'a>(&'a self, snapshot: &'a HudSnapshot) -> &'a [RunningTool] {
        if self.codex_context_tools.is_empty() {
            snapshot.running_tools.as_deref().unwrap_or_default()
        } else {
            &self.codex_context_tools
        }
    }

    fn awaiting_user(tools: &[RunningTool]) -> bool {
        tools.iter().any(|tool| {
            matches!(
                tool.name.to_ascii_lowercase().as_str(),
                "askuserquestion" | "ask_user_question" | "request_user_input"
            )
        })
    }

    fn observe_context_and_tools(
        &mut self,
        gateway: Option<&Gateway>,
        cwd: &str,
        work_status: &str,
        snapshot: &HudSnapshot,
    ) {
        self.observe_context_usage(gateway);
        let tools = self.context_tools(snapshot);
        let status = if self.context_session_ended
            || matches!(work_status, "exited" | "interrupted" | "error")
        {
            TaskStatus::Idle
        } else if Self::awaiting_user(tools) || work_status == "needs-input" {
            TaskStatus::NeedsInput
        } else if snapshot.task_status == TaskStatus::Idle && work_status == "running" {
            TaskStatus::Running
        } else {
            snapshot.task_status
        };
        let active_tool = status == TaskStatus::Running && !tools.is_empty();
        self.context_guard.set_active_tool(active_tool);
        let last_tool = self
            .codex_context_last_tool
            .as_ref()
            .or(snapshot.last_tool.as_ref());
        self.context_guard.observe_last_tool(last_tool);
        if let Some(tool) = last_tool
            && tool.status == ToolStatus::Completed
            && let Some(target) = tool.tool.target.as_deref()
        {
            for target in rescue::write_targets(&tool.tool.name, &json!({"path": target})) {
                self.context_guard
                    .record_modified_file(&rescue::display_path(
                        Path::new(cwd),
                        Path::new(&target),
                    ));
            }
        }
    }

    fn observe_rescue_tool(&mut self, event: &str, payload: &Value, cwd: &str) {
        if !matches!(event, "PostToolUse" | "PostToolUseFailure") {
            return;
        }
        let input = payload
            .get("tool_input")
            .or_else(|| payload.get("toolInput"))
            .or_else(|| payload.get("input"))
            .unwrap_or(&Value::Null);
        let Some(name) = ["tool_name", "toolName"]
            .into_iter()
            .find_map(|key| payload[key].as_str())
        else {
            return;
        };
        let targets = rescue::write_targets(name, input);
        let command = input["command"]
            .as_str()
            .or_else(|| input["CommandLine"].as_str());
        let response = payload
            .get("tool_response")
            .or_else(|| payload.get("toolResponse"))
            .unwrap_or(&Value::Null);
        let exit_code = ["exitCode", "exit_code"]
            .into_iter()
            .find_map(|key| response[key].as_i64().or_else(|| payload[key].as_i64()));
        let failed = event == "PostToolUseFailure"
            || payload["success"] == false
            || response["success"] == false
            || response["is_error"] == true
            || response["isError"] == true
            || exit_code.is_some_and(|code| code != 0);
        let fallback = crate::agent_hud_projection::target_for_tool(name, input);
        let target = command
            .or_else(|| targets.first().map(String::as_str))
            .or(fallback.as_deref());
        self.context_guard
            .record_tool_result(name, target, !failed, exit_code);
        if !failed {
            for target in targets {
                self.context_guard
                    .record_modified_file(&rescue::display_path(
                        Path::new(cwd),
                        Path::new(&target),
                    ));
            }
        }
    }

    fn remember_claude_transcript(&mut self, payload: &Value) {
        let identity = self
            .last_observation
            .as_ref()
            .and_then(|last| last.identity.as_deref());
        let path = ["transcript_path", "transcriptPath"]
            .iter()
            .find_map(|key| payload[*key].as_str())
            .map(Path::new);
        if let Some((identity, path)) = identity.zip(path)
            && path.is_absolute()
            && !path
                .components()
                .any(|part| part.as_os_str() == "subagents")
            && path.file_name().is_some_and(|name| {
                name == std::ffi::OsStr::new(&format!("{}.jsonl", identity.trim()))
            })
            && self.claude_transcript.as_deref().is_none_or(|previous| {
                previous != path
                    && previous
                        .canonicalize()
                        .ok()
                        .zip(path.canonicalize().ok())
                        .is_none_or(|(previous, reported)| previous != reported)
            })
        {
            self.claude_transcript = Some(path.to_owned());
            self.claude_live = LiveTranscript::default();
            self.claude_transcript_activity_at_ms = None;
            self.hud.ingest_live_claude_history(None);
            self.hud.publish_transcript_context();
            self.claude_transcript_poll = Some(Instant::now());
        }
    }

    fn main_claude_model_payload(&self, identity: &str, payload: &Value) -> bool {
        if payload["isSidechain"] == true
            || payload["is_sidechain"] == true
            || payload["agent_id"].is_string()
            || payload["agent_transcript_path"].is_string()
            || self.context_session_ended
        {
            return false;
        }
        let Some(path) = payload["transcript_path"]
            .as_str()
            .or_else(|| payload["transcriptPath"].as_str())
        else {
            return false;
        };
        let path = Path::new(path);
        path.is_absolute()
            && path.file_stem().is_some_and(|stem| stem == identity)
            && path.extension().is_some_and(|ext| ext == "jsonl")
            && !path
                .components()
                .any(|part| part.as_os_str() == "subagents")
            && self.claude_transcript.as_deref().is_none_or(|main| {
                path == main
                    || path
                        .canonicalize()
                        .ok()
                        .zip(main.canonicalize().ok())
                        .is_some_and(|(path, main)| path == main)
            })
    }

    fn observe_claude_model(
        &mut self,
        observation: &Observation,
        payload: &Value,
        gateway: Option<&Gateway>,
    ) -> bool {
        if observation.statusline {
            self.claude_picker_ready = payload["version"].as_str().is_some_and(claude_picker_candidate);
        }
        let explicit = !observation.statusline;
        let requested = explicit
            .then(|| payload["requested_model"].as_str())
            .flatten();
        let accepted = !explicit
            || (matches!(payload["source"].as_str(), Some("picker" | "command"))
                && requested != Some("opusplan"));
        if explicit {
            self.claude_has_model_switch_hook = true;
        } else if self.launch_metadata["model"] == "opusplan" {
            return self.pending_claude_model.is_some();
        }

        let raw = observation
            .model
            .as_deref()
            .or_else(|| payload["model"]["modelId"].as_str())
            .and_then(|model| safe_hook_text(model, &self.secrets));
        let Some(raw) = raw else {
            return false;
        };
        let selector = if gateway.is_some() {
            raw.strip_suffix("[1m]")
                .or_else(|| raw.strip_suffix("[1M]"))
                .unwrap_or(raw)
        } else {
            raw
        };
        // A fresh CLI reports its default even when the provider is set to
        // follow or thinking is disabled. Only a later change is a user edit.
        if !explicit && self.claude_has_model_switch_hook
            && self.claude_model_statusline.as_ref().is_none_or(|(current, _)| current != selector)
        {
            return self.pending_claude_model.is_some();
        }
        let reported = payload["effort"]["level"].as_str().filter(|v| observation.statusline && EFFORTS.contains(v));
        if let Some(level) = reported {
            self.claude_initial_effort.get_or_insert_with(|| level.to_owned());
        }
        if let Some(level) = reported
            && self.claude_native_effort.replace(level.to_owned()).is_some_and(|old| old != level)
            && let Some(gateway) = gateway
            && gateway.switch_projection().is_some_and(|p| p.role_assignments().is_empty()
                && p.request_role(selector).is_none() && p.source.as_ref().is_some_and(|source| source.subscription.is_none() && source.official_oauth.is_none()))
        {
            gateway.set_direct_effort(selector, Some(level.to_owned()));
            if let Some((active, selected)) = &mut self.claude_model_statusline
                && active == selector
            {
                selected.set_direct_effort(level);
                self.pending_claude_model = Some(selected.clone());
            }
        }
        if !explicit
            && self
                .claude_model_statusline
                .as_ref()
                .is_some_and(|(previous, _)| previous == selector)
        {
            return self.pending_claude_model.is_some();
        }
        let selection = if let Some(gateway) = gateway {
            gateway.resolve_model_selection(raw, requested)
        } else {
            self.launch_metadata["providerConfigId"]
                .as_str()
                .and_then(|provider| ClaudeModelSelection::new(provider, raw, None, None))
        };
        let Some(selection) = selection else {
            return false;
        };
        // Track the live selector from both the status line and the explicit
        // switch event. Newer CLIs stop reporting model changes through the
        // status line once PostModelSwitch is installed, so leaving this to
        // the status-line fallback alone would keep the previous tier forever.
        let previous = self
            .claude_model_statusline
            .replace((selector.into(), selection.clone()));
        if !explicit && previous.is_none_or(|(_, previous)| previous == selection) {
            return self.pending_claude_model.is_some();
        }
        if !accepted {
            return false;
        }
        self.pending_claude_model = Some(selection);
        true
    }

    fn claude_transcript_resumed(&self) -> bool {
        !self.context_session_ended
            && self
                .claude_waiting_since_ms
                .zip(self.claude_transcript_activity_at_ms)
                .is_some_and(|(waiting, activity)| activity > waiting)
    }
}

const FORK_SOURCE_IDENTITY: &str = "CLI returned the source conversation ID for the fork";
const FORK_IDENTITY_TIMEOUT: &str = "Fork 会话身份确认超时，请重试";
const FORK_IDENTITY_WAIT: Duration = Duration::from_secs(60);
const ACTIVE_PERMISSION_SESSION: &str = "active AI Session is required for permission respawn";
const FRESH_PERMISSION_IDENTITY_TIMEOUT: &str =
    "provider fresh session identity confirmation timed out";

#[derive(Default)]
struct Summary {
    raw: String,
    deadline: Option<Instant>,
}

#[derive(Debug)]
pub enum OwnerEvent {
    Terminal(WorkerEvent),
    /// The event range is committed before consumers refresh their graph views.
    Domain(DomainCommit),
    ProviderIdentity(Value),
    ReopenProvider {
        session_id: String,
        rebuild: Option<Box<ClaudeForkRebuild>>,
    },
    Conversation {
        card_id: String,
        update: ConversationUpdate,
    },
    Diagnostic {
        session_id: String,
        message: String,
    },
}

#[derive(Clone, Copy)]
pub(crate) enum LaunchActivity {
    Record,
    Preserve,
}

impl LaunchActivity {
    fn timestamp(self, now: i64) -> Option<i64> {
        match self {
            Self::Record => Some(now),
            Self::Preserve => None,
        }
    }
}

pub struct ClaudeForkRebuild {
    pub(crate) parent: String,
    pub(crate) child: String,
    pub(crate) plan: PreparedClaudeLaunch,
    pub(crate) activity: LaunchActivity,
}

impl std::fmt::Debug for ClaudeForkRebuild {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ClaudeForkRebuild")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationMode {
    Conversation,
    #[default]
    #[serde(other)]
    Terminal,
}

impl ConversationMode {
    const AGENT_LAUNCH_PREFERENCE: &str = "agent-launch-view.json";

    /// The global preference defaults to Conversation in UI-only agent mode.
    pub fn agent_launch_mode(root: &Path) -> Self {
        std::fs::read(root.join(Self::AGENT_LAUNCH_PREFERENCE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or(Self::Conversation)
    }

    pub fn enforce_conversation_only(root: &Path) -> Result<()> {
        Self::Conversation.save_agent_launch_mode(root)?;
        ConversationModeRecord::clear_manual_overrides(root)
    }

    pub fn save_agent_launch_mode(self, root: &Path) -> Result<()> {
        std::fs::create_dir_all(root)?;
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer(&mut file, &self)?;
        file.as_file().sync_all()?;
        file.persist(root.join(Self::AGENT_LAUNCH_PREFERENCE))?;
        Ok(())
    }
}

include!("conversation/owner_switch.rs");

#[cfg(all(unix, feature = "conversation-fake"))]
#[doc(hidden)]
#[path = "conversation/switch_fixture.rs"]
pub mod switch_fixture;

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct ConversationModeRecord {
    /// A locally staged handoff belongs to a newly created destination, not
    /// a missing native binding. Only the committed creation event admits it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handoff_seed: Option<String>,
    #[serde(default, skip_serializing_if = "continuations::Book::empty")]
    continuations: continuations::Book,
    #[serde(default)]
    conversation_mode: ConversationMode,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    awaiting_agent_choice: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backfill: Option<ConversationHistoryWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fixture_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    initial_permission: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    draft: Option<ConversationDraft>,
    // A draft with missing attachments must not become a plain-text send.
    // Do not persist their contents, names, paths or selection grants.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    reattach_materials: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unused: Option<quit_draft::Unused>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    manual_override: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    reserving_terminal: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    reserving_manual_override: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    switching: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    switch_failure: Option<SwitchError>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct ConversationHistoryWindow {
    id: String,
    provider_session_id: String,
    start: Option<crate::conversation::history::HistoryOffset>,
    end: Option<crate::conversation::history::HistoryOffset>,
    #[serde(default)]
    applied: bool,
}

impl ConversationHistoryWindow {
    fn has_unapplied_history(&self) -> bool {
        !self.applied && self.start != self.end
    }
}

fn conversation_mode_path(root: &Path, card_id: &str) -> PathBuf {
    let encoded: String = card_id
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    root.join("conversation-modes")
        .join(format!("{encoded}.json"))
}

#[cfg(feature = "conversation-fake")]
mod fourcards;

impl ConversationModeRecord {
    fn switch_error(&self) -> Option<SwitchError> {
        if self.switching {
            Some(SwitchError::StopUnconfirmed)
        } else {
            self.switch_failure.clone()
        }
    }

    #[cfg(feature = "conversation-fake")]
    fn check_fixture_kind(&self, kind: &str) -> Result<()> {
        let saved = self
            .fixture_kind
            .as_deref()
            .or_else(|| self.identity.as_ref().map(|_| "shell"));
        ensure!(
            saved.is_none_or(|saved| saved == kind),
            "The card provider does not match the saved conversation fixture"
        );
        Ok(())
    }

    fn save(&self, root: &Path, card_id: &str) -> Result<()> {
        let path = conversation_mode_path(root, card_id);
        let directory = path
            .parent()
            .context("Conversation mode directory is missing")?;
        std::fs::create_dir_all(directory)?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(&mut file, self)?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }

    fn load(root: &Path, card_id: &str) -> std::io::Result<Self> {
        match std::fs::File::open(conversation_mode_path(root, card_id)) {
            Ok(file) => Ok(serde_json::from_reader(file)?),
            #[cfg(all(unix, debug_assertions,feature="conversation-fake"))]
            Err(error) if error.kind()==std::io::ErrorKind::NotFound && fourcards::enabled(root) =>
                Ok(Self { conversation_mode: ConversationMode::Conversation, ..Self::default() }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn clear_manual_overrides(root: &Path) -> Result<()> {
        Self::clear_manual_overrides_except(root, &BTreeSet::new())
    }

    pub(crate) fn clear_manual_overrides_except(
        root: &Path,
        keep_encoded_names: &BTreeSet<String>,
    ) -> Result<()> {
        let dir = root.join("conversation-modes");
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|stem| keep_encoded_names.contains(stem))
            {
                continue;
            }
            let file = match std::fs::File::open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            let mut record: Self = serde_json::from_reader(file)?;
            if !record.manual_override || record.switching || record.switch_error().is_some() {
                continue;
            }
            record.manual_override = false;
            let directory = path
                .parent()
                .context("Conversation mode directory is missing")?;
            let mut tmp = tempfile::NamedTempFile::new_in(directory)?;
            serde_json::to_writer(&mut tmp, &record)?;
            tmp.as_file().sync_all()?;
            tmp.persist(&path)?;
        }
        Ok(())
    }
}

fn prepare_conversation_backfill(
    root: &Path,
    card_id: &str,
    provider_session_id: Option<&str>,
    path: Option<&Path>,
) -> Option<crate::transcript_backfill::TerminalBackfill> {
    use crate::{
        conversation::history::{ClaudeHistory, HistoryGapKind},
        transcript_backfill::TerminalBackfill,
    };
    let record = match ConversationModeRecord::load(root, card_id) {
        Ok(record) => record,
        Err(_) => {
            return Some(TerminalBackfill::without_output(Some(
                HistoryGapKind::UnreadableTranscript,
            )));
        }
    };
    let window = record.backfill?;
    if record.conversation_mode != ConversationMode::Terminal {
        // The switching transaction owns the terminal startup after exit from
        // conversation mode. A terminal launch that already exists stays intact.
        return None;
    }
    if (window.applied || (window.start.is_some() && window.start == window.end))
        && provider_session_id == Some(window.provider_session_id.as_str())
    {
        return Some(TerminalBackfill::without_output(None));
    }
    let gap = match (path, window.start, window.end) {
        (Some(path), Some(start), Some(end))
            if provider_session_id == Some(window.provider_session_id.as_str()) =>
        {
            let Ok(id) = uuid::Uuid::parse_str(&window.id) else {
                return Some(TerminalBackfill::without_output(Some(
                    HistoryGapKind::InvalidCursor,
                )));
            };
            return Some(TerminalBackfill::conversation(
                &ClaudeHistory::new(path),
                &id.to_string(),
                start,
                end,
            ));
        }
        (None, _, _) => HistoryGapKind::MissingTranscript,
        _ => HistoryGapKind::InvalidCursor,
    };
    Some(TerminalBackfill::without_output(Some(gap)))
}

fn finish_conversation_backfill(root: &Path, card_id: &str) -> Result<()> {
    let mut record = ConversationModeRecord::load(root, card_id)?;
    if let Some(window) = record.backfill.as_mut()
        && !window.applied
    {
        window.applied = true;
        record.save(root, card_id)?;
    }
    Ok(())
}

const MAX_CONVERSATION_DRAFT: usize = 64 * 1024;

pub(crate) struct CrossCardSend {
    pub(crate) text: String,
    pub(crate) submit: bool,
    pub(crate) mode: crate::session::InputMode,
    pub(crate) generation: Option<String>,
    pub(crate) draft_version: Option<u64>,
}

impl CrossCardSend {
    fn fingerprint(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        Sha256::digest(
            serde_json::to_vec(&json!([
                self.text,
                self.submit,
                match self.mode {
                    crate::session::InputMode::Auto => "auto",
                    crate::session::InputMode::Append => "append",
                    crate::session::InputMode::Replace => "replace",
                },
                self.generation,
                self.draft_version
            ]))
            .expect("cross-card request contains only scalar values"),
        )
        .into()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) enum DeliveryStatus {
    Staged,
    Queued,
    Delivered,
    Unknown,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CrossCardReceipt {
    pub(crate) status: DeliveryStatus,
    draft_version: u64,
    generation: String,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ConversationFault(pub(crate) &'static str, pub(crate) &'static str);

impl std::fmt::Display for ConversationFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.1)
    }
}

impl std::error::Error for ConversationFault {}

impl ConversationFault {
    const NOT_READY: Self = Self(
        "CONVERSATION_NOT_READY",
        "The target conversation is unavailable",
    );
    const WAITING: Self = Self(
        "WAITING_FOR_ANSWER",
        "The target is waiting for an approval or answer",
    );
    const SWITCHING: Self = Self("CONVERSATION_SWITCHING", "The target is changing modes");
    const BUSY: Self = Self(
        "CONVERSATION_BUSY",
        "The target already has a running or pending message",
    );
    const STALE: Self = Self(
        "STALE_GENERATION",
        "The target conversation generation has changed",
    );

    fn state(state: EngineState) -> Option<Self> {
        match state {
            EngineState::Switching => Some(Self::SWITCHING),
            EngineState::Ready { waiting: true, .. } => Some(Self::WAITING),
            EngineState::Ready {
                root_running: true, ..
            } => Some(Self::BUSY),
            EngineState::Ready { .. } => None,
            _ => Some(Self::NOT_READY),
        }
    }

    fn update(self) -> ConversationUpdate {
        ConversationUpdate::Error {
            code: self.0.into(),
            message: self.1.into(),
        }
    }
}

struct ConversationDelivery {
    key: String,
    fingerprint: [u8; 32],
    receipt: Option<Result<CrossCardReceipt, ConversationFault>>,
}

#[cfg(all(test, feature = "conversation-fake"))]
mod draft_receipt_tests;
#[cfg(all(test, feature = "conversation-fake"))]
mod submit_tests;
#[cfg(all(test, feature = "conversation-fake"))]
mod control_tests;
mod draft_edits;
mod control;
mod composer;
mod continuations;
pub(crate) use continuations::{BranchQueue, checkout::Prepared as PreparedBranch};
mod outbox;
mod changes;
mod quit_draft;
#[cfg(test)]
mod quit_draft_tests;
pub(crate) mod materials;

struct PendingConversationSend {
    control_id: Option<String>,
    key: Option<String>,
    draft_to_clear: Option<(String, u64)>,
    reply: mpsc::Receiver<Result<SendReceipt, ControllerError>>,
}

fn copy_binding(binding: &ProviderBinding) -> ProviderBinding {
    ProviderBinding {
        id: binding.id.clone(),
        provider_session_id: binding.provider_session_id.clone(),
        metadata: binding.metadata.clone(),
        resumable: binding.resumable,
        restore_state: binding.restore_state.clone(),
    }
}

fn provider_kind(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::Claude => "claude-code",
        ProviderId::Codex => "codex",
        ProviderId::Antigravity => "antigravity",
        ProviderId::Dsh => "dsh",
    }
}

fn conversation_adapter_error_code(error: &conversation::AdapterError) -> &'static str {
    // Provider error messages can include process output or launch settings.
    // Only log codes owned by the app, even when an adapter supplies arbitrary text.
    [
        "unsupported",
        "account_route_unavailable",
        "cwd_unavailable",
        "provider_unavailable",
        "provider_mismatch",
        "session_id_mismatch",
        "session_mismatch",
        "invalid_session",
        "spawn_failed",
        "pipe_open_failed",
        "pipe_read_failed",
        "pipe_write_failed",
        "invalid_frame",
        "process_exited",
        "initialize_failed",
        "initialize_timeout",
        "resume_timeout",
        "session_timeout",
        "session_failed",
        "stop_unconfirmed",
    ]
    .into_iter()
    .find(|code| *code == error.code)
    .unwrap_or("adapter_error")
}

fn conversation_worker_error_kind(error: &ControllerError) -> &'static str {
    match error {
        ControllerError::Adapter(error) => conversation_adapter_error_code(error),
        ControllerError::WorkerGone => "worker_exited",
        ControllerError::CardAlreadyOwned => "card_already_owned",
        ControllerError::WorkerStartFailed(_) => "worker_start_failed",
        ControllerError::StaleGeneration => "stale_generation",
        ControllerError::WrongIdentity => "wrong_identity",
        ControllerError::WrongRequestKind | ControllerError::Request(_) => "request_rejected",
        ControllerError::NotReady(_) => "not_ready",
        ControllerError::UnsupportedMode(_) => "unsupported_mode",
        ControllerError::Transition(_) => "invalid_transition",
    }
}

/// Inspect and Retry keep their existing error codes. Both use this exact
/// message for a local identity refusal before a provider is started.
pub const UNVERIFIED_RESTORE_MESSAGE: &str =
    "无法核实原会话的账号、权限与模型，已阻止自动恢复";

fn conversation_failure_kind(error: &anyhow::Error) -> &'static str {
    if error.downcast_ref::<&str>() == Some(&UNVERIFIED_RESTORE_MESSAGE)
        || error.is::<restore_gate::PreflightBlocked>() {
        "identity_unverified"
    } else if let Some(error) = error.downcast_ref::<ControllerError>() {
        conversation_worker_error_kind(error)
    } else if let Some(error) = error.downcast_ref::<conversation::AdapterError>() {
        conversation_adapter_error_code(error)
    } else if error.is::<std::io::Error>() {
        "io_error"
    } else if error.is::<serde_json::Error>() {
        "invalid_json"
    } else if error.is::<rusqlite::Error>() {
        "database_error"
    } else {
        "operation_rejected"
    }
}

struct ConversationCard {
    outbox: outbox::Outbox,
    continuation: continuations::State,
    hud: Option<conversation_hud::ConversationHud>,
    worker: ConversationWorkerHandle,
    events: mpsc::Receiver<ConversationWorkerEvent>,
    spec: ConversationStartSpec,
    state: EngineState,
    worker_generation: u64,
    ready_provider: Option<ProviderId>,
    ready_card_id: Option<String>,
    ready_generation: Option<u64>,
    identity: Option<String>,
    resume_expected: Option<String>,
    launch_metadata: Value,
    pending_run_id: Option<String>,
    _control_guard: Option<crate::host_control::RunControlGuard>,
    conversation_run_id: Option<String>,
    synced_work_status: Option<&'static str>,
    binding_recorded: bool,
    gate: RestoreGate,
    submitted: bool,
    user_submitted_turn: bool,
    start_error: Option<String>,
    worker_failed: bool,
    history_fault: Option<String>,
    resume_history: Option<mpsc::Receiver<conversation::history::ResumeHistory>>,
    replay_source: Option<Arc<ReplaySource>>,
    replay_expected: Option<String>,
    replay_binding: Option<ReplayBinding>,
    replay_first_generation: Option<u64>,
    recent_live: VecDeque<(conversation::EventEnvelope, usize)>,
    recent_live_bytes: usize,
    start_updates: Vec<ConversationUpdate>,
    draft: ConversationDraft,
    quit_draft: quit_draft::Changes,
    // Sorted UTF-8 boundaries in the current in-memory draft. Explicit
    // replacement resets them. Staging an append never parses the draft.
    append_offsets: Vec<usize>,
    history: draft_edits::History,
    composing: bool,
    controls: control::Ledger,
    composer: composer::Session,
    materials: materials::Tray,
    pending: Option<PendingConversationSend>,
    deliveries: VecDeque<ConversationDelivery>,
    #[cfg(feature = "conversation-fake")]
    history_path: Option<PathBuf>,
    #[cfg(feature = "conversation-fake")]
    demo_sender: Option<mpsc::Sender<conversation::EventEnvelope>>,
    #[cfg(feature = "conversation-fake")]
    demo_calls: Arc<Mutex<conversation::fake::FakeCalls>>,
}

impl ConversationCard {
    #[cfg(all(test, feature = "conversation-fake"))]
    fn local_fixture(
        stored: StoredSession,
        history_path: PathBuf,
        record: &ConversationModeRecord,
        adapter: Option<conversation::fake::FakeAdapter>,
    ) -> Result<Self> {
        Self::fixture_at(stored, history_path, record, adapter, None)
    }

    #[cfg(feature = "conversation-fake")]
    fn fixture_at(
        stored: StoredSession,
        history_path: PathBuf,
        record: &ConversationModeRecord,
        adapter: Option<conversation::fake::FakeAdapter>,
        slot: Option<usize>,
    ) -> Result<Self> {
        use conversation::{
            ProviderId,
            provider::{ProviderProfile, fixture_adapter},
        };

        record.check_fixture_kind(&stored.kind)?;
        let profile = if stored.kind == "shell" {
            None // Explicit local shell fixture used by the existing handoff contracts.
        } else {
            Some(ProviderProfile::for_card_kind(&stored.kind)?)
        };
        let acp_fixture = std::env::var("MATOU_TEST_ACP_MODEL").ok().filter(|m| {
            profile.is_none()
                && conversation::provider::fixtures_enabled()
                && std::env::var_os("MATOU_TEST_COMPOSER_CLI").as_deref()
                    == Some(std::ffi::OsStr::new("1"))
                && matches!(m.as_str(), "ok" | "wrong" | "reject" | "hold" | "late" | "replace")
        });
        let primary = std::env::var("MATOU_TEST_PRIMARY_MODEL").ok().filter(|m| {
            cfg!(debug_assertions)
                && profile.is_none()
                && conversation::provider::fixtures_enabled()
                && std::env::var("MATOU_TEST_COMPOSER_CLI").as_deref() == Ok("1")
                && std::env::var("MATOU_DISABLE_LIVE_EGRESS").as_deref() == Ok("1")
                && matches!(
                    m.as_str(),
                    "claude" | "codex" | "null" | "mismatch" | "foreign" | "recover" | "dsh" | "catalog" | "slow"
                )
        });
        let (primary, acp_fixture) = match slot {
            Some(slot) => fourcards::adapter(slot)?,
            None => (primary, acp_fixture),
        };
        let provider = if primary.as_deref() == Some("dsh") {
            ProviderId::Dsh
        } else if primary.as_deref() == Some("claude") {
            ProviderId::Claude
        } else if acp_fixture.is_some() {
            ProviderId::Antigravity
        } else {
            profile.map_or(ProviderId::Codex, ProviderProfile::id)
        };
        let spec = ConversationStartSpec {
            provider,
            card_id: stored.id,
            generation: 0,
            cwd: PathBuf::from(stored.cwd),
        };
        std::fs::create_dir_all(history_path.parent().context("Missing history directory")?)?;
        let resume = record
            .identity
            .clone()
            .or_else(|| (slot.is_none() && profile.is_none() && history_path.is_file()).then(|| "session-a".into()));
        let use_legacy_replies = adapter.is_some() || profile.is_none();
        let fake = match (adapter, profile) {
            (Some(adapter), None) => adapter,
            (Some(_), Some(_)) => {
                anyhow::bail!("The injected adapter belongs to the shell fixture")
            }
            (None, Some(profile)) => {
                fixture_adapter(&spec, resume.as_deref(), demo_events(Some(profile)))?
            }
            (None, None) => match &resume {
                Some(id) => conversation::fake::FakeAdapter::bound(
                    provider,
                    spec.card_id.clone(),
                    id.clone(),
                ),
                None => conversation::fake::FakeAdapter::scripted(demo_events(None))
                    .initial_id(Uuid::new_v4().to_string()),
            },
        };
        let demo_sender = use_legacy_replies.then(|| fake.event_sender());
        let demo_calls = fake.calls();
        // A debug-only shell fixture exercises the real protocol adapter over
        // stdio. Never consult the user's provider executable or configuration.
        let log_ext = if slot.is_some() { "counts" } else { "frames" };
        let adapter: Box<dyn conversation::Adapter> = if profile.is_none()
            && conversation::provider::fixtures_enabled()
            && std::env::var_os("MATOU_TEST_COMPOSER_CLI").as_deref()
                == Some(std::ffi::OsStr::new("1"))
        {
            use conversation::codex::{CodexAdapter, CodexLaunch};
            use std::{collections::BTreeMap, ffi::OsString};

            // Node needs Windows startup paths even when launched by absolute
            // path. Keep env_clear and never forward the parent's CLI settings.
            fn fixture_env<const N: usize>(
                entries: [(OsString, OsString); N],
            ) -> BTreeMap<OsString, OsString> {
                let mut env = BTreeMap::from(entries);
                if cfg!(windows) {
                    for key in ["SystemRoot", "TEMP", "TMP", "USERPROFILE"] {
                        if let Some(value) = std::env::var_os(key) {
                            env.insert(key.into(), value);
                        }
                    }
                }
                env
            }

            let executable = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .map(|path| path.join(if cfg!(windows) { "node.exe" } else { "node" }))
                .find(|p| p.is_absolute() && p.is_file())
                .context("Missing offline fixture interpreter")?;
            if primary.as_deref() == Some("dsh") {
                use conversation::dsh::{DshAdapter, DshLaunch};
                let mut launch = DshLaunch::new(executable, vec![
                    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/dsh/fake-dsh.cjs").into()
                ]).with_environment(fixture_env([(
                    "MATOU_DSH_FIXTURE_LOG".into(),
                    history_path.with_extension(log_ext).into_os_string(),
                )]))
                    .with_provider_model("deepseek-official", "fixture-model");
                launch.inherit_env = false;
                Box::new(DshAdapter::new(launch, spec.clone()))
            } else if primary.as_deref() == Some("claude") {
                use conversation::claude::{ClaudeAdapter, ClaudeLaunch};
                Box::new(ClaudeAdapter::new(
                    ClaudeLaunch {
                        executable,
                        args: vec![
                            concat!(
                                env!("CARGO_MANIFEST_DIR"),
                                "/tests/fixtures/claude/fake-claude.cjs"
                            )
                            .into(),
                        ],
                        inherit_env: false,
                        env: fixture_env([
                            (
                                "MATOU_FIXTURE_LOG".into(),
                                history_path.with_extension(log_ext).into_os_string(),
                            ),
                            ("MATOU_FIXTURE_SCENARIO".into(), "checked-model-wire".into()),
                            (
                                "CLAUDE_CONFIG_DIR".into(),
                                spec.cwd.clone().into_os_string(),
                            ),
                            ("MATOU_FIXTURE_SETTING".into(), "fixture-setting".into()),
                            (
                                "ANTHROPIC_BASE_URL".into(),
                                "https://fixture.invalid".into(),
                            ),
                            ("ANTHROPIC_AUTH_TOKEN".into(), "fixture-token".into()),
                            ("ANTHROPIC_API_KEY".into(), "fixture-key".into()),
                        ]),
                    },
                    spec.clone(),
                ))
            } else if let Some(mode) = acp_fixture {
                let log = history_path.with_extension(log_ext);
                let launch = agent_client_protocol::AcpAgent::from_args([
                    executable.to_str().context("fixture interpreter")?,
                    "-e",
                    include_str!("../tests/fixtures/composer-acp.cjs"),
                    log.to_str().context("fixture log")?,
                    &mode,
                ])?;
                Box::new(conversation::antigravity::AntigravityAdapter::new(
                    launch,
                    spec.clone(),
                ))
            } else {
                Box::new(CodexAdapter::new(
                    CodexLaunch {
                        executable,
                        args: vec![
                            concat!(
                                env!("CARGO_MANIFEST_DIR"),
                                "/tests/fixtures/codex/fake-codex.cjs"
                            )
                            .into(),
                        ],
                        env: fixture_env([
                            (
                                "MATOU_CODEX_LOG".into(),
                                history_path.with_extension(log_ext).into_os_string(),
                            ),
                            (
                                "MATOU_CODEX_SCENARIO".into(),
                                match primary.as_deref() {
                                    Some("catalog") => "settings-catalog",
                                    Some("slow") => "settings-slow",
                                    Some("codex") => "settings",
                                    Some("recover") => "settings-recover",
                                    Some("null") => "settings-null",
                                    Some("mismatch") => "settings-mismatch",
                                    Some("foreign") => "settings-foreign",
                                    _ => "normal",
                                }
                                .into(),
                            ),
                        ]),
                        inherit_env: false,
                        ..Default::default()
                    },
                    spec.clone(),
                ))
            }
        } else {
            Box::new(fake)
        };
        let (worker, events) =
            conversation::ConversationWorker::spawn(spec.card_id.clone(), provider, adapter);
        #[cfg(debug_assertions)]
        let worker = {
            // Negative capability fixtures may only remove permissions.
            let mut worker = worker;
            if profile.is_none()
                && conversation::provider::fixtures_enabled()
                && std::env::var("MATOU_TEST_COMPOSER_CLI").as_deref() == Ok("1")
            {
                if std::env::var("MATOU_TEST_TEXT_ONLY").as_deref() == Ok("1") {
                    worker.supports_compact = false;
                }
                if std::env::var("MATOU_TEST_MENU_BODY").as_deref() == Ok("1") {
                    worker.supports_materials = false;
                    worker.supports_steer = false;
                    worker.supports_interrupt = false;
                }
            }
            worker
        };
        match &resume {
            Some(identity) => worker.resume(spec.clone(), identity.clone())?,
            None => worker.send_command(ConversationWorkerCommand::Start(spec.clone()))?,
        }
        Ok(Self {
            worker,
            events,
            spec,
            worker_generation: 0,
            outbox: Default::default(),
            continuation: continuations::State::load(record),
            ready_provider: None,
            ready_card_id: None,
            ready_generation: None,
            identity: None,
            resume_expected: None,
            launch_metadata: Value::Null,
            conversation_run_id: None,
            synced_work_status: None,
            gate: Default::default(),
            binding_recorded: false,
            submitted: resume.is_some(),
            user_submitted_turn: false,
            start_error: None,
            worker_failed: false,
            history_fault: None,
            resume_history: None,
            replay_source: None,
            replay_expected: None,
            replay_binding: None,
            replay_first_generation: None,
            recent_live: VecDeque::new(),
            recent_live_bytes: 0,
            start_updates: Vec::new(),
            state: EngineState::Starting,
            draft: ConversationDraft {
                generation: Uuid::new_v4().to_string(),
                ..record.draft.clone().unwrap_or_default()
            },
            quit_draft: Default::default(),
            append_offsets: Vec::new(),
            history: record
                .draft
                .as_ref()
                .map(|d| draft_edits::History::restored(&d.text))
                .unwrap_or_default(),
            composing: false,
            controls: Default::default(),
            composer: Default::default(),
            materials: materials::Tray::restored(record.reattach_materials),
            pending: None,
            deliveries: VecDeque::new(),
            hud: None,
            pending_run_id: None,
            _control_guard: None,
            history_path: Some(history_path),
            demo_sender,
            demo_calls,
        })
    }

    fn real(
        stored: StoredSession,
        record: &ConversationModeRecord,
        plan: conversation::launch::ConversationLaunchPlan,
        binding: Option<&ProviderBinding>,
        managed_root: Option<&Path>,
    ) -> Result<Self> {
        Self::real_with_listener(stored, record, plan, binding, managed_root, None)
    }

    fn real_with_listener(
        stored: StoredSession, record: &ConversationModeRecord,
        plan: conversation::launch::ConversationLaunchPlan,
        binding: Option<&ProviderBinding>, managed_root: Option<&Path>,
        listener: Option<Arc<conversation::codex::ManagedCodex>>,
    ) -> Result<Self> {
        use conversation::provider::real_adapter_with_plan;

        let provider = plan.provider();
        let spec = ConversationStartSpec {
            provider,
            card_id: stored.id,
            generation: 0,
            cwd: PathBuf::from(stored.cwd),
        };
        let resume = plan.resume_id().map(str::to_owned).or_else(|| {
            binding
                .filter(|binding| binding.resumable)
                .map(|binding| binding.provider_session_id.clone())
        });
        let mut launch_metadata = plan.binding_metadata(&spec.cwd);
        if let (Some(target), Some(source)) = (
            launch_metadata.as_object_mut(),
            binding.map(|binding| &binding.metadata),
        ) && let Some(source) = source.as_object()
        {
            for (key, value) in source {
                target.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
        launch_metadata["provider"] = json!(provider_kind(provider));
        let confirmed_resume_id = binding
            .filter(|binding| binding.resumable && !binding.provider_session_id.trim().is_empty())
            .map(|binding| binding.provider_session_id.as_str())
            .filter(|expected| resume.as_deref() == Some(*expected));
        let environment = plan.environment();
        let replay_source = match provider {
            ProviderId::Dsh => {
                let root = dsh_history_root(Some(&environment));
                Some(ReplaySource::dsh(
                    root.as_deref(),
                    &spec.cwd,
                    resume.as_deref(),
                ))
            }
            ProviderId::Claude if record.continuations.empty() => confirmed_resume_id
                .map(|expected| {
                    let root = claude_projects_for(&spec.cwd, &environment);
                    ReplaySource::claude(root.as_deref(), &spec.cwd, expected).0
                })
                .filter(|source| source.has_readable_history()),
            ProviderId::Antigravity if record.continuations.empty() => confirmed_resume_id
                .and_then(|expected| {
                    let home = crate::antigravity_launch::env_value(&environment, "HOME")?;
                    let root =
                        crate::antigravity_catalog::catalog_root(Path::new(home), &environment);
                    root.is_absolute()
                        .then(|| ReplaySource::antigravity(&root, &spec.cwd, expected))
                })
                .filter(|source| source.has_readable_history()),
            _ => None,
        };
        let replay_binding = if record.continuations.empty() {
            confirmed_resume_id.and_then(|expected| {
                replay_source
                    .as_ref()
                    .filter(|source| source.has_readable_history())
                    .map(|source| source.binding(expected.to_owned(), 0))
            })
        } else {
            None
        };
        let replay_expected = resume.clone();
        let hud = Some(conversation_hud::ConversationHud::new(&spec, &plan));
        let mut composer = composer::Session::default();
        composer.menus = conversation::composer::slash::Menus::for_card(&plan, &spec.cwd);
        let launch = restore::Launch::capture(&plan, &spec.cwd);
        let (mut adapter, managed_codex) = match (plan, managed_root) {
            (conversation::launch::ConversationLaunchPlan::Codex { .. }, None) if listener.is_some() => {
                ensure!(resume.is_some(), "Managed Codex requires the original identity");
                let card = listener.unwrap();
                let client = conversation::codex::CodexAdapter::attach_card(card.clone());
                (Box::new(client) as Box<dyn conversation::Adapter>, Some(card))
            }
            (conversation::launch::ConversationLaunchPlan::Codex { launch, reservation, .. }, Some(root))
                if (resume.is_none() && binding.is_none_or(|b| !b.resumable) && record.identity.is_none())
                    || resume.as_deref().is_some_and(|id| binding.is_some_and(|b| b.resumable && b.provider_session_id == id)) => {
                let (mut client, handle) = conversation::codex::CodexAdapter::managed(
                    launch, spec.clone(), root.to_owned(),
                );
                if let Some(id) = &resume {
                    client.restore_saved_thread(id.clone());
                } else if let Some(facts) = reservation {
                    if facts.permission.and_then(|p| p.plan_change(ProviderId::Codex)).is_some() {
                        launch_metadata["codexApprovalVerified"] = json!(true);
                    }
                    if facts.permission.and_then(|p| p.codex_profile()).is_some() {
                        launch_metadata["codexSandboxVerified"] = json!(true);
                    }
                    client.reserve_thread(facts);
                }
                (Box::new(client) as Box<dyn conversation::Adapter>, Some(handle))
            }
            (plan, _) => (real_adapter_with_plan(plan, spec.clone())?, None),
        };
        record.continuations.configure(adapter.as_mut(), resume.as_deref(), &spec)?;
        let resume_history = resume.as_ref().and_then(|_| adapter.subscribe_resume_history());
        let (worker, events) =
            conversation::ConversationWorker::spawn(spec.card_id.clone(), provider, adapter);
        match &resume {
            Some(identity) => worker.resume(spec.clone(), identity.clone())?,
            None => worker.send_command(ConversationWorkerCommand::Start(spec.clone()))?,
        }
        Ok(Self {
            worker,
            events,
            spec,
            worker_generation: 0,
            outbox: Default::default(),
            continuation: continuations::State::load(record),
            ready_provider: None,
            ready_card_id: None,
            ready_generation: None,
            identity: None,
            resume_expected: binding
                .filter(|binding| binding.resumable)
                .map(|binding| binding.provider_session_id.clone()),
            launch_metadata,
            hud,
            gate: RestoreGate { managed_codex, launch, ..Default::default() },
            pending_run_id: None,
            _control_guard: None,
            conversation_run_id: None,
            synced_work_status: None,
            binding_recorded: false,
            submitted: resume.is_some(),
            user_submitted_turn: false,
            state: EngineState::Starting,
            start_error: None,
            worker_failed: false,
            history_fault: None,
            resume_history,
            replay_source,
            replay_expected,
            replay_binding,
            replay_first_generation: None,
            recent_live: VecDeque::new(),
            recent_live_bytes: 0,
            start_updates: Vec::new(),
            draft: ConversationDraft {
                generation: Uuid::new_v4().to_string(),
                ..record.draft.clone().unwrap_or_default()
            },
            quit_draft: Default::default(),
            append_offsets: Vec::new(),
            history: record.draft.as_ref().map(|d| draft_edits::History::restored(&d.text)).unwrap_or_default(),
            composing: false,
            controls: Default::default(),
            composer,
            materials: materials::Tray::restored(record.reattach_materials),
            pending: None,
            deliveries: VecDeque::new(),
            #[cfg(feature = "conversation-fake")]
            history_path: None,
            #[cfg(feature = "conversation-fake")]
            demo_sender: None,
            #[cfg(feature = "conversation-fake")]
            demo_calls: Arc::new(Mutex::new(conversation::fake::FakeCalls::default())),
        })
    }

    fn ready_identity_matches(&self, card_id: &str, expected_session: Option<&str>) -> bool {
        self.ready_provider == Some(self.spec.provider)
            && self.ready_card_id.as_deref() == Some(card_id)
            && self.ready_generation == Some(self.worker_generation)
            && expected_session.is_none_or(|expected| self.identity.as_deref() == Some(expected))
    }

    fn validate_draft(
        &self,
        generation: Option<&str>,
        version: Option<u64>,
        sending: bool,
    ) -> Result<(), ConversationFault> {
        if generation.is_some_and(|generation| generation != self.draft.generation) {
            return Err(ConversationFault::STALE);
        }
        if version.is_some_and(|version| version != self.draft.version) {
            return Err(ConversationFault(
                "DRAFT_VERSION_MISMATCH",
                "The target card draft has changed",
            ));
        }
        if sending {
            if let Some(fault) = ConversationFault::state(self.state) {
                return Err(fault);
            }
            self.validate_send()?;
        }
        Ok(())
    }

    // The client may exit after reading the switch but before replying. The
    // permission ticket must never strand the text behind an older disk draft.
    fn checkpoint_permission_draft(&self, root: &Path) -> Result<()> {
        let id = &self.spec.card_id;
        let mut record = ConversationModeRecord::load(root, id)?;
        ensure!(record.conversation_mode == ConversationMode::Conversation
            && record.switch_error().is_none() && !self.composing && !self.materials.occupied()
            && !self.quit_draft.changed_target && !self.quit_draft.unknown
            && record.identity.as_ref().is_none_or(|old| Some(old) == self.identity.as_ref())
            && record.draft.as_ref().is_none_or(|d| d.version <= self.draft.version),
            "Cannot checkpoint the permission change draft");
        // Keep the version even for an explicit clear while the ticket is open.
        record.draft = Some(self.draft.clone());
        record.reattach_materials = false;
        record.save(root, id)
    }

    fn validate_send(&self) -> Result<(), ConversationFault> {
        if self.gate.locked() { return Err(ConversationFault::NOT_READY); }
        if self.composing {
            return Err(ConversationFault(
                "DRAFT_CONFLICT",
                "The target card is composing text",
            ));
        }
        if self.pending.is_some() || self.outbox.steering() || self.composer.permission_locked() || self.composer.busy(&self.draft) {
            return Err(ConversationFault::BUSY);
        }
        Ok(())
    }

    fn set_draft(&mut self, text: String) {
        self.composer.cleared = None;
        self.append_offsets.clear();
        self.history = Default::default();
        self.quit_draft.changed(text.is_empty());
        self.draft.text = text;
        self.draft.view = Default::default();
        self.draft.version += 1;
        self.composer.draft_changed(&self.draft);
    }

    fn receipt(&self, status: DeliveryStatus) -> CrossCardReceipt {
        CrossCardReceipt {
            status,
            draft_version: self.draft.version,
            generation: self.draft.generation.clone(),
        }
    }

    fn check_text(
        &self,
        text: &str,
        cross_card: bool,
        append_offsets: &[usize],
        uncertain: &[usize],
    ) -> Result<(), ConversationFault> {
        use conversation::composer::resolve::{
            Decision, Reason, Route, Selection, SlashIntent, SubmitContext, resolve,
        };

        let input = SubmitContext {
            text,
            provider: self.spec.provider,
            composing: self.composing,
            cross_card,
            has_materials: false,
            selection: Selection::None,
            slash_intent: SlashIntent::Unverified,
        };
        // Announced names disambiguate path prefixes, but never authorize a command.
        match resolve(input, self.composer.discovery.as_ref(), None, append_offsets, uncertain) {
            Decision::Execute(Route::Text, _) => Ok(()),
            Decision::Reject(Reason::UnknownCommand | Reason::CrossCardConflict) => Err(
                ConversationFault("COMPOSER_COMMAND_UNAVAILABLE", "Command unavailable. Nothing was sent."),
            ),
            Decision::Reject(Reason::TooLarge) => Err(ConversationFault(
                "COMPOSER_INPUT_REJECTED",
                "Draft exceeds the 64 KB limit. Nothing was sent.",
            )),
            Decision::Reject(Reason::InvalidArguments) => Err(ConversationFault(
                "COMPOSER_INPUT_REJECTED",
                "Check slash command syntax or line-start /token. Nothing was sent.",
            )),
            Decision::Reject(Reason::AmbiguousIntent) => Err(ConversationFault(
                "COMPOSER_INPUT_REJECTED",
                "Check unresolved @reference, $skill, or unclosed /* comment. Nothing was sent.",
            )),
            _ => Err(ConversationFault(
                "COMPOSER_INPUT_REJECTED",
                "Check the draft for commands or references. Nothing was sent.",
            )),
        }
    }

    fn submit(
        &mut self,
        text: String,
        key: Option<String>,
        intent: SendIntent,
        clear_draft: bool,
    ) -> Result<(), ConversationFault> {
        if self.gate.locked() || self.composer.permission_locked() {
            return Err(ConversationFault::NOT_READY);
        }
        let reply = self
            .worker
            .send_checked(
                self.worker_generation,
                SendInput {
                    text: self.continuation.prepare_text(text),
                    attachments: Vec::new(),
                    intent,
                },
            )
            .map_err(|_| ConversationFault::NOT_READY)?;
        self.submitted = true;
        self.user_submitted_turn = true;
        self.pending = Some(PendingConversationSend {
            control_id: None,
            key,
            draft_to_clear: clear_draft.then(|| (self.draft.generation.clone(), self.draft.version)),
            reply,
        });
        Ok(())
    }

    fn remember_live(&mut self, envelope: &conversation::EventEnvelope) {
        const MAX_LIVE_BYTES: usize = 512 * 1024;
        let Ok(bytes) = serde_json::to_vec(envelope) else {
            return;
        };
        if bytes.len() > MAX_LIVE_BYTES {
            return;
        }
        while self.recent_live.len() >= 128 || self.recent_live_bytes + bytes.len() > MAX_LIVE_BYTES
        {
            let Some((_, size)) = self.recent_live.pop_front() else {
                break;
            };
            self.recent_live_bytes -= size;
        }
        self.recent_live_bytes += bytes.len();
        self.recent_live.push_back((envelope.clone(), bytes.len()));
    }

    fn inspect_replay(&self) -> impl Iterator<Item = ConversationUpdate> + '_ {
        self.replay_binding
            .iter()
            .cloned()
            .map(ConversationUpdate::HistoryBinding)
            .chain(
                self.recent_live
                    .iter()
                    .map(|(event, _)| ConversationUpdate::Envelope(event.clone())),
            )
    }

    fn poll_events(&mut self, starting_switch: bool, limit: usize) -> Vec<ConversationUpdate> {
        self.poll_events_with_store(starting_switch, limit, None)
    }

    fn poll_events_with_store(&mut self, starting_switch: bool, limit: usize, store: Option<(&Connection, &str)>) -> Vec<ConversationUpdate> {
        let mut updates = Vec::new();
        for _ in 0..limit {
            let Some(event) = self.gate.buffer.pop_front().or_else(|| self.events.try_recv().ok()) else {
                break;
            };
            match event {
                ConversationWorkerEvent::QuestionSubmission(meta, request_id, answers) => {
                    if self.spec.card_id == meta.card_id
                        && self.spec.provider == meta.provider
                        && self.identity.as_ref() == Some(&meta.session_id)
                        && self.worker_generation == meta.generation
                    {
                        self.continuation.answers.insert(meta, (request_id, answers));
                    }
                }
                ConversationWorkerEvent::SentImages(meta, images) => {
                    if self.composer.subscribed() && self.spec.card_id == meta.card_id
                        && self.spec.provider == meta.provider && self.identity.as_ref() == Some(&meta.session_id)
                        && self.worker_generation == meta.generation && images.generation == meta.generation
                    {
                        self.continuation.images.insert((images.generation,images.message.clone()));
                        updates.push(ConversationUpdate::Composer(crate::protocol::ComposerUpdate::SentImages {
                            scope: self.composer.scope, images,
                        }));
                    }
                }
                ConversationWorkerEvent::Facts(facts, rollout) => {
                    if let Some(hud) = &mut self.hud { hud.rollout = rollout; }
                    self.gate.current = Some(self.gate.launch.snapshot(&self.spec.cwd, facts));
                }
                ConversationWorkerEvent::Envelope(envelope) => {
                    if matches!(envelope.event, conversation::ConversationEvent::TurnStarted { .. }
                        | conversation::ConversationEvent::MessageDone { .. }
                        | conversation::ConversationEvent::ToolStarted { .. }
                        | conversation::ConversationEvent::ApprovalRequested { .. }
                        | conversation::ConversationEvent::QuestionRequested { .. })
                    {
                        self.submitted = true;
        self.user_submitted_turn = true;
                    }
                    if let Some(hud) = &mut self.hud
                        && self.spec.card_id == envelope.meta.card_id
                        && self.spec.provider == envelope.meta.provider
                        && (matches!(envelope.event, conversation::ConversationEvent::Ready)
                            || (self.identity.as_ref() == Some(&envelope.meta.session_id)
                                && self.worker_generation == envelope.meta.generation))
                    {
                        hud.observe(&envelope.event, &envelope.meta.session_id);
                    }
                    self.composer.observe(&envelope);
                    if matches!(envelope.event, conversation::ConversationEvent::Ready) {
                        if self.identity.as_ref().is_some_and(|old| old != &envelope.meta.session_id) {
                            self.quit_draft.changed_target = true;
                        }
                        self.composer.revoke();
                        self.controls.invalidate();
                        self.materials.revoke();
                        self.worker_generation = envelope.meta.generation;
                        self.ready_provider = Some(envelope.meta.provider);
                        self.ready_card_id = Some(envelope.meta.card_id.clone());
                        self.ready_generation = Some(envelope.meta.generation);
                        self.identity = Some(envelope.meta.session_id.clone());
                        self.history.reset_generation();
                        if self.spec.provider.uses_resume_snapshot() {
                            let reused_eager_source = !self.continuation.launching
                                && !self.continuation.needs_text()
                                && !self.quit_draft.resumed_empty
                                && self.replay_binding.as_ref().is_some_and(|old| {
                                    old.generation == 0
                                        && old.provider == envelope.meta.provider
                                        && old.session_id == envelope.meta.session_id
                                })
                                && self
                                    .replay_source
                                    .as_ref()
                                    .is_some_and(|source| source.has_readable_history());
                            let worker_source = self
                                .resume_history
                                .take()
                                .and_then(|inbox| inbox.try_recv().ok())
                                .filter(|(ready, _)| *ready == envelope.meta)
                                .map(|(_, source)| source);
                            self.replay_binding = None;
                            self.replay_first_generation = None;
                            self.recent_live.clear();
                            self.recent_live_bytes = 0;
                            if !(reused_eager_source && worker_source.is_some()) {
                                self.replay_source = worker_source;
                            }
                            if self.quit_draft.resumed_empty {
                                self.quit_draft.resumed_empty = self.resume_expected.as_ref() == self.identity.as_ref()
                                    && self.replay_source.as_ref().is_some_and(|s| s.unwritten_acp()
                                        || self.spec.provider == ProviderId::Codex && s.empty_codex());
                                if self.quit_draft.resumed_empty {
                                    self.replay_source = None;
                                } else {
                                    self.submitted = true;
        self.user_submitted_turn = true;
                                }
                            }
                        }
                        self.draft.generation = Uuid::new_v4().to_string();
                        self.add_context_rows(&envelope.meta.session_id);
                        self.composing = false;
                        updates.push(ConversationUpdate::Draft(self.draft.clone()));
                    }
                    if let Some(source) = &self.replay_source {
                        if matches!(envelope.event, conversation::ConversationEvent::Ready)
                            && envelope.meta.provider == self.spec.provider
                            && envelope.meta.card_id == self.spec.card_id
                            && self
                                .replay_expected
                                .as_ref()
                                .is_none_or(|id| *id == envelope.meta.session_id)
                        {
                            let binding = source.binding(
                                envelope.meta.session_id.clone(),
                                envelope.meta.generation,
                            );
                            self.replay_first_generation.get_or_insert(binding.generation);
                            self.replay_binding = Some(binding.clone());
                            self.recent_live.clear();
                            self.recent_live_bytes = 0;
                            updates.push(ConversationUpdate::HistoryBinding(binding));
                        } else if self.spec.provider == ProviderId::Dsh && self.replay_binding.as_ref().is_some_and(|binding| {
                            binding.generation == envelope.meta.generation
                                && binding.session_id == envelope.meta.session_id
                        }) {
                            self.remember_live(&envelope);
                        }
                    }
                    #[cfg(feature = "conversation-fake")]
                    self.advance_demo(&envelope);
                    #[cfg(feature = "conversation-fake")]
                    if !starting_switch
                        && let Some(history_path) = self.history_path.as_deref()
                        && let Err(error) = record_demo_history(
                            history_path,
                            &envelope,
                            self.observed_demo_response(&envelope),
                        )
                    {
                        self.history_fault = Some(format!("{error:#}"));
                        eprintln!("[conversation] append local history: {error:#}");
                    }
                    updates.push(ConversationUpdate::Envelope(envelope));
                }
                ConversationWorkerEvent::State(state) => {
                    if !self.worker_failed || starting_switch {
                        if self.state != state {
                            self.controls.invalidate();
                        }
                        if !matches!(state, EngineState::Ready { .. }) {
                            self.materials.revoke();
                        }
                        if matches!(state, EngineState::Stopped | EngineState::RecoveryFailed) {
                            self._control_guard = None;
                        }
                        self.state = state;
                        updates.push(ConversationUpdate::State(state));
                        updates.extend(self.permission_notice());
                    }
                }
                ConversationWorkerEvent::Receipt(receipt) => {
                    updates.push(ConversationUpdate::Receipt(receipt))
                }
                ConversationWorkerEvent::Error(error) => {
                    eprintln!(
                        "[conversation] card={} worker error: provider={:?} kind={}",
                        self.spec.card_id,
                        self.spec.provider,
                        conversation_worker_error_kind(&error),
                    );
                    if starting_switch {
                        self.start_error = Some(error.to_string());
                    }
                    if self.is_worker_start_failure(&error) {
                        self.materials.revoke();
                        self._control_guard = None;
                        self.worker_failed = true;
                        self.state = EngineState::RecoveryFailed;
                        updates.retain(|update| {
                            !matches!(
                                update,
                                ConversationUpdate::State(
                                    EngineState::Starting | EngineState::Recovering
                                )
                            )
                        });
                        updates.push(ConversationUpdate::State(self.state));
                    }
                    updates.push(ConversationUpdate::Error {
                        code: match &error {
                            ControllerError::Adapter(error) if error.code == "unsupported" => {
                                "unsupported"
                            }
                            _ => "CONVERSATION_WORKER_ERROR",
                        }
                        .into(),
                        message: error.to_string(),
                    });
                }
            }
        }
        self.poll_composer_with_store(&mut updates, store);
        let result = match self
            .pending
            .as_ref()
            .map(|pending| pending.reply.try_recv())
        {
            Some(Ok(result)) => result,
            Some(Err(mpsc::TryRecvError::Disconnected)) => Err(ControllerError::WorkerGone),
            _ => return updates,
        };
        let pending = self
            .pending
            .take()
            .expect("completed conversation delivery is pending");
        if let Some(id) = &pending.control_id {
            self.finish_control(id, &result, &mut updates);
            return updates;
        }
        let status = match &result {
            Ok(receipt) if receipt.accepted => {
                if !self.composing && pending.draft_to_clear.is_some_and(|(generation, version)| {
                    generation == self.draft.generation && version == self.draft.version
                }) {
                    self.clear_submission(pending.key.is_none());
                    updates.push(ConversationUpdate::Draft(self.draft.clone()));
                }
                Ok(
                    self.receipt(if receipt.destination == SendDestination::NextTurn {
                        DeliveryStatus::Queued
                    } else {
                        DeliveryStatus::Delivered
                    }),
                )
            }
            Err(ControllerError::StaleGeneration) => Err(ConversationFault::STALE),
            Err(ControllerError::NotReady(state)) => {
                Err(ConversationFault::state(*state).unwrap_or(ConversationFault::NOT_READY))
            }
            _ => {
                if pending.draft_to_clear.is_some() {
                    self.quit_draft.unknown = true;
                }
                Ok(self.receipt(DeliveryStatus::Unknown))
            },
        };
        if let Some(key) = pending.key {
            if let Some(delivery) = self
                .deliveries
                .iter_mut()
                .find(|delivery| delivery.key == key)
            {
                delivery.receipt = Some(status);
            }
        } else if let Err(fault) = status
            && fault.0 != ConversationFault::STALE.0
        {
            updates.push(fault.update());
        } else {
            updates.push(ConversationUpdate::Receipt(result.unwrap_or(SendReceipt {
                accepted: false,
                destination: SendDestination::NewTurn,
            })));
        }
        updates
    }

    fn is_worker_start_failure(&self, error: &ControllerError) -> bool {
        matches!(
            error,
            ControllerError::CardAlreadyOwned
                | ControllerError::WorkerGone
                | ControllerError::WorkerStartFailed(_)
        ) || matches!(self.state, EngineState::Starting | EngineState::Recovering)
    }

    #[cfg(feature = "conversation-fake")]
    fn observed_demo_response(&self, envelope: &conversation::EventEnvelope) -> Option<Value> {
        let conversation::ConversationEvent::RequestResolved {
            request_id,
            outcome,
        } = &envelope.event
        else {
            return None;
        };
        if !matches!(
            outcome,
            conversation::RequestOutcome::Answered | conversation::RequestOutcome::Cancelled
        ) {
            return None;
        }
        let calls = self.demo_calls.lock().ok()?;
        let current = |meta: &conversation::EventMeta, id: &str| {
            meta.generation == envelope.meta.generation && id == request_id
        };
        if let Some((_, _, decision)) = calls
            .approvals
            .iter()
            .rev()
            .find(|(meta, id, _)| current(meta, id))
        {
            Some(
                json!({"type": "permission_decision", "request_id": request_id,
                "decision": decision, "outcome": outcome}),
            )
        } else {
            let (_, _, answers) = calls
                .questions
                .iter()
                .rev()
                .find(|(meta, id, _)| current(meta, id))?;
            Some(json!({
                "type": "user", "message": { "content": [{ "type": "tool_result",
                    "tool_use_id": request_id, "status": "answered", "answers": answers }] },
            }))
        }
    }

    #[cfg(feature = "conversation-fake")]
    fn advance_demo(&self, envelope: &conversation::EventEnvelope) {
        if let Some(sender) = &self.demo_sender
            && let conversation::ConversationEvent::TurnStarted { turn_id } = &envelope.event
        {
            let text = self.demo_calls.lock().ok().and_then(|calls| {
                calls
                    .sent
                    .iter()
                    .rev()
                    .find(|input| input.intent == SendIntent::NewTurn)
                    .map(|input| input.text.clone())
            });
            if let Some(text) = text {
                let mut reply = demo_reply(&envelope.meta, turn_id, text).into_iter();
                for event in reply.by_ref().take(2) {
                    let _ = sender.send(event);
                }
                let sender = sender.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(550));
                    for event in reply {
                        let _ = sender.send(event);
                    }
                });
            }
        }
    }
}

fn conversation_update(card_id: &str, update: ConversationUpdate) -> OwnerEvent {
    OwnerEvent::Conversation {
        card_id: card_id.into(),
        update,
    }
}

fn conversation_work_status(state: EngineState) -> &'static str {
    match state {
        EngineState::Starting | EngineState::Recovering | EngineState::Switching => "starting",
        EngineState::Ready { waiting: true, .. } => "needs-input",
        EngineState::Ready {
            root_running: true, ..
        } => "running",
        EngineState::Ready { .. } | EngineState::Stopping => "idle",
        EngineState::RecoveryFailed => "error",
        EngineState::Stopped | EngineState::StopUnconfirmed => "exited",
    }
}

fn conversation_provider_kind(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::Claude => "claude-code",
        ProviderId::Codex => "codex",
        ProviderId::Dsh => "dsh",
        ProviderId::Antigravity => "antigravity",
    }
}

fn conversation_provider_title(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::Claude => "Claude Code",
        ProviderId::Codex => "Codex",
        ProviderId::Dsh => "DSH",
        ProviderId::Antigravity => "Antigravity",
    }
}

fn truncate_notification_text(text: &str, max_chars: usize) -> String {
    let clean: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = clean.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn saved_history_draft(
    root: &Path,
    card_id: &str,
    live: Option<&ConversationCard>,
) -> Option<ConversationUpdate> {
    let record = ConversationModeRecord::load(root, card_id).ok()?;
    record.switch_error()?;
    record.draft.map(|saved| {
        ConversationUpdate::Draft(
            live.map(|card| &card.draft)
                .filter(|draft| saved.is_older_than(draft))
                .cloned()
                .unwrap_or(saved),
        )
    })
}

fn fake_conversation_history_path(root: &Path, card_id: &str) -> PathBuf {
    conversation_mode_path(root, card_id).with_extension("fake.jsonl")
}

fn conversation_transcript(
    connection: &Connection,
    card_id: &str,
    environment: Option<&std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>>,
) -> Option<(String, Option<PathBuf>)> {
    let binding = sessions::claude_binding(connection, card_id)
        .ok()
        .flatten()?;
    let stored = sessions::get_session(connection, card_id).ok().flatten()?;
    let cwd = Path::new(&stored.cwd);
    let default_environment = Default::default();
    let path =
        claude_projects_for(cwd, environment.unwrap_or(&default_environment)).and_then(|root| {
            provider_catalog::resume_transcript(&root, cwd, &binding.provider_session_id)
        });
    Some((binding.provider_session_id, path))
}

pub(crate) fn dsh_history_root(
    environment: Option<&std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>>,
) -> Option<PathBuf> {
    let Some(environment) = environment else {
        return dsh_catalog::default_session_root();
    };
    let setting = |key| {
        get_var(environment, key)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    setting("DSH_TUI_SESSION_ROOT").or_else(|| {
        setting("DSH_HOME")
            .or_else(|| {
                let home = setting("HOME");
                #[cfg(windows)]
                let home = home.or_else(|| setting("USERPROFILE"));
                home.map(|home| home.join(".dsh"))
            })
            .map(|home| home.join("sessions"))
    })
}

fn saved_dsh_replay(
    connection: &Connection,
    data_root: &Path,
    session_root: Option<&Path>,
    stored: &StoredSession,
) -> Result<Arc<ReplaySource>, HistoryGapKind> {
    let unavailable = |_| HistoryGapKind::UnreadableTranscript;
    let binding = sessions::dsh_binding(connection, &stored.id).map_err(unavailable)?;
    let record = ConversationModeRecord::load(data_root, &stored.id)
        .map_err(|_| HistoryGapKind::UnreadableTranscript)?;
    let saved = binding
        .as_ref()
        .map(|binding| binding.provider_session_id.as_str())
        .filter(|id| !id.trim().is_empty())
        .or(record.identity.as_deref());
    Ok(ReplaySource::dsh(
        session_root,
        Path::new(&stored.cwd),
        saved,
    ))
}

pub(crate) fn read_only_replay(
    connection: &Connection,
    data_root: &Path,
    session_root: Option<&Path>,
    reads: &mut ReplayReads,
    card: &str,
    request: ReplayRequest,
) -> Result<bool, HistoryGapKind> {
    let stored = sessions::get_session(connection, card)
        .map_err(|_| HistoryGapKind::UnreadableTranscript)?
        .ok_or(HistoryGapKind::MissingTranscript)?;
    if stored.kind != "dsh" {
        return Ok(false);
    }
    let mut failure = None;
    reads
        .read(card, request, || {
            match saved_dsh_replay(connection, data_root, session_root, &stored) {
                Ok(source) => Some((source, Vec::new(), None)),
                Err(gap) => {
                    failure = Some(gap);
                    None
                }
            }
        })
        .map_err(|gap| failure.unwrap_or(gap))?;
    Ok(true)
}

pub(crate) fn read_only_conversation_history(
    connection: &Connection,
    root: &Path,
    card_id: &str,
    from: Option<HistoryOffset>,
    through: Option<HistoryOffset>,
) -> Result<(HistoryPage, HistoryOffset)> {
    ensure!(
        sessions::get_session(connection, card_id)?.is_some(),
        "Conversation card was removed"
    );
    Ok(read_conversation_history(
        root,
        card_id,
        conversation_transcript(connection, card_id, None),
        conversation::provider::fixtures_enabled(),
        from,
        through,
        100,
        128 * 1024,
        from.is_none(),
    ))
}

fn read_conversation_history(
    root: &Path,
    card_id: &str,
    transcript: Option<(String, Option<PathBuf>)>,
    allow_fake_fallback: bool,
    from: Option<HistoryOffset>,
    through: Option<HistoryOffset>,
    max_items: usize,
    max_bytes: usize,
    latest: bool,
) -> (HistoryPage, HistoryOffset) {
    use crate::conversation::history::{
        ConversationHistory, HistoryGap, HistoryGapKind, gap_for_io,
    };
    let start = from.unwrap_or_default();
    let missing = |kind| {
        let end = through.unwrap_or(start);
        (HistoryPage::unavailable(start, end, kind), end)
    };
    let path = match transcript {
        Some((_, Some(path))) => path,
        Some((_, None)) => return missing(HistoryGapKind::MissingTranscript),
        None if allow_fake_fallback => fake_conversation_history_path(root, card_id),
        None => return missing(HistoryGapKind::MissingTranscript),
    };
    let history = ClaudeHistory::new(&path);
    let tail = match history.tail_offset() {
        Ok(tail) => tail,
        Err(error)
            if allow_fake_fallback
                && error.kind() == std::io::ErrorKind::NotFound
                && path == fake_conversation_history_path(root, card_id) =>
        {
            return (
                HistoryPage {
                    items: vec![],
                    next_offset: start,
                    gaps: vec![],
                },
                start,
            );
        }
        Err(error) => return missing(gap_for_io(&error)),
    };
    let end = through.unwrap_or(tail);
    let (start, keep_tail) = if latest && from.is_none() {
        (history.recent_start(end), true)
    } else {
        (start, false)
    };
    let mut page = history.read_range(start, end, if keep_tail { 5000 } else { max_items });
    if keep_tail && page.items.len() > max_items {
        page.items.drain(..page.items.len() - max_items);
    }
    // Include an item only if it fits the response budget. A large single
    // item gets a gap so following pages can still make progress.
    let max_bytes = max_bytes.min(768 * 1024);
    let mut retained = Vec::new();
    let mut available = max_bytes;
    let mut items = std::mem::take(&mut page.items);
    if keep_tail {
        items.reverse();
    }
    for item in items {
        let size = serde_json::to_vec(&item).map_or(usize::MAX, |bytes| bytes.len());
        if size > max_bytes {
            page.gaps.push(HistoryGap {
                start: item.offset,
                end: item.offset,
                kind: HistoryGapKind::OversizedRecord,
            });
            continue;
        }
        if size > available {
            if !keep_tail {
                page.next_offset = item.offset;
            }
            break;
        }
        retained.push(item);
        available -= size;
    }
    if keep_tail {
        retained.reverse();
    }
    page.items = retained;
    (page, end)
}

#[cfg(feature = "conversation-fake")]
fn record_demo_history(
    path: &Path,
    envelope: &conversation::EventEnvelope,
    response: Option<Value>,
) -> Result<()> {
    use conversation::{ConversationEvent, MessageRole};
    use std::io::Write;
    let row = match &envelope.event {
        ConversationEvent::MessageDone {
            item_id,
            role,
            text,
            ..
        } => {
            let role = match role {
                MessageRole::User => "user",
                MessageRole::Assistant => "assistant",
                _ => return Ok(()),
            };
            json!({ "type": role, "uuid": item_id, "message": { "content": text } })
        }
        ConversationEvent::ToolStarted {
            tool_id,
            name,
            input,
            ..
        } => json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": tool_id, "name": name, "input": input }] },
        }),
        ConversationEvent::ToolEnded {
            tool_id,
            status,
            output,
        } => json!({
            "type": "user", "message": { "content": [{ "type": "tool_result", "tool_use_id": tool_id, "status": status, "content": output }] },
        }),
        ConversationEvent::RequestResolved { .. } if response.is_some() => response.unwrap(),
        ConversationEvent::BackgroundTaskEnded { task_id, status } => json!({
            "type": "user", "message": { "content": [{ "type": "tool_result",
                "tool_use_id": task_id, "status": status }] },
        }),
        _ => return Ok(()),
    };
    let mut record = serde_json::to_vec(&row)?;
    record.push(b'\n');
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(&record)?;
    Ok(())
}

#[cfg(feature = "conversation-fake")]
fn demo_reply(
    meta: &conversation::EventMeta,
    turn: &str,
    text: String,
) -> Vec<conversation::EventEnvelope> {
    use conversation::{ConversationEvent, MessageRole, TurnEndReason};
    let item_id = format!("{}-{turn}-assistant", meta.generation);
    [
        ConversationEvent::MessageDone {
            turn_id: turn.into(),
            item_id: format!("{}-{turn}-user", meta.generation),
            role: MessageRole::User,
            text,
        },
        ConversationEvent::MessageDelta {
            turn_id: turn.into(),
            item_id: item_id.clone(),
            text: "已收到消息。".into(),
        },
        ConversationEvent::MessageDelta {
            turn_id: turn.into(),
            item_id: item_id.clone(),
            text: "这是本地会话演示。".into(),
        },
        ConversationEvent::MessageDone {
            turn_id: turn.into(),
            item_id,
            role: MessageRole::Assistant,
            text: "已收到消息。这是本地会话演示。".into(),
        },
        ConversationEvent::TurnEnded {
            detail: None,
            turn_id: turn.into(),
            reason: TurnEndReason::Completed,
        },
    ]
    .into_iter()
    .enumerate()
    .map(|(index, event)| {
        let mut meta = meta.clone();
        meta.sequence += index as u64 + 1;
        conversation::EventEnvelope { meta, event }
    })
    .collect()
}

#[cfg(feature = "conversation-fake")]
fn demo_events(
    profile: Option<conversation::provider::ProviderProfile>,
) -> Vec<conversation::ConversationEvent> {
    use conversation::{
        ApprovalOption, ApprovalOptionKind, ConversationEvent, MessageRole, Question,
        QuestionOption, ToolStatus,
    };
    let turn_id = "demo".to_owned();
    let choice = |id: &str, label: &str| QuestionOption {
        description: None,
        id: id.into(),
        label: label.into(),
    };
    let options: &[(&str, &str, ApprovalOptionKind)] = match profile.map(|profile| profile.id()) {
        Some(conversation::ProviderId::Codex) => &[
            ("accept", "仅允许这一次", ApprovalOptionKind::Allow),
            (
                "acceptForSession",
                "本次会话内允许",
                ApprovalOptionKind::Allow,
            ),
            ("decline", "拒绝", ApprovalOptionKind::Deny),
            ("cancel", "拒绝并结束回合", ApprovalOptionKind::Cancel),
        ],
        Some(conversation::ProviderId::Antigravity) => &[
            ("once", "仅允许这一次", ApprovalOptionKind::Allow),
            ("always", "始终允许", ApprovalOptionKind::Allow),
            ("reject", "拒绝这一次", ApprovalOptionKind::Deny),
        ],
        _ => &[
            ("once", "仅允许这一次", ApprovalOptionKind::Allow),
            ("session", "本次会话内允许", ApprovalOptionKind::Allow),
            ("resource", "允许读取这一目录", ApprovalOptionKind::Allow),
            ("deny", "拒绝", ApprovalOptionKind::Deny),
            ("cancel", "取消", ApprovalOptionKind::Cancel),
        ],
    };
    let mut events = vec![
        ConversationEvent::MessageDone {
            turn_id: turn_id.clone(),
            item_id: "demo-user".into(),
            role: MessageRole::User,
            text: "整理这周的记录，保留原文件。".into(),
        },
        ConversationEvent::MessageDelta {
            turn_id: turn_id.clone(),
            item_id: "demo-assistant".into(),
            text: "我会先查看这周的记录，".into(),
        },
        ConversationEvent::ToolStarted {
            activity: None,
            tool_id: "demo-reader".into(),
            item_id: "demo-tool".into(),
            name: "查看目录".into(),
            input: json!({ "path": "项目资料/会议记录/本周" }),
        },
        ConversationEvent::MessageDelta {
            turn_id: turn_id.clone(),
            item_id: "demo-assistant".into(),
            text: "再确认报告范围。".into(),
        },
        ConversationEvent::ToolEnded {
            tool_id: "demo-reader".into(),
            status: ToolStatus::Succeeded,
            output: Some(json!("找到 3 条记录")),
        },
        ConversationEvent::MessageDone {
            turn_id,
            item_id: "demo-assistant".into(),
            role: MessageRole::Assistant,
            text: "我会先查看这周的记录，再确认报告范围。\n\n原文件会**完整保留**。".into(),
        },
        ConversationEvent::ApprovalRequested {
            tool_id: None,
            request_id: "demo-approval".into(),
            tool: "读取会议记录".into(),
            input: json!({"路径": "项目资料/会议记录/本周/第一轮评审和后续事项/完整会议记录.md"}),
            options: options
                .iter()
                .map(|&(id, label, kind)| ApprovalOption {
                    id: id.into(),
                    label: label.into(),
                    kind,
                })
                .collect(),
            supports_updated_input: profile.is_none_or(|p| p.approval_input_edit),
        },
        ConversationEvent::QuestionRequested {
            tool_id: None,
            request_id: "demo-question".into(),
            cancel_supported: profile.is_none_or(|p| p.native_question_cancel),
            questions: vec![
                Question {
                    header: None,
                    id: "scope".into(),
                    prompt: "报告写给谁？".into(),
                    multiple: false,
                    required: true,
                    allow_free_text: true,
                    options: vec![choice("team", "项目组"), choice("owner", "项目负责人")],
                },
                Question {
                    header: None,
                    id: "sections".into(),
                    prompt: "希望保留哪些部分？".into(),
                    multiple: true,
                    required: true,
                    allow_free_text: false,
                    options: vec![choice("decision", "关键决定"), choice("todo", "后续事项")],
                },
            ],
        },
    ];
    if profile.is_some_and(|profile| profile.id() == conversation::ProviderId::Codex) {
        events.push(ConversationEvent::QuestionRequested {
            tool_id: None,
            request_id: "demo-form".into(),
            cancel_supported: true,
            questions: vec![Question {
                header: None,
                id: "note".into(),
                prompt: "需要补充哪些验收说明？".into(),
                options: vec![],
                multiple: false,
                required: true,
                allow_free_text: true,
            }],
        });
    }
    events
}

/// Serialized database-side owner, used on the runtime thread, never the UI thread.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HandoffSource {
    source_session_id: String,
    source_title: String,
    source_used_tokens: Option<u64>,
    source_context_percent: Option<f64>,
}

pub(crate) struct ClaudePermissionState {
    pub(crate) unwritten: bool,
    pub(crate) overrides: Option<crate::claude_request_gateway::PermissionOverrides>,
}

pub struct ShellOwner {
    pub(crate) data_root: Option<PathBuf>,
    conversation_modes: HashSet<String>,
    // Only a live shell promotion may treat its own shell runs as pre-launch.
    // Never infer this from the saved view after a restart.
    pending_conversation_starts: HashSet<String>,
    fresh_conversation_starts: HashSet<String>,
    conversation_cards: HashMap<String, ConversationCard>,
    pending_account_reconnects: HashMap<String, PathBuf>,
    retired_workers: Vec<(String, conversation::WorkerJoin)>,
    /// Live events survive a conversation-to-terminal handoff so the history
    /// surface can still show the messages that have not reached a provider
    /// transcript yet.
    asides: HashMap<String, HashMap<String, continuations::Aside>>,
    conversation_timelines: HashMap<String, Timeline>,
    conversation_replay: ReplayReads,
    mode_switches: HashMap<String, ModeSwitch>,
    agent_view_change: Option<agent_view::Change>,
    ag_folder: Option<antigravity_switch::FolderDecision>,
    starting_agent_terminals: HashMap<String, agent_view::TerminalStart>,
    codex_terminals: HashMap<String, conversation::codex::Terminal>,
    launching_codex: Option<CodexTransfer>,
    launching_dsh: Option<restore::Baseline>,
    launching_ag: Option<AgTransfer>,
    antigravity_reconnect_permission: Option<String>,
    launching_claude: Option<agent_view::ClaudeTransfer>,
    prepared_dsh_relaunch: Option<DshLaunch>,
    switch_approvals: HashMap<String, SwitchApproval>,
    control_switches: HashMap<String, conversation::composer::control::ControlSwitch>,
    switch_blocked: HashSet<String>,
    switch_terminal_backfill: Option<crate::transcript_backfill::TerminalBackfill>,
    switch_terminal_authority: Option<(String, Option<String>)>,
    parked_conversation_deliveries: HashMap<String, VecDeque<ConversationDelivery>>,
    #[cfg(feature = "conversation-fake")]
    switch_test_adapter: Option<conversation::fake::FakeAdapter>,
    #[cfg(feature = "conversation-fake")]
    conversation_inspect_adapter: Option<conversation::fake::FakeAdapter>,
    #[cfg(feature = "conversation-fake")]
    test_shell_identity: Option<String>,
    #[cfg(test)]
    restore_test_plan: Option<conversation::launch::ConversationLaunchPlan>,
    pub(crate) restore_verification_v1: bool,
    pub(crate) composer_v1: bool,
    conversation_fixtures: bool,
    shells: HashMap<String, RunningShell>,
    catalog_exit_retries: HashMap<String, CatalogExit>,
    summaries: HashMap<String, Summary>,
    send: mpsc::Sender<WorkerEvent>,
    receive: mpsc::Receiver<WorkerEvent>,
    pending: Vec<OwnerEvent>,
    connection: Connection,
    // Field order closes SQLite before releasing its lease.
    _lease: DatabaseOwner,
    generation: String,
    next_id: Box<dyn FnMut() -> String>,
    hook_server: Option<ProviderHookServer>,
    codex_titles: codex_title::Reader,
    codex_hud: codex_events::HudReader,
    footer_usage: crate::subscription_footer::Cache,
    pub(crate) prepared_memory: Option<crate::project_memory::Grant>,
    pub(crate) memory_hint: Option<(usize, usize)>,
    run_control: Option<RunControl>,
    control_bin: Option<PathBuf>,
    closing: bool,
    egress: EgressMonitor,
    blocked_gateway_families: Arc<AtomicU8>,
    pub(crate) subscriptions: Option<Arc<SubscriptionService>>,
    egress_membership_changed: bool,
    pub(crate) provider_environment:
        Option<std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>>,
    pub(crate) antigravity_home: Option<PathBuf>,
    pub(crate) dsh_session_root: Option<PathBuf>,
    pub(crate) fork_worktree_root: Option<PathBuf>,
    pub(crate) fork_setup: Option<Box<dyn Fn(&Path) -> Result<()> + Send>>,
    codex_forks: CodexForks,
    next_input_expiry: Option<Instant>,
    next_context_reminder_poll: Instant,
    context_cards_changed: bool,
    handoff_sources: HashMap<String, HandoffSource>,
    pub(crate) handoff_previews: HandoffPreviews,
    pub(crate) handoff_operations: HashMap<String, HandoffOperation>,
}

const HANDOFF_PREVIEW_TTL: Duration = Duration::from_secs(600);
const HANDOFF_PREVIEW_COUNT: usize = 24;
const HANDOFF_PREVIEW_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HandoffPreviewKey {
    pub session_id: String,
    pub target_kind: Option<String>,
    pub supplement: Option<String>,
    pub content_mode: HandoffContentMode,
    pub locale: sessions::InterfaceLocale,
}

impl HandoffPreviewKey {
    pub fn new(
        session_id: &str,
        target_kind: Option<&str>,
        supplement: Option<&str>,
        content_mode: HandoffContentMode,
        data_root: &Path,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            target_kind: target_kind.map(|kind| kind.trim().to_ascii_lowercase()),
            supplement: supplement
                .map(crate::handoff::canonical_text)
                .filter(|text| !text.trim().is_empty()),
            content_mode,
            locale: sessions::current_interface_locale(sessions::read_locale_preference(data_root)),
        }
    }
}

struct HandoffPreview {
    brief: HandoffBrief,
    key: HandoffPreviewKey,
    created_at: Instant,
    bytes: usize,
}

#[derive(Default)]
pub(crate) struct HandoffPreviews {
    entries: VecDeque<HandoffPreview>,
    removed: VecDeque<(String, &'static str)>,
    bytes: usize,
}

impl HandoffPreviews {
    fn remove(&mut self, index: usize, reason: &'static str) {
        let old = self.entries.remove(index).expect("preview index was found");
        self.bytes -= old.bytes;
        if let Some(id) = old.brief.brief_id {
            self.removed.push_back((id, reason));
            if self.removed.len() > HANDOFF_PREVIEW_COUNT * 2 {
                self.removed.pop_front();
            }
        }
    }

    fn expire(&mut self, now: Instant) {
        for index in (0..self.entries.len()).rev() {
            if now.saturating_duration_since(self.entries[index].created_at) >= HANDOFF_PREVIEW_TTL
            {
                self.remove(index, "preview-expired");
            }
        }
    }

    pub fn by_key(&mut self, key: &HandoffPreviewKey, now: Instant) -> Option<HandoffBrief> {
        self.expire(now);
        let index = self.entries.iter().position(|entry| &entry.key == key)?;
        let entry = self.entries.remove(index)?;
        let brief = entry.brief.clone();
        self.entries.push_back(entry);
        Some(brief)
    }

    pub fn by_id(
        &mut self,
        id: &str,
        key: &HandoffPreviewKey,
        now: Instant,
    ) -> std::result::Result<HandoffBrief, &'static str> {
        self.expire(now);
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.brief.brief_id.as_deref() == Some(id))
        {
            if &self.entries[index].key != key {
                return Err("preview-inputs-changed");
            }
            let entry = self.entries.remove(index).expect("preview index was found");
            let brief = entry.brief.clone();
            self.entries.push_back(entry);
            return Ok(brief);
        }
        Err(self
            .removed
            .iter()
            .find_map(|(removed, reason)| (removed == id).then_some(*reason))
            .unwrap_or("preview-not-found"))
    }

    pub fn insert(
        &mut self,
        key: HandoffPreviewKey,
        mut brief: HandoffBrief,
        now: Instant,
    ) -> HandoffBrief {
        if let Some(existing) = self.by_key(&key, now) {
            return existing;
        }
        brief.brief_id = None;
        let id = Uuid::new_v4().to_string();
        let bytes = crate::host::handoff_brief_value(&key.session_id, &brief)
            .to_string()
            .len()
            + key.supplement.as_ref().map_or(0, String::len)
            + key.session_id.len()
            + key.target_kind.as_ref().map_or(0, String::len)
            + brief
                .recent_tools
                .iter()
                .map(|tool| tool.tool_name.len() + tool.target.as_ref().map_or(0, String::len))
                .sum::<usize>()
            + id.len();
        if bytes > HANDOFF_PREVIEW_BYTES {
            return brief;
        }
        while self.entries.len() >= HANDOFF_PREVIEW_COUNT
            || self.bytes + bytes > HANDOFF_PREVIEW_BYTES
        {
            self.remove(0, "preview-evicted");
        }
        brief.brief_id = Some(id);
        self.entries.push_back(HandoffPreview {
            brief: brief.clone(),
            key,
            created_at: now,
            bytes,
        });
        self.bytes += bytes;
        brief
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum HandoffPhase {
    Drafted,
    Previewed,
    CardCreated,
    Delivering,
    Delivered,
    NotSent,
    Uncertain,
    Failed,
}

pub(crate) struct HandoffOperation {
    pub request_hash: String,
    pub brief_id: Option<String>,
    pub phase: HandoffPhase,
    pub target_session_id: Option<String>,
    pub created_at: Instant,
}

pub(crate) const HANDOFF_FORK_KEY_PREFIX: &str = "handoff:";
pub(crate) const HANDOFF_FORK_COMMAND: &str = "hierarchy.fork-session.handoff";

#[derive(Clone)]
pub(crate) struct HandoffSnapshot {
    pub(crate) key: HandoffPreviewKey,
    pub(crate) title: String,
    pub(crate) cwd: String,
    pub(crate) context_guard: SessionHandoffState,
    pub(crate) secrets: Vec<String>,
    pub(crate) provider_session_id: Option<String>,
    pub(crate) transcript_path: Option<PathBuf>,
    pub(crate) source_busy: bool,
    pub(crate) capabilities: HandoffCapabilities,
}

#[derive(Default)]
struct HandoffGit {
    root: PathBuf,
    files: Vec<String>,
    branch: Option<String>,
    renames: usize,
}

fn handoff_git(cwd: &Path) -> Result<HandoffGit> {
    let output = git_repo::git_command(cwd)?
        .args(["rev-parse", "--show-toplevel"])
        .output()?;
    ensure!(output.status.success(), "Git worktree is unavailable");
    let root =
        PathBuf::from(String::from_utf8_lossy(&output.stdout).trim_end_matches(['\n', '\r']));
    let status = git_repo::git_command(cwd)?
        .args([
            "-c",
            "core.fsmonitor=false",
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--untracked-files=all",
        ])
        .output()?;
    ensure!(status.status.success(), "Git status is unavailable");
    let mut snapshot = HandoffGit {
        root,
        ..Default::default()
    };
    let mut rows = status.stdout.split(|byte| *byte == 0);
    while let Some(row) = rows.next() {
        let fields = match row.first() {
            Some(b'1') => 9,
            Some(b'2') => 10,
            Some(b'u') => 11,
            Some(b'?') => 2,
            _ => {
                if let Some(branch) = row.strip_prefix(b"# branch.head ")
                    && branch != b"(detached)"
                {
                    snapshot.branch = Some(String::from_utf8_lossy(branch).into_owned());
                }
                continue;
            }
        };
        if let Some(path) = row.splitn(fields, |byte| *byte == b' ').nth(fields - 1) {
            let path = snapshot.root.join(String::from_utf8_lossy(path).as_ref());
            snapshot.files.push(rescue::display_path(cwd, &path));
        }
        if row[0] == b'2'
            && let Some(path) = rows.next()
        {
            snapshot.renames += usize::from(
                row.split(|byte| *byte == b' ')
                    .nth(8)
                    .is_some_and(|score| score.starts_with(b"R")),
            );
            let path = snapshot.root.join(String::from_utf8_lossy(path).as_ref());
            snapshot.files.push(rescue::display_path(cwd, &path));
        }
    }
    Ok(snapshot)
}

pub(crate) fn build_handoff_from_snapshot(snapshot: HandoffSnapshot) -> HandoffBrief {
    let (send, receive) = mpsc::channel();
    let cwd = PathBuf::from(&snapshot.cwd);
    let worker = std::thread::Builder::new()
        .name("context-handoff-git".into())
        .spawn(move || {
            let _ = send.send(handoff_git(&cwd));
        });
    let (git, timed_out, unavailable) = if worker.is_ok() {
        match receive.recv_timeout(Duration::from_millis(400)) {
            Ok(Ok(git)) => (git, false, false),
            Err(mpsc::RecvTimeoutError::Timeout) => (HandoffGit::default(), true, false),
            _ => (HandoffGit::default(), false, true),
        }
    } else {
        (HandoffGit::default(), false, true)
    };
    let options = HandoffOptions {
        source_session_id: Some(&snapshot.key.session_id),
        target_kind: snapshot.key.target_kind.as_deref(),
        supplement: snapshot.key.supplement.as_deref(),
        provider_session_id: snapshot.provider_session_id.as_deref(),
        transcript_path: snapshot.transcript_path.as_deref(),
        branch: git.branch.as_deref(),
        source_busy: snapshot.source_busy,
        git_snapshot_timed_out: timed_out,
        git_unavailable: unavailable,
        worktree_root: (!git.root.as_os_str().is_empty()).then_some(git.root.as_path()),
        git_rename_count: git.renames,
        content_mode: snapshot.key.content_mode,
    };
    let mut brief = snapshot.context_guard.build_handoff_with_options(
        Some(&snapshot.title),
        Some(&snapshot.cwd),
        snapshot.key.locale,
        &git.files,
        &[],
        &snapshot.secrets,
        &options,
    );
    brief.capabilities.native_resume_reason = snapshot.capabilities.native_resume_reason;
    brief
}

fn source_busy_for_state(
    work_status: Option<&str>,
    session_ended: bool,
    active_tool: bool,
    task_status: TaskStatus,
) -> bool {
    if session_ended {
        return false;
    }
    match work_status {
        Some("starting") => true,
        Some("running") => active_tool || task_status == TaskStatus::Running,
        _ => false,
    }
}

fn antigravity_transcript_candidate(
    root: &Path,
    identity: &str,
    explicit: Option<&Path>,
) -> Option<PathBuf> {
    let relative = crate::antigravity_catalog::transcript_path(identity)?;
    let root = root.canonicalize().ok()?;
    let candidate = explicit
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root.join(&relative));
    if candidate.exists() {
        let canonical = candidate.canonicalize().ok()?;
        canonical.starts_with(&root).then_some(canonical)
    } else {
        let allowed = root.join(relative);
        candidate.starts_with(allowed.parent()?).then_some(candidate)
    }
}

struct CatalogExit {
    run: String,
    pid: u32,
    status: matou_native_core::pty::ProcessExit,
    time: i64,
}

pub(crate) const CATALOG_EXIT_NOT_SAVED: &str =
    "The process exited, but its exit record could not be saved";

impl CatalogExit {
    fn persist(&self, db: &mut Connection) -> Result<DomainCommit> {
        sessions::finish_run(
            db,
            &command(
                format!("runtime-exit-{}", self.run),
                "session.run-exit",
                format!("exit:{}:{}", self.run, self.pid),
            ),
            &self.run,
            i64::from(self.status.exit_code),
            self.status.signal.map(i64::from),
            self.time,
            self.time,
        )
        .map_err(|error| anyhow::anyhow!("{CATALOG_EXIT_NOT_SAVED}: {error:#}"))
    }
}

fn parse_handoff_profile(kind: &str) -> Result<LaunchProfile> {
    match kind.trim().to_ascii_lowercase().as_str() {
        "claude-code" => Ok(LaunchProfile::ClaudeCode),
        "codex" => Ok(LaunchProfile::Codex),
        "antigravity" => Ok(LaunchProfile::Antigravity),
        "dsh" => Ok(LaunchProfile::Dsh),
        _ => anyhow::bail!("Unsupported handoff target agent"),
    }
}

// Only the permission setting crosses providers. Model, credentials and
// conversation identity belong to the target's own launch configuration.
fn handoff_permission(
    source: LaunchProfile,
    target: LaunchProfile,
    mode: &str,
) -> Option<&'static str> {
    use LaunchProfile::{Antigravity, ClaudeCode, Codex, Dsh, Shell};
    if matches!(source, Dsh | Shell) || matches!(target, Dsh | Shell) {
        return None;
    }
    let mode = crate::host::normalize_provider_permission(source, mode)?;
    if source == target {
        return Some(mode);
    }
    // Columns: Claude Code, Codex, Antigravity. The highest modes differ in
    // sandbox scope, but intentionally map to the highest target mode.
    let (claude, codex, agy) = match mode {
        "bypassPermissions" | "fullAccess" | "turbo" => ("bypassPermissions", "fullAccess", "turbo"),
        "plan" | "readOnly" | "dontAsk" => ("plan", "readOnly", "plan"),
        "auto" | "approveForMe" => ("acceptEdits", "approveForMe", "auto"),
        "acceptEdits" | "askForApproval" => ("acceptEdits", "askForApproval", "acceptEdits"),
        "manual" | "ask" | "default" => ("manual", "readOnly", "ask"),
        _ => return None,
    };
    match target {
        ClaudeCode => Some(claude),
        Codex => Some(codex),
        Antigravity => Some(agy),
        Dsh | Shell => None,
    }
}

#[derive(PartialEq, Eq)]
enum EgressUpdate {
    Sample,
    Rule,
    Protection,
}

impl ShellOwner {
    /// Startup has already selected writable mode and migrated the database.
    /// Reconcile runs belonging to the previous process before launching new PTYs.
    pub fn new(
        connection: Connection,
        lease: DatabaseOwner,
        next_id: impl FnMut() -> String + 'static,
    ) -> Result<Self> {
        let generation = connection.query_row(
            "SELECT value FROM _runtime_meta WHERE key='runtime_generation'",
            [],
            |row| row.get::<_, String>(0),
        )?;
        let (egress_rule, protection_enabled) = egress_probe::load_settings(&connection)?;
        let (send, receive) = mpsc::channel();
        let mut owner = Self {
            data_root: None,
            conversation_modes: HashSet::new(),
            pending_conversation_starts: HashSet::new(),
            fresh_conversation_starts: HashSet::new(),
            conversation_cards: HashMap::new(),
            pending_account_reconnects: HashMap::new(),
            retired_workers: Vec::new(),
            asides: HashMap::new(),
            conversation_timelines: HashMap::new(),
            conversation_replay: ReplayReads::default(),
            mode_switches: HashMap::new(),
            agent_view_change: None,
            ag_folder: None,
            starting_agent_terminals: HashMap::new(),
            codex_terminals: HashMap::new(),
            launching_codex: None,
            launching_dsh: None,
            launching_ag: None,
            antigravity_reconnect_permission: None,
            launching_claude: None,
            prepared_dsh_relaunch: None,
            switch_approvals: HashMap::new(),
            control_switches: HashMap::new(),
            switch_blocked: HashSet::new(),
            switch_terminal_backfill: None,
            switch_terminal_authority: None,
            parked_conversation_deliveries: HashMap::new(),
            #[cfg(feature = "conversation-fake")]
            switch_test_adapter: None,
            #[cfg(feature = "conversation-fake")]
            conversation_inspect_adapter: None,
            #[cfg(feature = "conversation-fake")]
            test_shell_identity: None,
            #[cfg(test)]
            restore_test_plan: None,
            restore_verification_v1: false,
            composer_v1: false,
            conversation_fixtures: conversation::provider::fixtures_enabled(),
            shells: HashMap::new(),
            catalog_exit_retries: HashMap::new(),
            summaries: HashMap::new(),
            send,
            receive,
            pending: Vec::new(),
            connection,
            _lease: lease,
            generation,
            next_id: Box::new(next_id),
            hook_server: None,
            codex_titles: codex_title::Reader::default(),
            codex_hud: codex_events::HudReader::default(),
            footer_usage: Default::default(),
            prepared_memory: None,
            memory_hint: None,
            run_control: None,
            control_bin: None,
            closing: false,
            egress: EgressMonitor::new(egress_rule, protection_enabled),
            blocked_gateway_families: Arc::default(),
            subscriptions: None,
            egress_membership_changed: false,
            provider_environment: None,
            antigravity_home: None,
            dsh_session_root: None,
            fork_worktree_root: None,
            fork_setup: None,
            codex_forks: CodexForks::default(),
            next_input_expiry: None,
            next_context_reminder_poll: Instant::now(),
            context_cards_changed: false,
            handoff_sources: HashMap::new(),
            handoff_previews: HandoffPreviews::default(),
            handoff_operations: HashMap::new(),
        };
        let runs = {
            let mut query = owner.connection.prepare("SELECT id FROM session_runs WHERE status IN ('starting','running') AND runtime_generation <> ? ORDER BY started_at")?;
            query
                .query_map([&owner.generation], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for run_id in runs {
            let time = now();
            let commit = sessions::interrupt_run(
                &mut owner.connection,
                &command(
                    format!("runtime-recovery-interrupt-{run_id}"),
                    "session.run-interrupt",
                    format!("interrupt:{run_id}"),
                ),
                &run_id,
                time,
                time,
            )?;
            owner.pending.push(OwnerEvent::Domain(commit));
        }
        for session_id in sessions::unfinished_claude_forks(&owner.connection)? {
            owner.fail_claude_fork(
                &session_id,
                "Runtime exited before the fork identity was confirmed",
            )?;
        }
        Ok(owner)
    }

    pub(crate) fn is_conversation_mode(&self, root: &Path, card_id: &str) -> Result<bool> {
        Ok(
            ConversationModeRecord::load(root, card_id)?.conversation_mode
                == ConversationMode::Conversation,
        )
    }

    pub(crate) fn has_switched_to_conversation(&self, card_id: &str) -> bool {
        self.conversation_modes.contains(card_id)
    }

    pub(crate) fn conversation_draft_stamp(&self, card_id: &str) -> Option<(&str, u64)> {
        self.conversation_cards
            .get(card_id)
            .map(|card| (card.draft.generation.as_str(), card.draft.version))
    }

    fn conversation_transcript(&self, card_id: &str) -> Option<(String, Option<PathBuf>)> {
        conversation_transcript(
            &self.connection,
            card_id,
            self.provider_environment.as_ref(),
        )
    }

    pub(crate) fn conversation_history(
        &self,
        root: &Path,
        card_id: &str,
        from: Option<HistoryOffset>,
        through: Option<HistoryOffset>,
        max_items: usize,
        max_bytes: usize,
        latest: bool,
    ) -> (HistoryPage, HistoryOffset) {
        let page = read_conversation_history(
            root,
            card_id,
            self.conversation_transcript(card_id),
            self.conversation_fixtures,
            from,
            through,
            max_items,
            max_bytes,
            latest,
        );
        if page.0.items.is_empty()
            && let Some(timeline) = self.conversation_timelines.get(card_id)
            && !timeline.items().is_empty()
        {
            return timeline.history_page(from, through, max_items, latest);
        }
        page
    }

    pub(crate) fn projected_card_conversation_mode(
        &self,
        root: &Path,
        id: &str,
    ) -> (ConversationMode, bool) {
        if self.starting_agent_terminal(id) || self.has_shell_worker(id) {
            return (ConversationMode::Terminal, false);
        }
        let Ok(record) = ConversationModeRecord::load(root, id) else {
            return (ConversationMode::agent_launch_mode(root), false);
        };
        if self.conversation_modes.contains(id) {
            return (ConversationMode::Conversation, record.awaiting_agent_choice);
        }
        if record.reserving_terminal {
            return (ConversationMode::Terminal, false);
        }
        if record.conversation_mode == ConversationMode::Conversation {
            return (ConversationMode::Conversation, record.awaiting_agent_choice);
        }
        if !self.unified_agent_view()
            || record.manual_override
            || record.switching
            || record.switch_error().is_some()
        {
            return (record.conversation_mode, false);
        }
        let desired = ConversationMode::agent_launch_mode(root);
        if desired == ConversationMode::Conversation
            && (root
                .join(ConversationMode::AGENT_LAUNCH_PREFERENCE)
                .is_file()
                || self.fresh_sibling_session(id).unwrap_or(false))
        {
            (ConversationMode::Conversation, false)
        } else {
            (record.conversation_mode, false)
        }
    }

    fn active_resume_snapshot(&self, id: &str) -> Option<&str> {
        let card = self.conversation_cards.get(id)?;
        let binding = card.replay_binding.as_ref()?;
        if !self.conversation_modes.contains(id)
            || self.mode_switches.contains_key(id)
            || card.worker_failed
            || !binding.provider.uses_resume_snapshot()
            || binding.provider != card.spec.provider
            || card.spec.card_id != id
            || card.replay_expected.as_ref() != Some(&binding.session_id)
        {
            return None;
        }
        let verified_live = !card.gate.locked()
            && card.binding_recorded
            && card.worker_generation == binding.generation
            && card.identity.as_ref() == Some(&binding.session_id);
        let eager_local_preview = binding.generation == 0
            && card.ready_generation.is_none()
            && card.worker_generation == 0
            && card.gate.stopping.is_none()
            && !matches!(card.gate.status, Some(RestoreStatus::Blocked(_)))
            && card.resume_expected.as_ref() == Some(&binding.session_id);
        (verified_live || eager_local_preview).then_some(binding.snapshot.as_str())
    }

    fn read_replay(
        &mut self,
        root: &Path,
        card_id: &str,
        request: ReplayRequest,
    ) -> Result<bool, HistoryGapKind> {
        let stored = self
            .session(card_id)
            .map_err(|_| HistoryGapKind::UnreadableTranscript)?
            .ok_or(HistoryGapKind::MissingTranscript)?;
        if matches!(stored.kind.as_str(), "claude-code" | "antigravity") && matches!(request.scope, ReplayScope::Panel) {
            // The full transcript panel uses its own native offset cursors.
            return Ok(false);
        }
        if matches!(stored.kind.as_str(), "codex" | "claude-code" | "antigravity") {
            if self.active_resume_snapshot(card_id).is_none() {
                self.conversation_replay.remove(card_id);
                return if matches!(request.scope, ReplayScope::Timeline { .. }) {
                    Err(HistoryGapKind::InvalidCursor)
                } else {
                    Ok(false)
                };
            }
        } else if stored.kind != "dsh" {
            return Ok(false);
        }
        let active =
            self.conversation_modes.contains(card_id) && !self.mode_switches.contains_key(card_id);
        let card = self.conversation_cards.get(card_id).filter(|_| active);
        let session_root = (stored.kind == "dsh").then(|| self.resolved_dsh_session_root()).flatten();
        let timeline = self.conversation_timelines.get(card_id);
        let connection = &self.connection;
        let panel = matches!(request.scope, ReplayScope::Panel);
        let mut failure = None;
        self.conversation_replay
            .read(card_id, request, || {
                if let Some(card) = card
                    && let Some(binding) = &card.replay_binding
                    && let Some(source) = &card.replay_source
                {
                    let (live, gap) = if panel {
                        timeline.map_or((Vec::new(), None), |timeline| {
                            timeline.replay_rows(
                                card.replay_first_generation.unwrap_or(binding.generation),
                                binding.generation,
                            )
                        })
                    } else {
                        (Vec::new(), None)
                    };
                    return Some((source.clone(), live, gap));
                }
                if !panel || stored.kind != "dsh" {
                    return None;
                }
                match saved_dsh_replay(connection, root, session_root.as_deref(), &stored) {
                    Ok(source) => Some((source, Vec::new(), None)),
                    Err(gap) => {
                        failure = Some(gap);
                        None
                    }
                }
            })
            .map_err(|gap| failure.unwrap_or(gap))?;
        Ok(true)
    }

    fn record_conversation_updates(&mut self, card_id: &str, updates: &[ConversationUpdate]) {
        let timeline = self
            .conversation_timelines
            .entry(card_id.to_owned())
            .or_default();
        for update in updates {
            if let ConversationUpdate::Envelope(envelope) = update {
                timeline.apply(envelope.clone());
            }
        }
    }

    fn conversation_card(&mut self, root: &Path, card_id: &str) -> Result<&mut ConversationCard> {
        let shell_worker_present = self.has_shell_worker(card_id);
        self.conversation_card_with_record(root, card_id, None)
            .inspect_err(|error| {
                eprintln!(
                    "[conversation] card={card_id} build failed: kind={} shell_worker_present={shell_worker_present}",
                    conversation_failure_kind(error),
                );
            })
    }

    fn conversation_card_with_record(
        &mut self,
        root: &Path,
        card_id: &str,
        record_override: Option<&mut ConversationModeRecord>,
    ) -> Result<&mut ConversationCard> {
        self.open_conversation_card(root, card_id, record_override, false)
    }

    fn pending_session_permission(&self, card_id: &str) -> Result<Option<ProviderBinding>> {
        if let Some(binding) = self.codex_binding(card_id)?
            && !binding.metadata["codexPermissionPending"].is_null()
        { return Ok(Some(binding)); }
        self.pending_permission_binding(card_id)
    }

    fn open_conversation_card(
        &mut self, root: &Path, card_id: &str,
        mut record_override: Option<&mut ConversationModeRecord>, recheck_permission: bool,
    ) -> Result<&mut ConversationCard> {
        if !self.conversation_cards.contains_key(card_id) {
            ensure!(
                !self.has_shell_worker(card_id),
                "The terminal still owns the card"
            );
            let stored = self
                .session(card_id)?
                .context("Conversation card was removed")?;
            ensure!(
                stored.archived_at.is_none(),
                "Conversation card was removed"
            );
            let mut record = match record_override.as_deref() {
                Some(record) => record.clone(),
                None => ConversationModeRecord::load(root, card_id)?,
            };
            ensure!(
                !record.awaiting_agent_choice,
                "会话尚未选择 Agent，暂不启动后台进程。"
            );
            if self.conversation_fixtures {
                #[cfg(feature = "conversation-fake")]
                {
                    let slot = self.fourcard_slot(root, card_id)?;
                    let card = ConversationCard::fixture_at(
                        stored,
                        fake_conversation_history_path(root, card_id),
                        &record,
                        self.conversation_inspect_adapter.take(),
                        slot,
                    )?;
                    self.conversation_cards.insert(card_id.to_owned(), card);
                }
                #[cfg(not(feature = "conversation-fake"))]
                anyhow::bail!("Conversation fixtures are unavailable in this build");
            } else {
                let provider =
                    conversation::provider::ProviderProfile::for_card_kind(&stored.kind)?.id();
                let mut binding = self.environment_provider_binding(card_id, &stored.kind)?;
                // A legacy text client cannot validate a previously verified DSH binding.
                if provider == ProviderId::Dsh && !self.composer_v1
                    && binding.as_ref().is_some_and(|b| !b.metadata["restore_baseline"].is_null())
                {
                    return Err(anyhow::Error::msg(UNVERIFIED_RESTORE_MESSAGE));
                }
                if provider == ProviderId::Dsh && self.composer_v1 && self.restore_verification_v1
                    && record_override.is_none() && record.switch_error().is_none()
                    && let Some(saved) = binding.as_ref().filter(|b| b.restore_state == "failed")
                {
                    self.retry_dsh_startup_exit(card_id, &record, saved)?;
                    binding = self.dsh_binding(card_id)?;
                }
                // Inspect/Retry bypass SetMode. A lost binding or changed kind
                // must not make a previously used card look new, even after a
                // clean quit with no draft. Check before legacy empty-history
                // fallbacks, which deliberately discard the resume target.
                let legacy_unbound_card = self.unified_agent_view()
                    && record_override.is_none()
                    && !record.requires_verified_restore()
                    && !conversation_mode_path(root, card_id).exists()
                    && !self.connection.query_row(
                        "SELECT EXISTS(
                             SELECT 1 FROM provider_bindings
                              WHERE session_id = ?1
                                AND NOT (id = ?2 AND provider_session_id = ?3 AND validated_at IS NULL)
                         ) OR EXISTS(
                             SELECT 1 FROM domain_events
                              WHERE session_id = ?1
                                AND (
                                    event_type = 'session.restore-state-changed'
                                    OR (
                                        json_valid(payload_json)
                                        AND COALESCE(json_extract(payload_json, '$.providerSessionId'), '') <> ''
                                        AND json_extract(payload_json, '$.providerSessionId') NOT LIKE 'pending-%'
                                    )
                                )
                         )",
                        rusqlite::params![
                            card_id,
                            format!("pending:{card_id}"),
                            format!("pending-{card_id}"),
                        ],
                        |row| row.get::<_, bool>(0),
                    )?;
                let fresh_control = !record.requires_verified_restore()
                    && (self.fresh_sibling_session(card_id)? || legacy_unbound_card);
                // A create-session permission seed has no native identity, history
                // or permission receipt. Never treat a real binding this way.
                let options_only = fresh_control
                    && binding.as_ref().is_some_and(|b| {
                        !b.resumable
                            && b.id == format!("pending:{card_id}")
                            && b.provider_session_id == format!("pending-{card_id}")
                    });
                let sibling_settings = if options_only
                    && provider == ProviderId::Codex
                    && let Some(value) = binding.as_ref().and_then(|b| b.metadata.get("codexStart"))
                {
                    let settings = composer::read_sibling_settings(value)?;
                    binding = None;
                    Some(settings)
                } else {
                    None
                };
                let explicit_fresh = self.fresh_conversation_starts.contains(card_id);
                if explicit_fresh {
                    binding = None;
                }
                let needs_restore = self.composer_v1
                    && !explicit_fresh
                    && (binding.is_some() && !options_only
                        || record.requires_verified_restore()
                        || (!options_only
                            && !legacy_unbound_card
                            && record_override.is_none()
                            && self.connection.query_row(
                                "SELECT EXISTS(SELECT 1 FROM session_runs
                                               WHERE session_id=?1 AND (NOT ?2 OR profile IS NOT 'shell'))
                                     OR EXISTS(SELECT 1 FROM provider_bindings WHERE session_id=?1)",
                                rusqlite::params![card_id, self.pending_conversation_starts.contains(card_id)],
                                |row| row.get::<_, bool>(0),
                            )?));
                if provider == ProviderId::Antigravity
                    && binding.as_ref().is_some_and(|b| self.acp_requires_verification(b))
                {
                    return Err(anyhow::Error::msg(UNVERIFIED_RESTORE_MESSAGE));
                }
                let permission_pending = binding.as_ref().is_some_and(|b| match provider {
                    ProviderId::Codex => !b.metadata["codexPermissionPending"].is_null(),
                    ProviderId::Claude => !b.metadata["claudePermissionPending"].is_null(),
                    ProviderId::Antigravity => !b.metadata["acpPermissionPending"].is_null(),
                    ProviderId::Dsh => !b.metadata["dshPermissionPending"].is_null(),
                });
                if permission_pending && (!needs_restore || !recheck_permission || record_override.is_some()) {
                    return Err(anyhow::Error::msg(restore_gate::PERMISSION_PENDING));
                }
                let (baseline, legacy_adopt_id) = if needs_restore {
                    match self.restore_baseline_or_legacy(
                        &stored,
                        provider,
                        binding.as_ref(),
                        &record,
                        record_override.is_some(),
                    )? {
                        Some(restore_gate::RestoredBaseline::Verified(old)) => (Some(old), None),
                        Some(restore_gate::RestoredBaseline::LegacyAdopt { expected_id }) => {
                            (None, Some(expected_id))
                        }
                        None => (None, None),
                    }
                } else {
                    (None, None)
                };
                let baseline = if provider == ProviderId::Dsh && needs_restore && record_override.is_some() {
                    Some(self.launching_dsh.clone().context(UNVERIFIED_RESTORE_MESSAGE)?)
                } else if provider == ProviderId::Antigravity && let Some(transfer) = &self.launching_ag {
                    Some(transfer.settings.clone())
                } else { baseline };
                // A native process can allocate an ID before it has anything
                // to persist. Missing files or an RPC error are never proof.
                let unused_run = record_override.is_none() && !permission_pending
                    && baseline.is_some() && self.is_unused_card(card_id, &record, binding.as_ref())?;
                // ACP keeps its original reservation. Always resume and
                // verify it normally, even when there was no first turn.
                let empty_acp = unused_run && provider == ProviderId::Antigravity;
                let unused = unused_run && !empty_acp;
                let claude_transfer = self
                    .launching_claude
                    .as_ref()
                    .filter(|_| provider == ProviderId::Claude);
                let reserve_claude = claude_transfer.is_some_and(|t| t.empty)
                    || unused && provider == ProviderId::Claude;
                if unused && !reserve_claude {
                    binding = None;
                }
                if let Some(transfer) = claude_transfer {
                    let bound = binding.as_mut().context(UNVERIFIED_RESTORE_MESSAGE)?;
                    ensure!(
                        bound.provider_session_id == transfer.id,
                        UNVERIFIED_RESTORE_MESSAGE
                    );
                    bound
                        .metadata
                        .as_object_mut()
                        .context(UNVERIFIED_RESTORE_MESSAGE)?
                        .extend(
                            transfer
                                .settings
                                .as_object()
                                .context(UNVERIFIED_RESTORE_MESSAGE)?
                                .clone(),
                        );
                }
                if reserve_claude {
                    let bound = binding.as_mut().context(UNVERIFIED_RESTORE_MESSAGE)?;
                    bound.resumable = false;
                    if unused {
                        let old = baseline.as_ref().context(UNVERIFIED_RESTORE_MESSAGE)?;
                        let Some(crate::protocol::PermissionFact::Claude(permission)) =
                            old.facts.permission
                        else {
                            anyhow::bail!(UNVERIFIED_RESTORE_MESSAGE);
                        };
                        // An unused run may only reuse its own explicit startup grant.
                        ensure!(
                            permission == crate::protocol::ClaudeMode::Default
                                || record.initial_permission.as_deref()
                                    == Some(permission.as_cli_str()),
                            UNVERIFIED_RESTORE_MESSAGE
                        );
                        bound.metadata["permissionMode"] = permission.as_cli_str().into();
                    }
                }
                if provider == ProviderId::Claude && baseline.is_some() && !reserve_claude
                    && let Some(metadata) = binding.as_mut().and_then(|b| b.metadata.as_object_mut())
                {
                    metadata.remove("permissionMode");
                }
                if !needs_restore
                    && !options_only
                    && provider == ProviderId::Claude
                    && self.claude_switch_binding_is_empty(&stored.cwd, binding.as_ref(), &record)
                {
                    binding = None;
                    record.identity = None;
                    if let Some(override_record) = record_override.as_deref_mut() {
                        override_record.identity = None;
                    }
                }
                // A failed terminal handoff can leave a DSH transcript that is still resumable.
                let reconnect_ag_permission = (provider == ProviderId::Antigravity)
                    .then(|| self.antigravity_reconnect_permission.take())
                    .flatten();
                let initial_permission = reconnect_ag_permission.or_else(|| {
                    (!needs_restore
                        && binding.is_none()
                        && record.identity.is_none()
                        && (self.pending_conversation_starts.contains(card_id)
                            || record_override.is_some()))
                    .then(|| record.initial_permission.clone())
                    .flatten()
                });
                let binding_identity = binding
                    .as_ref()
                    .filter(|binding| {
                        (provider == ProviderId::Dsh || binding.resumable)
                            && !binding.provider_session_id.trim().is_empty()
                    })
                    .map(|binding| binding.provider_session_id.as_str());
                // Fast preflight for Claude restores: if the local Claude projects
                // store exists on disk and the target transcript file is gone, report
                // SessionMissing immediately instead of spawning a doomed CLI resume.
                if needs_restore
                    && !unused
                    && !reserve_claude
                    && !self.conversation_fixtures
                    && self.unified_agent_view()
                    && provider == ProviderId::Claude
                    && baseline.as_ref().is_none_or(|b| b.transcript != Some(false))
                    && let Some(resume_id) = binding_identity
                    && let Some(projects) =
                        claude_projects_for(Path::new(&stored.cwd), &self.launch_environment())
                    && projects.is_dir()
                    && provider_catalog::resume_transcript(
                        &projects,
                        Path::new(&stored.cwd),
                        resume_id,
                    )
                    .is_none()
                {
                    anyhow::bail!(restore_gate::PreflightBlocked(
                        RestoreReason::SessionMissing
                    ));
                }
                if !needs_restore && provider == ProviderId::Dsh
                    && let Some(saved_id) = binding_identity.or(record.identity.as_deref())
                    && let Some(session_root) = self.resolved_dsh_session_root()
                    && matches!(
                        dsh_catalog::session_has_transcript(
                            &session_root,
                            Path::new(&stored.cwd),
                            saved_id,
                        ),
                        Ok(false)
                    )
                {
                    binding = None;
                    record.identity = None;
                    if let Some(override_record) = record_override.as_deref_mut() {
                        override_record.identity = None;
                    }
                } else if let Some(binding_id) = binding_identity {
                    record.identity = Some(binding_id.to_owned());
                    if let Some(override_record) = record_override.as_deref_mut() {
                        override_record.identity = Some(binding_id.to_owned());
                    }
                }
                #[cfg(test)]
                let injected = self.restore_test_plan.take();
                #[cfg(not(test))]
                let injected = None;
                let (pending_run_id, control_guard, launch_env, control_identity_file, foreman_roles) =
                    if !self.conversation_fixtures {
                        let allocated_run_id = (self.next_id)();
                        let (env, guard, identity_file, roles) = self.conversation_control_setup(
                            root,
                            card_id,
                            &allocated_run_id,
                            provider,
                        );
                        (Some(allocated_run_id), guard, env, identity_file, roles)
                    } else {
                        (None, None, self.launch_environment(), None, None)
                    };
                let mut plan = match injected {
                    Some(plan) => plan,
                    None => conversation::launch::prepare(conversation::launch::ConversationLaunchInput {
                        data_root: root.to_path_buf(),
                        cwd: PathBuf::from(&stored.cwd),
                        provider,
                        identity: if reserve_claude { None } else { record.identity.clone() },
                        binding: binding.as_ref().map(copy_binding),
                        environment: launch_env,
                        subscriptions: self.subscriptions.clone(),
                        blocked_gateway_families: Arc::clone(&self.blocked_gateway_families),
                        antigravity_home: self.antigravity_home.clone(),
                        dsh_session_root: self.dsh_session_root.clone(),
                        card_id: Some(card_id.to_owned()),
                        run_id: pending_run_id.clone(),
                        foreman_roles_markdown: foreman_roles,
                        control_identity_file,
                        initial_permission,
                    })?,
                };
                if let Some(settings) = sibling_settings {
                    let conversation::launch::ConversationLaunchPlan::Codex {
                        reservation,
                        resume_id: None,
                        ..
                    } = &mut plan
                    else {
                        anyhow::bail!(UNVERIFIED_RESTORE_MESSAGE)
                    };
                    *reservation = Some(settings);
                }
                if let conversation::launch::ConversationLaunchPlan::Dsh { launch, .. } = &mut plan {
                    launch.composer_v1 &= self.composer_v1;
                }
                if provider == ProviderId::Antigravity && let Some(transfer) = &self.launching_ag {
                    transfer.validate_target(&plan)?;
                }
                if let Some(transfer) = claude_transfer {
                    transfer.validate(&plan.binding_metadata(Path::new(&stored.cwd)))?;
                    if let conversation::launch::ConversationLaunchPlan::Claude {
                        reserved_id, ..
                    } = &mut plan
                        && transfer.empty
                    {
                        *reserved_id = Some(Uuid::parse_str(&transfer.id)?);
                    }
                }
                if provider == ProviderId::Claude && !unused && let Some(old) = &baseline {
                    conversation::launch::claude_restore_permission(&mut plan, old)?;
                }
                if unused && let Some(old) = &baseline {
                    ensure!(plan.resume_id().is_none() && restore::Launch::capture(&plan, &old.cwd)
                        .snapshot(&old.cwd, old.facts.clone()) == *old, UNVERIFIED_RESTORE_MESSAGE);
                    if let conversation::launch::ConversationLaunchPlan::Claude { reserved_id, .. } = &mut plan {
                        let id = uuid::Uuid::parse_str(&old.facts.id).context(UNVERIFIED_RESTORE_MESSAGE)?;
                        ensure!(old.transcript == Some(false) && id.get_version_num() == 4
                            && id.to_string() == old.facts.id, UNVERIFIED_RESTORE_MESSAGE);
                        *reserved_id = Some(id);
                    } else if let conversation::launch::ConversationLaunchPlan::Codex { reservation, .. } = &mut plan {
                        *reservation = Some(old.facts.clone());
                    }
                }
                if provider == ProviderId::Dsh && let Some(old) = &baseline {
                    // Check the account, store and original root before opening
                    // a native writer. The live target is read back again at Ready.
                    let candidate = restore::Launch::capture(&plan, &old.cwd)
                        .snapshot(&old.cwd, old.facts.clone());
                    if !candidate.matches_handoff(old) {
                        // The source record exists. Carry its specific refusal
                        // to the card without opening a second native writer.
                        let reason = if old.facts.dsh_created.unwrap_or_default() == 0 {
                            RestoreReason::BaselineMissing
                        } else {
                            restore::verify(old, &candidate).err().unwrap_or(RestoreReason::BaselineMissing)
                        };
                        anyhow::bail!(restore_gate::PreflightBlocked(reason));
                    }
                    let conversation::launch::ConversationLaunchPlan::Dsh { launch, resume_id } = &mut plan
                        else { anyhow::bail!(UNVERIFIED_RESTORE_MESSAGE) };
                    ensure!(resume_id.as_deref() == Some(old.facts.id.as_str()), UNVERIFIED_RESTORE_MESSAGE);
                    launch.expected_created = old.facts.dsh_created;
                }
                if provider == ProviderId::Codex && let Some(binding) = &binding
                    && (permission_pending || binding.metadata["codexApprovalVerified"] == true
                        || binding.metadata["codexSandboxVerified"] == true)
                {
                    let old = baseline.as_ref().context(restore_gate::PERMISSION_PENDING)?;
                    let conversation::launch::ConversationLaunchPlan::Codex { launch, resume_id, .. } = &mut plan
                        else { anyhow::bail!(restore_gate::PERMISSION_PENDING) };
                    ensure!(resume_id.as_deref() == Some(old.facts.id.as_str()), restore_gate::PERMISSION_PENDING);
                    composer::restore_codex_approval(&mut launch.args, &old.facts,
                        &binding.metadata["codexPermissionPending"], binding.metadata["codexSandboxVerified"] == true)?;
                }
                // A normal restart has a persisted baseline, whereas a live
                // transfer must reconnect to its original released listener.
                let cold_codex = provider == ProviderId::Codex
                    && (baseline.is_some() || legacy_adopt_id.is_some())
                    && record_override.is_none()
                    && !permission_pending;
                let managed_root = (self.composer_v1 && self.restore_verification_v1 && (!needs_restore || cold_codex))
                    .then_some(root);
                if let Some(brief)=record.handoff_seed.take(){
                    ensure!(record.draft.is_none() && !needs_restore && fresh_control
                        && binding.is_none() && record.identity.is_none()
                        && self.connection.query_row(
                            "SELECT EXISTS(SELECT 1 FROM domain_events e JOIN command_deduplication c ON c.command_id=e.command_id
                              WHERE e.session_id=? AND e.event_type='session.created' AND c.command_type='hierarchy.rescue-session')",
                            [card_id],|r|r.get::<_,bool>(0))?,UNVERIFIED_RESTORE_MESSAGE);
                    record.draft=Some(ConversationDraft{text:brief,..Default::default()});
                }
                let mut card = ConversationCard::real(stored, &record, plan, binding.as_ref(), managed_root)?;
                card.pending_run_id = pending_run_id;
                card._control_guard = control_guard;
                card.continuation.set_root(root);
                card.outbox=outbox::Outbox::load(root,card_id);
                if empty_acp {
                    // A normal resume starts as used. This specific binding
                    // has no first turn yet, pending the matching replay.
                    card.quit_draft.resumed_empty = true;
                    card.submitted = false;
                }
                if let Some(old) = baseline {
                    card.gate.unused = unused;
                    card.gate.previous = Some(old);
                    card.gate.status = Some(RestoreStatus::Checking);
                } else if let Some(expected_id) = legacy_adopt_id {
                    card.gate.legacy_adopt_id = Some(expected_id);
                    card.gate.status = Some(RestoreStatus::Checking);
                }
                self.conversation_cards.insert(card_id.to_owned(), card);
            }
            self.pending_conversation_starts.remove(card_id);
            self.fresh_conversation_starts.remove(card_id);
        }
        self.conversation_cards
            .get_mut(card_id)
            .context("Conversation worker is unavailable")
    }

    pub(crate) fn conversation_action(
        &mut self,
        root: &Path,
        card_id: &str,
        action: ConversationAction,
    ) {
        // A parent-mode or storage guard may reject a send before it reaches
        // continue_action. Route even that failure to the originating editor.
        let aside = match &action {
            ConversationAction::Composer(crate::protocol::ComposerAction::Continuation { action, .. }) =>
                action.aside_identity().map(|id| (id.clone(), action.aside_send_id())),
            _ => None,
        };
        let retry = matches!(action, ConversationAction::Retry);
        let result = self.apply_conversation_action(root, card_id, action);
        if retry && let Err(error) = &result {
            eprintln!(
                "[conversation] card={card_id} retry failed: kind={}",
                conversation_failure_kind(error),
            );
        }
        match result {
            Ok(updates) => self.pending.extend(
                updates
                    .into_iter()
                    .map(|update| conversation_update(card_id, update)),
            ),
            Err(error) if aside.is_some() => {
                let (identity, send_request_id) = aside.unwrap();
                let update = conversation::continuation::Update::AsideError {
                    identity,
                    send_request_id,
                    message: format!("{error:#}"),
                };
                self.pending.push(conversation_update(card_id, ConversationUpdate::Composer(
                    crate::protocol::ComposerUpdate::Continuation(update),
                )));
            }
            Err(error) => self.pending.push(conversation_update(
                card_id,
                ConversationUpdate::Error {
                    code: "CONVERSATION_REQUEST_FAILED".into(),
                    message: format!("{error:#}"),
                },
            )),
        }
    }

    fn apply_conversation_action(
        &mut self,
        root: &Path,
        card_id: &str,
        action: ConversationAction,
    ) -> Result<Vec<ConversationUpdate>> {
        // Cleanup is bound to a specific existing worker. A frozen parent,
        // a lost subscription or a pending IME composition must not strand it.
        if let ConversationAction::Composer(crate::protocol::ComposerAction::Continuation {
            scope, action: ref continuation,
        }) = action && continuation.is_aside_cleanup() {
            return Ok(self.continue_action(root, card_id, scope, continuation.clone()));
        }
        // A caret move must not open a card, touch the database or block Send
        // on a round trip of the entire document. Drop stale view updates.
        if let ConversationAction::SetDraftView { generation, version, view } = action {
            if !self.control_switches.contains_key(card_id) && !self.mode_switches.contains_key(card_id)
                && let Some(card) = self.conversation_cards.get_mut(card_id)
                && !card.composing && !card.worker_failed
                && card.draft.generation == generation && card.draft.version == version
                && view.fits(&card.draft.text) && view != card.draft.view
            {
                card.quit_draft.changed(card.draft.text.is_empty() && view.choice.is_none());
                card.draft.view = view;
            }
            return Ok(Vec::new());
        }
        ensure!(
            !self.control_switches.contains_key(card_id)
                || matches!(action, ConversationAction::ReadHistory { .. }),
            "The card is frozen for handoff"
        );
        if let ConversationAction::ReadHistory {
            from,
            through,
            request,
        } = action
        {
            if let Some(request) = &request {
                let result = if self.conversation_fixtures {
                    Ok(false)
                } else {
                    self.read_replay(root, card_id, request.clone())
                };
                match result {
                    Ok(true) => {
                        let draft = if matches!(request.scope, ReplayScope::Panel) {
                            saved_history_draft(root, card_id, self.conversation_cards.get(card_id))
                        } else {
                            None
                        };
                        return Ok(draft.into_iter().collect());
                    }
                    Err(gap) => {
                        return Ok(vec![ConversationUpdate::HistoryResult {
                            request: request.clone(),
                            result: HistoryResult::Failed(gap),
                        }]);
                    }
                    Ok(false) => {}
                }
            }
            ensure!(
                self.session(card_id)?.is_some(),
                "Conversation card was removed"
            );
            let (page, tail) = self.conversation_history(
                root,
                card_id,
                from,
                through,
                100,
                128 * 1024,
                from.is_none(),
            );
            let mut updates = vec![match request {
                Some(request) => ConversationUpdate::HistoryResult {
                    request,
                    result: HistoryResult::Legacy { page, tail },
                },
                None => ConversationUpdate::History { page, tail },
            }];
            updates.extend(saved_history_draft(
                root,
                card_id,
                self.conversation_cards.get(card_id),
            ));
            return Ok(updates);
        }
        if matches!(
            action,
            ConversationAction::SetMode { .. }
                | ConversationAction::ConfirmSwitch { .. }
                | ConversationAction::CancelSwitch { .. }
                | ConversationAction::RetrySwitchCleanup
        ) {
            if matches!(action, ConversationAction::SetMode { .. } | ConversationAction::ConfirmSwitch { .. })
                && (self.conversation_cards.get(card_id).is_some_and(|c| c.composer.permission_locked())
                    || self.pending_session_permission(card_id)?.is_some()
                    || ((!self.composer_v1 || !self.restore_verification_v1)
                        && self.antigravity_binding(card_id)?.as_ref().is_some_and(|b| self.acp_requires_verification(b))))
            {
                return Ok(vec![ConversationUpdate::SwitchFailed(SwitchError::WaitingForIdentity)]);
            }
            let to_cli = match &action {
                ConversationAction::SetMode { mode } => *mode == ConversationMode::Terminal,
                ConversationAction::ConfirmSwitch { nonce } => self.switch_approvals.get(card_id)
                    .is_some_and(|a| a.nonce == *nonce && a.request.mode == ConversationMode::Terminal),
                _ => false,
            };
            if to_cli {
                self.close_card_asides(card_id)?;
            }
            self.switch_action(root, card_id, action)?;
            return Ok(Vec::new());
        }
        if matches!(action, ConversationAction::Inspect) {
            self.align_agent_launch(root, card_id)?;
        }
        if self.starting_agent_terminal(card_id) {
            return Ok(if matches!(action, ConversationAction::Inspect) {
                vec![ConversationUpdate::Mode(ConversationMode::Terminal)]
            } else {
                Vec::new()
            });
        }
        ensure!(
            !self.changing_agent_view(card_id)
                || matches!(
                    action,
                    ConversationAction::Inspect
                        | ConversationAction::RetrySwitchCleanup
                        | ConversationAction::Composer(crate::protocol::ComposerAction::Refresh)
                ),
            "正在切换 Agent 界面，请稍候。"
        );
        let mut record = ConversationModeRecord::load(root, card_id)?;
        let mode = record.conversation_mode;
        let verified_protocol = self.restore_verification_v1;
        if matches!(&action, ConversationAction::Composer(_) | ConversationAction::SubmitDraft { .. })
            && let Some(card) = self.conversation_cards.get_mut(card_id)
        {
            card.materials.check_workspace(&self.connection, card.worker_generation);
            if card.materials.has_paths() { self.poll_path_destination(card_id); }
        }
        if let ConversationAction::DecideRestore { nonce, accept } = &action {
            ensure!(verified_protocol && !self.control_is_read_only()?, "Restore unavailable");
            if let Some(card) = self.conversation_cards.get_mut(card_id) {
                card.decide_restore(nonce, *accept);
            }
            return Ok(Vec::new());
        }
        if matches!(action, ConversationAction::Retry) && verified_protocol && mode == ConversationMode::Conversation && record.switch_error().is_none() {
            if let Some(card) = self.conversation_cards.get(card_id) {
                if card.permission_notice().is_some() {
                    card.checkpoint_permission_draft(root)?;
                    card.worker.shutdown()?;
                    let card = self.conversation_cards.remove(card_id).unwrap();
                    self.finish_conversation_run(card_id, &card)?;
                } else if matches!(card.gate.status, Some(RestoreStatus::Blocked(_))) {
                    self.conversation_cards.remove(card_id);
                } else if card.gate.locked() {
                    return Ok(card.gate.status.clone().map(ConversationUpdate::Restore).into_iter().collect());
                } else if card.state == EngineState::Stopped {
                    let card = self.conversation_cards.remove(card_id).unwrap();
                    let _ = card.worker.shutdown();
                    self.finish_conversation_run(card_id, &card)?;
                } else {
                    return Ok(vec![ConversationUpdate::State(card.state)]);
                }
            }
            if self.pending_session_permission(card_id)?.is_some() {
                self.open_conversation_card(root, card_id, None, true)?;
            }
            return self.apply_conversation_action(root, card_id, ConversationAction::Inspect);
        }
        // A pending ticket locks delivery, not the local editor. Before Retry
        // there may be no worker at all; never start one to acknowledge an edit.
        if matches!(action, ConversationAction::EditDraft { .. })
            && self.composer_v1 && verified_protocol
            && mode == ConversationMode::Conversation && record.switch_error().is_none()
            && !self.mode_switches.contains_key(card_id)
        {
            let pending = match self.conversation_cards.get(card_id) {
                Some(card) => card.composer.permission_locked()
                    || (card.spec.provider == ProviderId::Codex && card.gate.locked()
                        && !card.launch_metadata["codexPermissionPending"].is_null())
                    || (card.spec.provider == ProviderId::Claude && card.gate.locked()
                        && !card.launch_metadata["claudePermissionPending"].is_null())
                    || (card.spec.provider == ProviderId::Dsh && card.gate.locked()
                        && !card.launch_metadata["dshPermissionPending"].is_null())
                    || (card.spec.provider == ProviderId::Antigravity && card.gate.locked()
                        && !card.launch_metadata["acpPermissionPending"].is_null()),
                None => self.pending_session_permission(card_id)?.is_some_and(|b| {
                    record.identity.as_ref().is_none_or(|id| id == &b.provider_session_id)
                }),
            };
            if pending {
                ensure!(!self.control_is_read_only()?, "Storage is read-only");
                return Ok(draft_edits::edit_pending_permission(
                    root, card_id, record, self.conversation_cards.get_mut(card_id), action,
                ));
            }
        }
        if !matches!(
            action,
            ConversationAction::Inspect
                | ConversationAction::Composer(crate::protocol::ComposerAction::Refresh)
                | ConversationAction::EditDraft { .. }
        ) && self.conversation_cards.get(card_id).is_some_and(|c| c.gate.locked())
        {
            return Ok(vec![ConversationFault::NOT_READY.update()]);
        }
        if matches!(action, ConversationAction::Composer(crate::protocol::ComposerAction::Refresh)) {
            return Ok(self.conversation_cards.get_mut(card_id).filter(|_| mode==ConversationMode::Conversation && !self.mode_switches.contains_key(card_id) && record.switch_error().is_none()).map(|card| card.subscribe()).unwrap_or_default());
        }
        if matches!(action, ConversationAction::Retry) && record.switch_error().is_some() {
            // A failed terminal handoff left the durable card in conversation
            // mode without a live worker. Clear only that recoverable marker,
            // recreate the existing conversation card, and resume its saved
            // provider identity.
            record.switch_failure = None;
            record.switching = false;
            record.save(root, card_id)?;
            self.switch_blocked.remove(card_id);
            self.conversation_modes.insert(card_id.to_owned());
            if verified_protocol {
                return self.apply_conversation_action(root,card_id,ConversationAction::Inspect);
            }
            let card = self.conversation_card(root, card_id)?;
            match &card.identity {
                Some(identity) => card.worker.resume(card.spec.clone(), identity.clone())?,
                None => card
                    .worker
                    .send_command(ConversationWorkerCommand::Start(card.spec.clone()))?,
            }
            return Ok(Vec::new());
        }
        if matches!(action, ConversationAction::Inspect) {
            if let Some(switch) = self.mode_switches.get(card_id) {
                let state = if matches!(switch.phase, SwitchPhase::Unconfirmed) {
                    ConversationUpdate::SwitchFailed(SwitchError::StopUnconfirmed)
                } else {
                    ConversationUpdate::SwitchStarted
                };
                return Ok(vec![ConversationUpdate::Mode(mode), state]);
            }
            if record.switching {
                self.recover_interrupted_switches(root, [card_id])?;
                record = ConversationModeRecord::load(root, card_id)?;
            }
            let mut updates = vec![ConversationUpdate::Mode(mode)];
            if mode == ConversationMode::Terminal
                && !record.switching
                && matches!(record.switch_failure, Some(SwitchError::StopUnconfirmed))
            {
                record.switch_failure = None;
                record.save(root, card_id)?;
                return Ok(updates);
            }
            if let Some(error) = record.switch_error() {
                self.switch_blocked.insert(card_id.into());
                if mode == ConversationMode::Conversation {
                    self.conversation_modes.insert(card_id.into());
                    let saved_draft = record.draft.clone().unwrap_or_default();
                    let inspected = self.conversation_card(root, card_id).map(|card| {
                        let mut drained = card.continuation.project(card.resume_expected.is_some());
                    drained.extend(card.inspect_replay());
                        if !verified_protocol { drained.extend(card.poll_events(false, 128)); }
                        drained.extend(card.gate.status.clone().map(ConversationUpdate::Restore));
                        (drained, card.draft.clone(), card.state)
                    });
                    match inspected {
                        Ok((drained, draft, state)) => {
                            self.record_conversation_updates(card_id, &drained);
                            updates.extend(drained);
                            updates.push(ConversationUpdate::Draft(
                                record
                                    .draft
                                    .filter(|saved| !saved.is_older_than(&draft))
                                    .unwrap_or(draft),
                            ));
                            updates.push(ConversationUpdate::State(state));
                        }
                        Err(error) => {
                            // Keep recovery actionable even when the provider
                            // worker cannot be rebuilt in this process.
                            updates.push(ConversationUpdate::Draft(saved_draft));
                            updates.push(ConversationUpdate::State(EngineState::RecoveryFailed));
                            updates.push(ConversationUpdate::Error {
                                code: "CONVERSATION_RESTORE_FAILED".into(),
                                message: format!("{error:#}"),
                            });
                        }
                    }
                } else if let Some(draft) = record.draft {
                    updates.push(ConversationUpdate::Draft(draft));
                }
                updates.push(ConversationUpdate::SwitchFailed(error));
                return Ok(updates);
            }
            if mode == ConversationMode::Conversation {
                self.conversation_modes.insert(card_id.into());
                if record.awaiting_agent_choice {
                    updates.push(ConversationUpdate::AwaitingAgentChoice(true));
                    updates.push(ConversationUpdate::Draft(
                        record.draft.clone().unwrap_or_default(),
                    ));
                    return Ok(updates);
                }
                let inspected = self.conversation_card(root, card_id).map(|card| {
                    let mut drained = card.continuation.project(card.resume_expected.is_some());
                    drained.extend(card.inspect_replay());
                    if !verified_protocol { drained.extend(card.poll_events(false, 128)); }
                    drained.extend(card.gate.status.clone().map(ConversationUpdate::Restore));
                    drained.extend(card.permission_notice());
                    (drained, card.draft.clone(), card.state)
                });
                match inspected {
                    Ok((drained, draft, state)) => {
                        self.record_conversation_updates(card_id, &drained);
                        updates.extend(drained);
                        updates.push(ConversationUpdate::Draft(draft));
                        updates.push(ConversationUpdate::State(state));
                    }
                    Err(error) => {
                        updates.push(ConversationUpdate::Draft(
                            record.draft.clone().unwrap_or_default(),
                        ));
                        updates.push(ConversationUpdate::State(EngineState::RecoveryFailed));
                        if verified_protocol && error.downcast_ref::<&str>() == Some(&restore_gate::PERMISSION_PENDING) {
                            updates.push(ConversationUpdate::Restore(RestoreStatus::Blocked(RestoreReason::PermissionUnreadable)));
                        } else if verified_protocol
                            && let Some(reason) = error.downcast_ref::<restore_gate::PreflightBlocked>()
                        {
                            updates.push(ConversationUpdate::Restore(RestoreStatus::Blocked(reason.0)));
                        } else {
                            updates.push(ConversationUpdate::Error {
                                code: "CONVERSATION_RESTORE_FAILED".into(),
                                message: format!("{error:#}"),
                            });
                            if verified_protocol && error.downcast_ref::<&str>() == Some(&UNVERIFIED_RESTORE_MESSAGE) {
                                updates.push(ConversationUpdate::Restore(RestoreStatus::Blocked(RestoreReason::BaselineMissing)));
                            }
                        }
                    }
                }
            } else if record
                .backfill
                .as_ref()
                .is_some_and(ConversationHistoryWindow::has_unapplied_history)
            {
                updates.push(ConversationUpdate::SwitchFinished(SwitchOutcome {
                    mode,
                    stopped_tasks: false,
                    backfill: BackfillStatus::HistoryAvailable,
                }));
            }
            return Ok(updates);
        }
        if record.awaiting_agent_choice {
            return Ok(Vec::new());
        }
        ensure!(
            !self.mode_switches.contains_key(card_id) && record.switch_error().is_none(),
            "The card is unavailable while changing modes"
        );
        ensure!(
            mode == ConversationMode::Conversation,
            "Card is in terminal mode"
        );
        ensure!(!self.control_is_read_only()?, "Storage is read-only");
        if self
            .conversation_cards
            .get(card_id)
            .is_some_and(|card| card.worker_failed)
        {
            if let Some(card) = self.conversation_cards.remove(card_id) {
                let _ = card.worker.shutdown();
            }
        }
        if let ConversationAction::Composer(crate::protocol::ComposerAction::Drafts {scope,generation,version,action})=action {
            let card=self.conversation_card(root,card_id)?;
            return card.manage_drafts(scope,&generation,version,action);
        }
        if let ConversationAction::Composer(crate::protocol::ComposerAction::Continuation { scope, action }) = action {
            return Ok(self.continue_action(root,card_id,scope,action));
        }
        if self.conversation_cards.get(card_id).is_some_and(|c| c.continuation.replacing()) {
            return Ok(vec![ConversationFault::BUSY.update()]);
        }
        if let ConversationAction::SubmitDraft{generation,version,operation} = &action
            && let Some(c) = self.conversation_cards.get(card_id)
            && (c.continuation.staged() || c.continuation.needs_text())
        {
            if operation.is_some() {
                return Ok(vec![ConversationUpdate::Error {code:"CONTINUATION_TEXT".into(),
                    message:"请先发送普通文字来开始新的一段。".into()}]);
            }
            if c.continuation.staged() {
                return self.replace_on_submit(root,card_id,generation,*version);
            }
        }
        if let ConversationAction::Composer(crate::protocol::ComposerAction::SyncTitle {scope,title,..})=&action
            && !self.connection.query_row("SELECT EXISTS (SELECT 1 FROM sessions WHERE id=? AND title=? AND title_source='manual')",
                rusqlite::params![card_id,title],|r|r.get::<_,bool>(0))? {
            return Ok(vec![ConversationUpdate::Composer(crate::protocol::ComposerUpdate::TitleSynced{scope:*scope,confirmed:false})]);
        }
        let card = self.conversation_card(root, card_id)?;
        if card.gate.locked() && !matches!(action, ConversationAction::EditDraft { .. }) {
            return Ok(vec![ConversationFault::NOT_READY.update()]);
        }
        match action {
            ConversationAction::Composer(request) => Ok(card.composer_request(request)),
            ConversationAction::EditDraft {
                view,
                request_id,
                edits,
                generation,
                version,
                text,
                composing,
            } => {
                let edited = if view.fits(&text) {
                    card.edit_from_desktop(&generation, version, request_id, composing, text, edits.as_deref())
                } else {
                    Err(ConversationFault::STALE)
                };
                if let Err(fault) = edited {
                    return Ok(vec![
                        fault.update(),
                        ConversationUpdate::DraftEdited {
                            request_id,
                            draft: card.draft.clone(),
                            accepted: false,
                        },
                    ]);
                }
                card.composing = composing;
                card.composer.draft_changed(&card.draft);
                if !composing {
                    card.quit_draft.changed(card.draft.text.is_empty() && view.choice.is_none());
                    card.draft.view = view;
                }
                Ok(vec![ConversationUpdate::DraftEdited {
                    request_id,
                    draft: card.draft.clone(),
                    accepted: true,
                }])
            }
            ConversationAction::SubmitDraft {
                generation,
                version,
                operation,
            } => {
                if let Some(op)=operation {
                    if self
                        .conversation_cards
                        .get(card_id)
                        .is_some_and(|card| card.needs_antigravity_bypass_reconnect(&op))
                    {
                        return Ok(self.switch_antigravity_bypass_permission(
                            root,
                            card_id,
                            op,
                            &generation,
                            version,
                        ));
                    }
                    let card = self.conversation_cards.get_mut(card_id).unwrap();
                    return Ok(card.submit_with_store(op, &generation, version, Some((&self.connection, &self.generation)), Some(root)));
                }
                card.validate_draft(Some(&generation), Some(version), false)?;
                card.validate_draft_send()?;
                if card.composer.requires_target(card.state) { return Ok(vec![ConversationFault::BUSY.update()]); }
                let intent = match card.state {
                    EngineState::Ready {
                        waiting: false,
                        root_running,
                        ..
                    } => {
                        match conversation::provider::ProviderProfile::for_provider(
                            card.spec.provider,
                        )?
                        .send_intent(root_running)
                        {
                            Ok(intent) => intent,
                            Err(error) => {
                                return Ok(vec![ConversationUpdate::Error {
                                    code: error.code,
                                    message: error.message,
                                }]);
                            }
                        }
                    }
                    state => {
                        return Ok(vec![
                            ConversationFault::state(state)
                                .unwrap_or(ConversationFault::NOT_READY)
                                .update(),
                        ]);
                    }
                };
                if let Err(fault) = card.check_text(&card.draft.text, false, &card.append_offsets, &card.history.uncertain) {
                    return Ok(vec![fault.update()]);
                }
                card.submit(card.draft.text.clone(), None, intent, true)?;
                Ok(Vec::new())
            }
            ConversationAction::Retry => {
                match &card.identity {
                    Some(id) => card.worker.resume(card.spec.clone(), id.clone())?,
                    None => card
                        .worker
                        .send_command(ConversationWorkerCommand::Start(card.spec.clone()))?,
                }
                Ok(Vec::new())
            }
            ConversationAction::Worker(command) => {
                if matches!(command,ConversationWorkerCommand::Stop) && card.composer.subscribed() {
                    return Ok(vec![ConversationFault::NOT_READY.update()]);
                }
                let command = match command {
                    #[cfg(feature = "conversation-fake")]
                    ConversationWorkerCommand::Send(input) => {
                        card.validate_draft(None, None, true)?;
                        let profile = conversation::provider::ProviderProfile::for_provider(
                            card.spec.provider,
                        )?;
                        let allowed = input.intent == SendIntent::NewTurn
                            && input.attachments.is_empty()
                            && profile.fixture_commands().iter().any(|command| {
                                input.text.strip_prefix('/') == Some(command.name.as_str())
                            });
                        ensure!(
                            allowed,
                            "The command is not in this provider's fixture directory"
                        );
                        card.submit(input.text, None, SendIntent::NewTurn, false)?;
                        return Ok(Vec::new());
                    }
                    command @ (ConversationWorkerCommand::Stop
                    | ConversationWorkerCommand::AnswerApproval { .. }
                    | ConversationWorkerCommand::AnswerQuestion { .. }
                    | ConversationWorkerCommand::CancelQuestion { .. }) => command,
                    _ => anyhow::bail!("Unsupported conversation command"),
                };
                card.worker.send_command(command)?;
                Ok(Vec::new())
            }
            _ => unreachable!("reads and mode commands were handled earlier"),
        }
    }

    pub(crate) fn conversation_cross_send(
        &mut self,
        root: &Path,
        card_id: &str,
        key: String,
        request: CrossCardSend,
    ) -> Result<Option<CrossCardReceipt>, ConversationFault> {
        if self.mode_switches.contains_key(card_id) || self.control_switches.contains_key(card_id) {
            return Err(ConversationFault::SWITCHING);
        }
        if ConversationModeRecord::load(root, card_id)
            .map_or(true, |record| record.switch_error().is_some() || record.awaiting_agent_choice)
        {
            return Err(ConversationFault::NOT_READY);
        }
        let card = self
            .conversation_card(root, card_id)
            .map_err(|_| ConversationFault::NOT_READY)?;
        if let Some(delivery) = card.deliveries.iter().find(|delivery| delivery.key == key) {
            if delivery.fingerprint != request.fingerprint() {
                return Err(ConversationFault(
                    "DELIVERY_ID_CONFLICT",
                    "The delivery ID already refers to a different message",
                ));
            }
            return delivery
                .receipt
                .as_ref()
                .map_or(Ok(None), |reply| reply.clone().map(Some));
        }

        if card.materials.occupied() {return Err(ConversationFault::BUSY);}
        card.validate_draft(request.generation.as_deref(), request.draft_version, true)?;
        let text = match request.mode {
            crate::session::InputMode::Auto if !card.draft.text.is_empty() => {
                return Err(ConversationFault(
                    "DRAFT_CONFLICT",
                    "The target card has an unsent draft",
                ));
            }
            crate::session::InputMode::Append if !card.draft.text.is_empty() => {
                format!("{}{}", card.draft.text, request.text)
            }
            _ => request.text.clone(),
        };
        if text.len() > MAX_CONVERSATION_DRAFT {
            return Err(ConversationFault(
                "INVALID_REQUEST",
                "The resulting draft is too large",
            ));
        }
        let uncertain = if matches!(request.mode, crate::session::InputMode::Append) {
            card.history.uncertain.clone()
        } else {
            Vec::new()
        };
        let mut offsets = Vec::new();
        if card.draft.view.choice.is_some() { return Err(ConversationFault::BUSY); }
        if matches!(request.mode, crate::session::InputMode::Append) && !card.draft.text.is_empty() {
            offsets = if request.submit {
                card.append_offsets.clone()
            } else {
                std::mem::take(&mut card.append_offsets)
            };
            // Only a boundary inside a possible slash token matters.
            // Staging records evidence without looking up or running commands.
            if !request.text.is_empty()
                && !request.text.starts_with(char::is_whitespace)
                && card.draft.text.rsplit(char::is_whitespace).next()
                    .is_some_and(|part| part.contains('/'))
            {
                offsets.push(card.draft.text.len());
            }
        }
        let receipt = if request.submit {
            card.check_text(&text, true, &offsets, &uncertain)?;
            card.submit(text, Some(key.clone()), SendIntent::NewTurn, true)?;
            None
        } else {
            card.set_draft(text);
            card.append_offsets = offsets;
            card.history.uncertain = uncertain;
            Some(card.receipt(DeliveryStatus::Staged))
        };
        if card.deliveries.len() == 128 {
            card.deliveries.pop_front();
        }
        card.deliveries.push_back(ConversationDelivery {
            key,
            fingerprint: request.fingerprint(),
            receipt: receipt.clone().map(Ok),
        });
        let draft = receipt.is_some().then(|| card.draft.clone());
        if let Some(draft) = draft {
            self.pending.push(conversation_update(
                card_id,
                ConversationUpdate::Draft(draft),
            ));
        }
        Ok(receipt)
    }

    pub(crate) fn conversation_delivery(
        &self,
        card_id: &str,
        key: &str,
    ) -> Result<Option<CrossCardReceipt>, ConversationFault> {
        self.conversation_cards
            .get(card_id)
            .and_then(|card| card.deliveries.iter().find(|delivery| delivery.key == key))
            .ok_or(ConversationFault::NOT_READY)?
            .receipt
            .clone()
            .transpose()
    }

    fn persist_conversation_identity(
        &mut self,
        card_id: &str,
        card: &mut ConversationCard,
        ready: &conversation::EventEnvelope,
        refresh_baseline: bool,
    ) -> Result<Vec<OwnerEvent>> {
        if self.conversation_fixtures || card.binding_recorded {
            return Ok(Vec::new());
        }
        ensure!(
            matches!(ready.event, conversation::ConversationEvent::Ready)
                && ready.meta.provider == card.spec.provider
                && ready.meta.card_id == card.spec.card_id
                && card.identity.as_deref() == Some(ready.meta.session_id.as_str()),
            "Conversation Ready identity does not belong to its card"
        );
        let run_id = card
            .pending_run_id
            .take()
            .unwrap_or_else(|| (self.next_id)());
        let time = now();
        let start = sessions::start_run(
            &mut self.connection,
            &command(
                format!("conversation-start-{run_id}"),
                "session.run-start",
                format!("conversation:{card_id}:{run_id}"),
            ),
            &StartRunInput {
                id: run_id.clone(),
                session_id: card_id.to_owned(),
                runtime_generation: self.generation.clone(),
                pid: None,
                cols: 80,
                rows: 24,
                now: time,
            },
            time,
        )?;
        card.conversation_run_id = Some(run_id.clone());
        let binding_id = (self.next_id)();
        let mut observed = json!({"cwd": card.spec.cwd});
        if self.restore_verification_v1 && refresh_baseline && let Some(current) = &card.gate.current {
            observed["restore_baseline"] = json!(current);
            if card.spec.provider == ProviderId::Dsh && current.facts.dsh_created.is_some() {
                observed["model"] = json!(current.facts.model);
                if card.gate.previous.is_some() && !card.launch_metadata["dshPermissionPending"].is_null() {
                    observed["dshPermissionPending"] = Value::Null;
                }
            }
            if card.spec.provider == ProviderId::Codex && card.gate.previous.is_some()
                && !card.launch_metadata["codexPermissionPending"].is_null()
            {
                observed["codexPermissionPending"] = Value::Null;
            }
            if card.spec.provider == ProviderId::Antigravity && card.gate.previous.is_some()
                && !card.launch_metadata["acpPermissionPending"].is_null()
                && current.facts.permission == Some(crate::protocol::PermissionFact::Antigravity(crate::protocol::AgMode::Plan))
            {
                observed["acpPermissionPending"] = Value::Null;
            }
            if card.spec.provider == ProviderId::Claude && card.gate.previous.is_some()
                && let Some((mode, _)) = current.facts.permission.and_then(|p| p.plan_change(ProviderId::Claude))
            {
                observed["permissionMode"] = json!(mode);
                if !card.launch_metadata["claudePermissionPending"].is_null() {
                    observed["claudePermissionPending"] = Value::Null;
                }
            }
        }
        let input = sessions::ProviderIdentity {
            binding_id: &binding_id,
            session_id: card_id,
            run_id: &run_id,
            generation: &self.generation,
            provider_session_id: &ready.meta.session_id,
            expected_id: card.resume_expected.as_deref(),
            launch_metadata: &card.launch_metadata,
            observed_metadata: &observed,
            event_name: match card.spec.provider {
                ProviderId::Claude | ProviderId::Codex => "SessionStart",
                ProviderId::Antigravity | ProviderId::Dsh => "ready",
            },
            first_for_run: true,
        };
        let identity = match card.spec.provider {
            ProviderId::Claude => sessions::record_claude_identity(
                &mut self.connection,
                &command(
                    format!("conversation-identity-{binding_id}"),
                    "provider-hook.identity",
                    binding_id.clone(),
                ),
                &input,
                time,
            ),
            ProviderId::Codex => sessions::record_codex_identity(
                &mut self.connection,
                &command(
                    format!("conversation-identity-{binding_id}"),
                    "provider-hook.identity",
                    binding_id.clone(),
                ),
                &input,
                time,
            ),
            ProviderId::Antigravity => sessions::record_antigravity_identity(
                &mut self.connection,
                &command(
                    format!("conversation-identity-{binding_id}"),
                    "provider-hook.identity",
                    binding_id.clone(),
                ),
                &input,
                time,
            ),
            ProviderId::Dsh => sessions::record_dsh_identity(
                &mut self.connection,
                &command(
                    format!("conversation-identity-{binding_id}"),
                    "provider-hook.identity",
                    binding_id.clone(),
                ),
                &input,
                time,
            ),
        };
        let identity = match identity {
            Ok(identity) => identity,
            Err(error) => {
                let finish = sessions::finish_run(
                    &mut self.connection,
                    &command(
                        format!("conversation-finish-{run_id}"),
                        "session.run-exit",
                        format!("conversation:{card_id}:{run_id}"),
                    ),
                    &run_id,
                    1,
                    None,
                    time,
                    time,
                );
                card.conversation_run_id = None;
                finish?;
                return Err(error.into());
            }
        };
        card.composer.permission_binding = identity.result["bindingId"].as_str()
            .map(|id| (id.to_owned(), ready.meta.generation));
        card.binding_recorded = true;
        let mut confirmed = identity.result.clone();
        confirmed["result"] = json!("confirmed");
        Ok(vec![
            OwnerEvent::Domain(start),
            OwnerEvent::ProviderIdentity(confirmed),
            OwnerEvent::Domain(identity),
        ])
    }

    fn conversation_control_setup(
        &self,
        root: &Path,
        card_id: &str,
        run_id: &str,
        provider: ProviderId,
    ) -> (
        std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
        Option<crate::host_control::RunControlGuard>,
        Option<PathBuf>,
        Option<String>,
    ) {
        let mut env = self.launch_environment();
        crate::host_control::clear_control_map(&mut env);
        set_var(
            &mut env,
            "MATOU_DATA_ROOT".into(),
            root.as_os_str().to_owned(),
        );
        set_var(&mut env, "MATOU_SESSION_ID".into(), card_id.into());
        let roles_path = root.join(matou_native_core::dispatch_roles::ROLES_FILENAME);
        set_var(
            &mut env,
            "MATOU_FOREMAN_ROLES_FILE".into(),
            roles_path.into_os_string(),
        );
        if matches!(
            Path::new(card_id).components().collect::<Vec<_>>().as_slice(),
            [std::path::Component::Normal(_)]
        ) {
            let directory = root.join("agent-status").join(card_id);
            if std::fs::create_dir_all(&directory).is_ok()
                && directory.parent().is_some_and(|parent| {
                    std::fs::symlink_metadata(parent).is_ok_and(|metadata| metadata.is_dir())
                })
                && std::fs::symlink_metadata(&directory).is_ok_and(|metadata| metadata.is_dir())
            {
                set_var(
                    &mut env,
                    "MATOU_AGENT_STATUS_DIR".into(),
                    directory.into_os_string(),
                );
            }
        }
        let mut guard = None;
        let mut identity_file = None;
        if let Some(control) = &self.run_control {
            match control.inject_conversation(
                &mut env,
                card_id,
                run_id,
                provider == ProviderId::Codex,
            ) {
                Ok((issued_guard, codex_identity)) => {
                    guard = Some(issued_guard);
                    identity_file = codex_identity;
                    if let Some(bin) = &self.control_bin {
                        let path = get_var(&env, "PATH");
                        let entries = path.into_iter().flat_map(std::env::split_paths);
                        match std::env::join_paths(std::iter::once(bin.clone()).chain(entries)) {
                            Ok(joined) => set_var(&mut env, "PATH".into(), joined),
                            Err(error) => {
                                eprintln!("[host-control] could not prepend mt to PATH: {error}")
                            }
                        }
                    }
                }
                Err(error) => eprintln!("[host-control] {error:#}"),
            }
        }
        let foreman_available = self.control_bin.is_some() && guard.is_some();
        let roles_markdown = foreman_available.then(|| {
            let config = DispatchRolesStore::for_data_root(root)
                .snapshot()
                .map(|snapshot| snapshot.config)
                .unwrap_or_default();
            format_roles_markdown(&config)
        });
        (env, guard, identity_file, roles_markdown)
    }

    fn finish_conversation_run(&mut self, card_id: &str, card: &ConversationCard) -> Result<()> {
        if card.spec.provider == ProviderId::Codex {
            self.conversation_replay.remove(card_id);
        }
        if let Some(control) = &self.run_control {
            if let Some(run_id) = card.conversation_run_id.as_deref() {
                control.revoke(run_id);
            }
            if let Some(run_id) = card.pending_run_id.as_deref() {
                control.revoke(run_id);
            }
        }
        let Some(run_id) = card.conversation_run_id.as_deref() else {
            return Ok(());
        };
        let time = now();
        let commit = sessions::finish_run(
            &mut self.connection,
            &command(
                format!("conversation-finish-{run_id}"),
                "session.run-exit",
                format!("conversation:{card_id}:{run_id}"),
            ),
            run_id,
            0,
            None,
            time,
            time,
        )?;
        self.pending.push(OwnerEvent::Domain(commit));
        Ok(())
    }

    pub(crate) fn schedule_native_account_reconnect(
        &mut self,
        root: &Path,
        provider: ProviderId,
    ) {
        for (card_id, card) in &self.conversation_cards {
            if card.spec.provider == provider {
                self.pending_account_reconnects
                    .insert(card_id.clone(), root.to_owned());
            }
        }
    }

    fn poll_conversations(&mut self) -> Vec<OwnerEvent> {
        let mut events = self.poll_asides();
        let ids: Vec<String> = self.conversation_cards.keys().cloned().collect();
        for card_id in ids {
            self.poll_path_destination(&card_id);
            let Some(mut card) = self.conversation_cards.remove(&card_id) else {
                continue;
            };
            if self.poll_replacement(&card_id, &mut card, &mut events) {
                self.conversation_cards.insert(card_id,card);
                continue;
            }
            let staging = self.mode_switches.get(&card_id).is_some_and(|switch| {
                matches!(
                    switch.phase,
                    SwitchPhase::ReadyConversation | SwitchPhase::VerifyAg(..) | SwitchPhase::CleanupConversation
                )
            });
            if card.gate.locked() {
                if let Some(status) = card.poll_restore() {
                    let worker_error = card.gate.worker_error.take();
                    events.push(conversation_update(&card_id, ConversationUpdate::Restore(status)));
                    if let Some(message) = worker_error {
                        events.push(conversation_update(
                            &card_id,
                            ConversationUpdate::Error {
                                code: "CONVERSATION_RESTORE_FAILED".into(),
                                message,
                            },
                        ));
                    }
                }
                if card.gate.locked() {
                    self.conversation_cards.insert(card_id, card);
                    continue;
                }
            }
            let previous_state = card.state;
            let previous_generation = card.worker_generation;
            let mut updates = card.poll_events_with_store(staging, 128, Some((&self.connection, &self.generation)));
            if card.spec.provider == ProviderId::Codex && previous_generation != card.worker_generation {
                self.conversation_replay.remove(&card_id);
            }
            let mut persisted_run = false;
            // A staged Ready is provisional until the handoff commits.
            if !(staging && self.restore_verification_v1)
                && let Some(ready) = updates.iter().find_map(|update| match update {
                ConversationUpdate::Envelope(envelope)
                    if matches!(envelope.event, conversation::ConversationEvent::Ready) =>
                {
                    Some(envelope.clone())
                }
                _ => None,
            }) {
                match self.persist_conversation_identity(&card_id, &mut card, &ready, true) {
                    Ok(domain_events) => {
                        persisted_run = true;
                        events.extend(domain_events);
                        card.worker.checkpoints.enable(self.exclusive_directory(&card_id,&card.spec.cwd).ok());
                        if let Some(root)=card.continuation.root_for_handoff()
                            && let Ok(mut record)=ConversationModeRecord::load(root,&card_id)
                            && record.handoff_seed.take().is_some() {
                            record.draft=Some(card.draft.clone());
                            if record.save(root,&card_id).is_err(){
                                updates.push(ConversationUpdate::Error{code:"HANDOFF_DRAFT".into(),message:"本机未能保存交接草稿。".into()});
                            }
                        }
                        let replacing = card.continuation.launching;
                        match card.continuation_ready() {
                            Ok(mut extra) => {
                                if replacing {
                                    self.conversation_timelines.remove(&card_id);
                                    self.conversation_replay.remove(&card_id);
                                }
                                extra.append(&mut updates);
                                updates = extra;
                            }
                            Err(error) => {
                                card.continuation.first_send = false;
                                card.continuation.launching = false;
                                card.stop_restore(RestoreReason::BaselineMissing);
                                updates.clear();
                                updates.push(ConversationUpdate::Error {code:"CONTINUATION_FAILED".into(),message:error.to_string()});
                            }
                        }
                        if card.spec.provider == ProviderId::Codex
                            && !card.launch_metadata["codexPermissionPending"].is_null()
                            && let Some((old, now)) = card.gate.previous.as_ref().zip(card.gate.current.as_ref())
                        {
                            card.launch_metadata["codexPermissionPending"] = Value::Null;
                            if old.facts.permission == now.facts.permission {
                                updates.push(ConversationUpdate::Error {
                                    code: "CODEX_APPROVAL_UNCHANGED".into(),
                                    message: "审批策略修改未生效，已确认仍使用原策略。".into(),
                                });
                            }
                        }
                        if card.gate.previous.is_some() || card.gate.legacy_adopt_id.is_some() {
                            updates.insert(0,ConversationUpdate::Restore(RestoreStatus::Restored));
                        }
                    }
                    Err(_) if self.restore_verification_v1 => {
                        updates.clear();
                        card.stop_restore(RestoreReason::BaselineMissing);
                    }
                    Err(error) => updates.push(ConversationUpdate::Error {
                        code: "CONVERSATION_BINDING_FAILED".into(),
                        message: format!("无法保存会话身份：{error:#}"),
                    }),
                }
            }
            if card.worker_failed
                || matches!(
                    card.state,
                    EngineState::Stopped | EngineState::RecoveryFailed
                )
            {
                card._control_guard = None;
                if let Some(control) = &self.run_control {
                    if let Some(run_id) = card.conversation_run_id.as_deref() {
                        control.revoke(run_id);
                    }
                    if let Some(run_id) = card.pending_run_id.as_deref() {
                        control.revoke(run_id);
                    }
                }
            }
            card.advance_queue(&mut updates);
            card.advance_continuation(&mut updates);
            self.record_conversation_updates(&card_id, &updates);
            if !staging {
                self.sync_conversation_activity_and_notifications(
                    &card_id,
                    &mut card,
                    previous_state,
                    persisted_run,
                    &updates,
                    &mut events,
                );
            }
            if let Some(root) = self.pending_account_reconnects.get(&card_id).cloned() {
                if card.worker_failed
                    || matches!(
                        card.state,
                        EngineState::Stopped | EngineState::RecoveryFailed
                    )
                {
                    self.pending_account_reconnects.remove(&card_id);
                } else if self.trigger_native_account_reconnect(&root, &card_id, &mut card) {
                    self.pending_account_reconnects.remove(&card_id);
                }
            }
            if self
                .mode_switches
                .get(&card_id)
                .is_some_and(|switch| matches!(switch.phase, SwitchPhase::Unconfirmed))
            {
                // Late stop acknowledgements stay internal until the user retries cleanup.
                updates.retain(|update| !matches!(update, ConversationUpdate::State(_)));
            }
            if staging {
                card.start_updates.extend(updates);
            } else {
                events.extend(
                    updates
                        .into_iter()
                        .map(|event| conversation_update(&card_id, event)),
                );
            }
            self.conversation_cards.insert(card_id, card);
        }
        events
    }

    fn sync_conversation_activity_and_notifications(
        &mut self,
        card_id: &str,
        card: &mut ConversationCard,
        previous_state: EngineState,
        persisted_run: bool,
        updates: &[ConversationUpdate],
        events: &mut Vec<OwnerEvent>,
    ) {
        let desired_status = conversation_work_status(card.state);
        let settled_or_run = card.conversation_run_id.is_some()
            || matches!(
                card.state,
                EngineState::Ready { .. }
                    | EngineState::RecoveryFailed
                    | EngineState::Stopped
                    | EngineState::StopUnconfirmed
            );
        if settled_or_run && (persisted_run || card.synced_work_status != Some(desired_status)) {
            match self.set_work_status(card_id, events, |_| Some(desired_status)) {
                Ok(()) => card.synced_work_status = Some(desired_status),
                Err(error) => diagnostic(
                    events,
                    card_id,
                    format!("persist conversation work status: {error:#}"),
                ),
            }
        }
        let Some(run_id) = card.conversation_run_id.clone() else {
            return;
        };

        let prev_waiting = matches!(previous_state, EngineState::Ready { waiting: true, .. });
        let curr_waiting = matches!(card.state, EngineState::Ready { waiting: true, .. });
        let prev_running = matches!(previous_state, EngineState::Ready { root_running: true, .. });
        let curr_running = matches!(card.state, EngineState::Ready { root_running: true, .. });

        let mut attention_body: Option<String> = None;
        let mut turn_completed = false;
        let mut turn_failed: Option<String> = None;
        for update in updates {
            let ConversationUpdate::Envelope(envelope) = update else {
                continue;
            };
            match &envelope.event {
                conversation::ConversationEvent::ApprovalRequested { tool, .. } => {
                    let tool = tool.trim();
                    attention_body = Some(if tool.is_empty() {
                        "等待审批".to_owned()
                    } else {
                        format!("等待审批：{tool}")
                    });
                }
                conversation::ConversationEvent::QuestionRequested { questions, .. } => {
                    let prompt = questions
                        .first()
                        .map(|q| q.prompt.trim())
                        .filter(|text| !text.is_empty());
                    attention_body = Some(match prompt {
                        Some(text) => truncate_notification_text(text, 120),
                        None => "等待你的回答".to_owned(),
                    });
                }
                conversation::ConversationEvent::TurnEnded {
                    reason: conversation::TurnEndReason::Completed,
                    ..
                } => {
                    turn_completed = true;
                }
                conversation::ConversationEvent::TurnEnded {
                    reason: conversation::TurnEndReason::Failed,
                    detail,
                    ..
                } => {
                    turn_failed = Some(
                        detail
                            .as_deref()
                            .map(str::trim)
                            .filter(|text| !text.is_empty())
                            .map(|text| truncate_notification_text(text, 160))
                            .unwrap_or_else(|| "执行失败".to_owned()),
                    );
                }
                _ => {}
            }
        }

        let provider = conversation_provider_kind(card.spec.provider);
        let title = conversation_provider_title(card.spec.provider);
        let subtitle = card
            .spec
            .cwd
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("")
            .to_owned();
        let replacement_key = format!("conversation-attention:{card_id}");

        let payload = if curr_waiting && (!prev_waiting || attention_body.is_some()) {
            Some(json!({
                "eventType": "needs-input",
                "title": title,
                "subtitle": subtitle,
                "body": attention_body.unwrap_or_else(|| "等待审批或确认".to_owned()),
                "sound": true,
                "cooldownKey": "needs-input",
                "replacementKey": replacement_key,
                "operation": "upsert",
            }))
        } else if let Some(detail) = turn_failed.filter(|_| !curr_waiting && card.user_submitted_turn) {
            Some(json!({
                "eventType": "error",
                "title": title,
                "subtitle": subtitle,
                "body": detail,
                "sound": true,
                "cooldownKey": "Stop",
                "replacementKey": replacement_key,
                "operation": "upsert",
            }))
        } else if !curr_waiting
            && card.user_submitted_turn
            && (turn_completed
                || (prev_running
                    && !curr_running
                    && matches!(card.state, EngineState::Ready { .. })))
        {
            Some(json!({
                "eventType": "completed",
                "title": title,
                "subtitle": subtitle,
                "body": "回复已完成",
                "sound": true,
                "cooldownKey": "Stop",
                "replacementKey": replacement_key,
                "operation": "upsert",
            }))
        } else if prev_waiting && !curr_waiting {
            Some(json!({
                "eventType": "needs-input",
                "replacementKey": replacement_key,
                "operation": "dismiss",
            }))
        } else {
            None
        };

        if let Some(payload) = payload {
            let id = (self.next_id)();
            match sessions::publish_provider_notification(
                &mut self.connection,
                &command(
                    format!("conversation-notification-{id}"),
                    "agent.notification",
                    id,
                ),
                card_id,
                &run_id,
                &self.generation,
                provider,
                payload,
                now(),
            ) {
                Ok(commit) => events.push(OwnerEvent::Domain(commit)),
                Err(error) => diagnostic(
                    events,
                    card_id,
                    format!("publish conversation notification: {error:#}"),
                ),
            }
        }
    }

    pub(crate) fn set_run_control(&mut self, control: RunControl, bin: Option<PathBuf>) {
        self.run_control = Some(control);
        self.control_bin = bin;
    }

    pub(crate) fn launch_environment(
        &self,
    ) -> std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString> {
        self.provider_environment
            .clone()
            .unwrap_or_else(|| std::env::vars_os().collect())
    }

    pub(crate) fn codex_session_root(&self) -> Option<PathBuf> {
        let Some(env) = &self.provider_environment else {
            return crate::codex_catalog::root();
        };
        crate::codex_launch::config_root(|key| get_var(env, key))
    }

    fn resolved_dsh_session_root(&self) -> Option<PathBuf> {
        if let Some(root) = self.dsh_session_root.clone() {
            return Some(root);
        }
        dsh_history_root(self.provider_environment.as_ref())
    }

    pub(crate) fn prepare_control_fork_worktree(&mut self, session_id: &str) -> Result<()> {
        let pending: Option<(String, String, String, String, String)> = self
            .connection
            .query_row(
                "SELECT fork.operation_id, fork.submission_key, fork.source_session_id,
                    source.cwd, fork.branch_name FROM session_fork_intents AS fork
             JOIN sessions AS source ON source.id = fork.source_session_id
             WHERE fork.session_id = ? AND fork.source_provider IN ('claude-code', 'antigravity')
               AND fork.state = 'pending' AND fork.stage = 'queued' AND fork.worktree_mode = 'new'
               AND fork.branch_name IS NOT NULL AND fork.worktree_id IS NULL",
                [session_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((operation_id, submission_key, source_session_id, source_cwd, branch)) = pending
        else {
            return Ok(());
        };
        let root = self
            .fork_worktree_root
            .as_ref()
            .context("An isolated worktree root is required")?;
        let plan = crate::fork_worktree::ForkWorktreePlan::reserve(
            ForkIdentity {
                operation_id: operation_id.clone(),
                submission_key,
                source_session_id,
                session_id: session_id.into(),
            },
            Path::new(&source_cwd),
            NewWorktree {
                path: root.join(format!("fork-{session_id}")),
                isolation_root: root.clone(),
                branch,
                worktree_id: format!("fork-{session_id}"),
                execution_context_id: format!("fork-context-{session_id}"),
            },
            &[],
        )?;
        // This preparation runs to completion on the serialized owner. The
        // plan rolls back its owned checkout if the durable binding fails.
        let lease = ForkLease {
            operation_id,
            token: uuid::Uuid::new_v4(),
            fence: 1,
        };
        plan.execute(
            &lease,
            |_, _| Ok(()),
            |binding, _| {
                self.fork_setup
                    .as_ref()
                    .map_or(Ok(()), |setup| setup(&binding.cwd))
            },
            |binding, _| {
                let time = now();
                let metadata = command(
                    format!("control-fork-worktree:{session_id}"),
                    "session.fork-worktree-bound",
                    binding.worktree_id.clone(),
                );
                let commit = canvas::bind_control_fork_worktree(
                    &mut self.connection,
                    &metadata,
                    session_id,
                    &core_worktree(binding)?,
                    time,
                )?;
                self.pending.push(OwnerEvent::Domain(commit));
                Ok(())
            },
        )?;
        Ok(())
    }

    pub(crate) fn pending_codex_fork(
        &self,
        session_id: &str,
    ) -> Result<Option<canvas::NativeFork>> {
        canvas::native_codex_fork(&self.connection, session_id)
    }

    pub(crate) fn launch_codex_fork(
        &mut self,
        session_id: &str,
        terminal: matou_native_terminal::TerminalOptions,
        data_root: &Path,
        activity: LaunchActivity,
    ) -> Result<()> {
        let record = self
            .pending_codex_fork(session_id)?
            .context("Codex Fork intent unavailable")?;
        let handoff = record.submission_key.starts_with(HANDOFF_FORK_KEY_PREFIX);
        if handoff {
            let binding = self
                .native_handoff_source_for_submission(&record.source_session_id, "codex")?
                .map_err(|reason| anyhow::anyhow!("Codex handoff cannot fork the source: {reason}"))?;
            ensure!(
                binding.provider_session_id == record.source_provider_session_id,
                "The Codex handoff source conversation changed"
            );
        }
        let identity = ForkIdentity {
            operation_id: record.operation_id,
            submission_key: record.submission_key.clone(),
            source_session_id: record.source_session_id.clone(),
            session_id: session_id.to_owned(),
        };
        let continuing = self.codex_forks.get_mut(&record.submission_key).is_some();
        let (source_cwd, mut binding) = matou_native_core::fork_source::accepted_binding(
            &self.connection,
            &record.source_session_id,
            "codex",
            &record.source_provider_session_id,
            record.lease_fence > 0,
        )?;
        if !continuing {
            let home = self
                .codex_session_root()
                .ok_or(matou_native_core::fork_source::ForkDisabledReason::HistoryMissing)?;
            // Permission belongs to the accepted Fork, including after an owner restart.
            binding.metadata["permissionMode"] = json!(record.permission_mode);
            let bound = record.worktree.map(|binding| WorktreeBinding {
                identity: identity.clone(),
                worktree_id: binding.id,
                execution_context_id: binding.execution_context_id,
                repository_root: binding.repository_root.into(),
                cwd: binding.cwd.into(),
                branch: binding.branch,
                base_revision: binding.base_revision,
            });
            let target = if record.worktree_mode == "new" && bound.is_none() {
                let root = self
                    .fork_worktree_root
                    .as_ref()
                    .context("An isolated worktree root is required")?;
                CodexForkTarget::NewWorktree(NewWorktree {
                    path: root.join(format!("fork-{session_id}")),
                    isolation_root: root.clone(),
                    branch: record.branch_name.unwrap_or_else(|| {
                        matou_native_core::git_repo::create_git_branch_name(
                            &record.display_name,
                            session_id,
                        )
                    }),
                    worktree_id: format!("fork-{session_id}"),
                    execution_context_id: format!("fork-context-{session_id}"),
                })
            } else {
                CodexForkTarget::Current
            };
            self.codex_forks
                .accept(
                    identity,
                    CodexForkSource {
                        provider: "codex",
                        cwd: Path::new(&source_cwd),
                        codex_home: &home,
                        binding: &binding,
                    },
                    target,
                    &[],
                )?
                .resume_persisted(record.lease_fence.try_into()?, bound)?;
        }

        let environment = self.launch_environment();
        let access = self.subscription_access();
        let commit = std::cell::RefCell::new((&mut self.connection, &mut self.pending));
        let save = |stage, lease: &ForkLease, binding: Option<&WorktreeBinding>| -> Result<()> {
            let stage = match stage {
                ForkStage::CreatingWorktree => "creating-worktree",
                ForkStage::ApplyingSetup => "applying-setup",
                ForkStage::BindingSession => "binding-session",
                ForkStage::RestoringProvider => "restoring-provider",
                ForkStage::StartingWindow => "starting-window",
                _ => anyhow::bail!("Invalid Codex Fork checkpoint"),
            };
            let token = lease.token.to_string();
            let lease = native_fork_lease(lease, &token, &self.generation)?;
            let binding = binding.map(core_worktree).transpose()?;
            let cmd = format!("fork-{token}-{stage}");
            let mut state = commit.borrow_mut();
            let result = canvas::checkpoint_codex_fork(
                state.0,
                &command(cmd.clone(), "session.fork-progress", cmd),
                session_id,
                &lease,
                stage,
                binding.as_ref(),
                now(),
            )?;
            state.1.push(OwnerEvent::Domain(result));
            Ok(())
        };
        let prepared = self
            .codex_forks
            .get_mut(&record.submission_key)
            .context("Codex Fork intent lost")?
            .begin_with_access(
                continuing,
                CodexForkSettings {
                    data_root,
                    environment,
                    cols: terminal.cols,
                    rows: terminal.rows,
                },
                access.as_ref(),
                |stage, lease| save(stage, lease, None),
                |binding, _| {
                    self.fork_setup
                        .as_ref()
                        .map_or(Ok(()), |setup| setup(&binding.cwd))
                },
                |binding, lease| save(ForkStage::RestoringProvider, lease, Some(binding)),
            )?;
        let mut launch = prepared.launch;
        if handoff {
            // Recent Codex builds defer SessionStart until the first user turn.
            // Its terminal title identifies the thread before that first turn.
            let fork = launch.argv.len() - 2;
            launch.argv.splice(
                fork..fork,
                ["-c".into(), r#"tui.terminal_title=["thread-id"]"#.into()],
            );
        }
        let stored = self
            .session(session_id)?
            .context("Codex Fork child unavailable")?;
        ensure!(
            Path::new(&stored.cwd).canonicalize()? == launch.cwd.canonicalize()?,
            "Codex Fork checkout differs from the persisted environment"
        );
        launch.cwd = PathBuf::from(&stored.cwd);
        let mut metadata = json!({
            "provider": "codex", "cwd": launch.cwd, "permissionMode": prepared.permission_mode,
        });
        let key = if let Some(binding) = prepared.agent_binding {
            metadata
                .as_object_mut()
                .unwrap()
                .extend(binding.as_object().unwrap().clone());
            "MATOU_CODEX_ROUTE_KEY"
        } else {
            "OPENAI_API_KEY"
        };
        let secrets = launch
            .env
            .get(std::ffi::OsStr::new(key))
            .and_then(|value| value.to_str())
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .into_iter()
            .chain(prepared.search.as_ref().map(|s| s.token()))
            .collect();
        let authority = prepared.authority;
        let key = record.submission_key;
        let result = self.launch_run(
            SessionOptions {
                session_id: session_id.to_owned(),
                terminal,
                launch,
                journal: Default::default(),
                restored_history: Vec::new(),
                screen_recovery: None,
                collect_history: false,
            },
            false,
            "",
            Some((metadata, secrets, None, None, None, None)),
            None,
            Some(SpecialLaunch::CodexFork {
                key: key.clone(),
                authority: authority.clone(),
            }),
            activity,
        );
        if let Err(error) = &result
            && let Some(intent) = self.codex_forks.get_mut(&key)
        {
            intent.fail(&authority, error, |_| Ok(()))?;
        }
        if result.is_ok() && let Some(shell) = self.shells.get_mut(session_id) {
            shell.search_router = prepared.search;
            shell.codex_router = prepared.router;
        }
        if let Some(warning) = prepared.permission_warning {
            diagnostic(&mut self.pending, session_id, warning.into());
        }
        result
    }

    pub(crate) fn fresh_sibling_session(&self, session_id: &str) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM domain_events AS event
             JOIN command_deduplication AS command ON command.command_id = event.command_id
             JOIN sessions AS session ON session.id = event.session_id
             WHERE session.id = ? AND session.status = 'created' AND session.archived_at IS NULL
               AND (
                 (event.event_type = 'session.created'
                  AND command.command_type IN (
                    'structure.create.session',
                    'hierarchy.rescue-session',
                    'hierarchy.create-agent-sibling',
                    'hierarchy.create-primary-sibling',
                    'hierarchy.import-session-text'
                  ))
                 OR (event.event_type = 'session.created'
                     AND command.command_type IN (
                       'window.bootstrap',
                       'hierarchy.create-workspace',
                       'hierarchy.create-task',
                       'hierarchy.delete-task',
                       'hierarchy.delete-session',
                       'hierarchy.create-canvas'
                     )
                     AND json_valid(event.payload_json)
                     AND COALESCE(
                       json_extract(event.payload_json, '$.kind'),
                       json_extract(event.payload_json, '$.session.kind')
                     ) IS NOT 'shell')
                 OR (event.event_type = 'session.updated'
                     AND command.command_type = 'session.reconfigure-untouched'
                     AND json_valid(event.payload_json)
                     AND json_extract(event.payload_json, '$.session.kind') IS NOT 'shell')
               )
               AND NOT EXISTS (SELECT 1 FROM session_runs WHERE session_id = session.id))",
            [session_id], |row| row.get(0),
        )?)
    }

    pub(crate) fn antigravity_binding(&self, session_id: &str) -> Result<Option<ProviderBinding>> {
        sessions::antigravity_binding(&self.connection, session_id)
    }

    pub(crate) fn verify_fork_source(&self, fork: &ClaudeFork) -> Result<(String, bool)> {
        fork.verify_source(&self.connection)
            .map(|(cwd, binding)| (cwd, binding.restore_state == "failed"))
    }

    pub(crate) fn pending_antigravity_fork(&self, session_id: &str) -> Result<Option<ClaudeFork>> {
        sessions::pending_provider_fork(&self.connection, session_id, "antigravity")
    }

    pub(crate) fn change_antigravity_restore(
        &mut self,
        session_id: &str,
        change: ClaudeRestore<'_>,
    ) -> Result<bool> {
        let mut events = Vec::new();
        let changed = self.commit_antigravity_restore(session_id, change, None, &mut events)?;
        self.pending.extend(events);
        Ok(changed)
    }

    fn commit_antigravity_restore(
        &mut self,
        session_id: &str,
        change: ClaudeRestore<'_>,
        run_id: Option<&str>,
        events: &mut Vec<OwnerEvent>,
    ) -> Result<bool> {
        let id = (self.next_id)();
        let Some(commit) = sessions::change_antigravity_restore(
            &mut self.connection,
            &command(id.clone(), "session.restore-state-changed", id),
            session_id,
            change,
            now(),
        )?
        else {
            return Ok(false);
        };
        let mut result = commit.result.clone();
        result.as_object_mut().unwrap().remove("agentNotification");
        result["result"] = json!(match change {
            ClaudeRestore::Begin(_) => "restoring",
            ClaudeRestore::Retry => "retrying",
            ClaudeRestore::Fresh => "starting-fresh",
            ClaudeRestore::Fail { .. } | ClaudeRestore::FailToStart { .. } => "restore-failed",
            ClaudeRestore::PermissionFresh | ClaudeRestore::Ready { .. } => unreachable!(),
        });
        if let Some(run_id) = run_id {
            result["runId"] = json!(run_id);
        }
        events.push(OwnerEvent::ProviderIdentity(result));
        events.push(OwnerEvent::Domain(commit));
        Ok(true)
    }

    pub(crate) fn dsh_binding(&self, session_id: &str) -> Result<Option<ProviderBinding>> {
        sessions::dsh_binding(&self.connection, session_id)
    }

    pub(crate) fn change_dsh_restore(
        &mut self,
        session_id: &str,
        change: ClaudeRestore<'_>,
    ) -> Result<bool> {
        let id = (self.next_id)();
        let Some(commit) = sessions::change_dsh_restore(
            &mut self.connection,
            &command(id.clone(), "session.dsh-restore", id),
            session_id,
            change,
            now(),
        )?
        else {
            return Ok(false);
        };
        if commit.result["restoreState"] == "failed" {
            let mut result = commit.result.clone();
            result["result"] = json!("restore-failed");
            self.pending.push(OwnerEvent::ProviderIdentity(result));
        }
        self.pending.push(OwnerEvent::Domain(commit));
        Ok(true)
    }

    pub(crate) fn egress(&self) -> &EgressMonitor {
        &self.egress
    }

    pub(crate) fn take_egress_membership_change(&mut self) -> bool {
        std::mem::take(&mut self.egress_membership_changed)
    }

    pub(crate) fn apply_egress_sample(&mut self, sample: EgressSample) -> Result<()> {
        self.update_egress(EgressUpdate::Sample, |monitor, now| {
            Ok(monitor.apply_full_sample(sample, now))
        })
    }

    pub(crate) fn exempt_egress(&mut self, family: Family) -> Result<()> {
        let effects = self
            .egress
            .override_family(family, now() as u64)
            .map_err(anyhow::Error::msg)?;
        self.apply_egress_effects(effects)
    }

    pub(crate) fn set_egress_rule_mode(&mut self, mode: RuleMode) -> Result<()> {
        self.update_egress(EgressUpdate::Rule, |monitor, now| {
            Ok(monitor.set_rule_mode(mode, now))
        })
    }

    pub(crate) fn set_egress_protection(&mut self, enabled: bool) -> Result<()> {
        self.update_egress(EgressUpdate::Protection, |monitor, now| {
            Ok(monitor.set_protection(enabled, now))
        })
    }

    pub(crate) fn accept_egress_baseline(&mut self, family: Family) -> Result<()> {
        self.update_egress(EgressUpdate::Rule, |monitor, now| {
            monitor
                .accept_current(family, now)
                .map_err(anyhow::Error::msg)
        })
    }

    fn update_egress(
        &mut self,
        kind: EgressUpdate,
        update: impl FnOnce(&mut EgressMonitor, u64) -> Result<Vec<SessionEffect>>,
    ) -> Result<()> {
        let time = now();
        // Publish session effects only after the settings they depend on are durable.
        let mut monitor = self.egress.clone();
        let effects = update(&mut monitor, time as u64)?;
        let rule = (kind == EgressUpdate::Rule || monitor.rule() != self.egress.rule())
            .then_some(monitor.rule());
        let protection = (kind == EgressUpdate::Protection).then_some(monitor.protection_enabled());
        if (rule.is_some() || protection.is_some()) && !self.control_is_read_only()? {
            egress_probe::save_settings(&mut self.connection, rule, protection, time)?;
        }
        self.egress = monitor;
        self.apply_egress_effects(effects)
    }

    fn apply_egress_effects(&self, effects: Vec<SessionEffect>) -> Result<()> {
        let blocked = egress_probe::FAMILIES
            .into_iter()
            .filter(|family| self.egress.assert_target_allowed(Some(*family)).is_err())
            .fold(0, |mask, family| mask | (1 << family as u8));
        self.blocked_gateway_families
            .store(blocked, Ordering::Release);
        let mut first_error = None;
        for effect in effects {
            let (id, frozen) = match effect {
                SessionEffect::Freeze(id) => (id, true),
                SessionEffect::Thaw(id) => (id, false),
            };
            if let Some(shell) = self
                .shells
                .get(&id)
                .filter(|shell| !shell.ended && !shell.retiring)
                && let Err(error) = shell.worker.set_egress_frozen(frozen)
            {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    #[cfg(test)]
    pub(crate) fn agent_hud(&mut self, session_id: &str, data_root: &Path) -> Result<Value> {
        self.agent_hud_for_window(session_id, data_root, false)
    }

    pub(crate) fn agent_hud_for_window(
        &mut self,
        session_id: &str,
        data_root: &Path,
        foreground: bool,
    ) -> Result<Value> {
        if let Some(card) = self.conversation_cards.get_mut(session_id) {
            return Ok(card.conversation_hud(data_root).unwrap_or(Value::Null));
        }
        let Some(shell) = self
            .shells
            .get_mut(session_id)
            .filter(|shell| !shell.ended && !shell.retiring)
        else {
            return Ok(Value::Null);
        };
        let git_cwd = shell.live_git_cwd().map(Path::to_path_buf);
        let Some(hook) = shell.hook.as_mut() else {
            return Ok(Value::Null);
        };
        let rows = hook
            .claude_projects
            .as_deref()
            .zip(hook.claude_transcript.as_deref())
            .and_then(|(root, transcript)| read_hud_transcript(root, transcript))
            .unwrap_or_default();
        let locale =
            sessions::current_interface_locale(sessions::read_locale_preference(data_root));
        let teammates = project_teammates(&shell.run_id, session_id, &rows, locale);
        let time = now() as f64;
        let cwd = PathBuf::from(
            hook.hud
                .cwd()
                .filter(|cwd| Path::new(cwd).is_absolute())
                .unwrap_or(&shell.cwd),
        );
        refresh_hud_config(
            &mut hook.hud, &mut hook.hud_config, hook.profile, cwd,
            hook.claude_projects.as_deref(), hook.codex.as_ref().and_then(|c| c.home()),
            &hook.antigravity_config, true,
        );
        if let Some((root, reader)) = &mut hook.external_agents {
            hook.hud.set_external_agents(reader.read(root, time));
        }
        let agents = hook
            .codex
            .as_ref()
            .map(|codex| codex.hud_agents(time))
            .unwrap_or_default();
        let (context_percent, context_used, context_window) =
            hook.observe_context_usage(shell.gateway.as_ref());
        let mut hud = json!(hook.hud.snapshot_with_agents(time, agents));
        if let Some(gateway) = shell.gateway.as_ref() {
            let (model_id, model_label) = hook.hud.raw_model_candidates();
            if let Some(source) = model_id.and_then(|id| gateway.footer_usage_source(id)) {
                hud["subscriptionRemaining"] = self.footer_usage.read(source, foreground);
            }
            if let Some(resolved) = hook.claude_model_statusline.as_ref()
                .filter(|(selector,_)| selector.starts_with("matou-role/"))
                .and_then(|(selector,_)|gateway.resolve_hud_model(Some(selector),None))
                .or_else(||gateway.resolve_hud_model(model_id, model_label)) {
                hud["model"] = json!(resolved);
            }
        }
        if let Some(source) = hook.direct_footer_source.clone() {
            hud["subscriptionRemaining"] = self.footer_usage.read(source, foreground);
        }
        if let Some(percent) = context_percent {
            hud["contextPercent"] = json!(percent.round());
        } else if let Some(hud) = hud.as_object_mut() {
            hud.remove("contextPercent");
        }
        if let Some(window) = context_window {
            hud["contextWindowSize"] = json!(window);
        }
        if let Some(used) = context_used
            && context_window.is_some()
        {
            hud["contextUsedTokens"] = json!(used);
        }
        hud["defaultAccountUsage"] = json!(
            hook.default_claude_login
                && (hook.last_observation.is_some()
                    || hook
                        .resume
                        .as_ref()
                        .is_some_and(|resume| resume.binding_id.is_some()))
        );
        project_hud_git(&mut hud, git_cwd, &mut hook.git_status);
        project_hud_config(&mut hud, &hook.hud_config);
        if let Some(transcript) = hook.codex_footer() {
            if let (Some(hud), Value::Object(fields)) = (hud.as_object_mut(), transcript) {
                hud.extend(fields);
            }
        }
        if let Some(hot) = &hook.hot_override {
            hud["model"] = json!(hot.model);
            if hot.window > 0 {
                hud["contextWindowSize"] = json!(hot.window);
                if let Some(used) = hud["contextUsedTokens"].as_u64() {
                    hud["contextPercent"] =
                        json!(((used as f64 / hot.window as f64) * 100.0).min(100.0));
                }
            }
        }
        let mut projection = json!({
            "hud": hud,
            "teammates": teammates,
        });
        redact_hud(&mut projection, &hook.secrets);
        Ok(projection)
    }

    pub fn session_handoff_brief(
        &self,
        session_id: &str,
        data_root: &Path,
    ) -> Option<HandoffBrief> {
        self.session_handoff_brief_with_options(session_id, data_root, None, None)
    }

    fn handoff_transcript(
        &self,
        session_id: &str,
        hook: &RunHook,
    ) -> (Option<String>, Option<PathBuf>) {
        let provider_session_id = hook
            .last_observation
            .as_ref()
            .and_then(|observation| observation.identity.clone())
            .or_else(|| match hook.profile {
                LaunchProfile::ClaudeCode => self
                    .claude_binding(session_id)
                    .ok()
                    .flatten()
                    .map(|binding| binding.provider_session_id),
                LaunchProfile::Codex => self
                    .codex_binding(session_id)
                    .ok()
                    .flatten()
                    .map(|binding| binding.provider_session_id),
                LaunchProfile::Antigravity => self
                    .antigravity_binding(session_id)
                    .ok()
                    .flatten()
                    .map(|binding| binding.provider_session_id),
                LaunchProfile::Dsh => self
                    .dsh_binding(session_id)
                    .ok()
                    .flatten()
                    .map(|binding| binding.provider_session_id),
                LaunchProfile::Shell => None,
            });
        let transcript_path = match hook.profile {
            LaunchProfile::ClaudeCode => hook.claude_transcript.clone(),
            LaunchProfile::Codex => hook.codex.as_ref().and_then(|run| run.transcript_path()),
            LaunchProfile::Antigravity => hook
                .antigravity
                .as_ref()
                .and_then(Self::antigravity_transcript_for_session),
            LaunchProfile::Dsh => provider_session_id.as_deref().and_then(|id| {
                self.dsh_session_root
                    .clone()
                    .or_else(crate::dsh_catalog::default_session_root)
                    .and_then(|root| crate::dsh_catalog::transcript_for_session(&root, id))
            }),
            LaunchProfile::Shell => None,
        };
        (provider_session_id, transcript_path)
    }

    /// The agent's own conversation file, so a colleague it dispatches work to can consult it.
    pub(crate) fn session_transcript_path(&self, session_id: &str) -> Option<PathBuf> {
        let hook = self.shells.get(session_id)?.hook.as_ref()?;
        self.handoff_transcript(session_id, hook).1
    }

    pub(crate) fn handoff_in_main_window(&self, session_id: &str) -> Result<bool> {
        Ok(!self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM session_mounts WHERE session_id = ? AND scene_window_id IS NOT NULL)",
            [session_id], |row| row.get::<_, bool>(0),
        )?)
    }

    pub(crate) fn handoff_capabilities(&self, session_id: &str) -> Result<HandoffCapabilities> {
        ensure!(
            self.handoff_in_main_window(session_id)?,
            "Handoff is available in the main window"
        );
        if self.conversation_modes.contains(session_id) {
            return Ok(HandoffCapabilities::for_path(None));
        }
        let path = self
            .shells
            .get(session_id)
            .and_then(|shell| shell.hook.as_ref())
            .and_then(|hook| self.handoff_transcript(session_id, hook).1);
        self.handoff_capabilities_for_path(session_id, path.as_deref())
    }

    fn handoff_capabilities_for_path(
        &self,
        session_id: &str,
        path: Option<&Path>,
    ) -> Result<HandoffCapabilities> {
        let mut capabilities = HandoffCapabilities::for_path(path);
        let source = self.native_handoff_source(session_id, None)?;
        capabilities.native_resume = source.is_ok();
        capabilities.native_resume_reason = source.err();
        Ok(capabilities)
    }

    fn native_handoff_source(
        &self,
        session_id: &str,
        target: Option<&str>,
    ) -> Result<std::result::Result<ForkBinding, &'static str>> {
        let Some((kind, cwd, status, binding)) =
            fork_source::current(&self.connection, session_id)?
        else {
            return Ok(Err("source-unavailable"));
        };
        if !matches!(kind.as_str(), "claude-code" | "codex") {
            return Ok(Err("unsupported-provider"));
        }
        if target.is_some_and(|target| target != kind) {
            return Ok(Err("handoff-brief-only"));
        }
        let live = self.shells.get(session_id).filter(|shell| !shell.ended);
        let pending_fork = if kind == "codex" {
            self.pending_codex_fork(session_id)?.is_some()
        } else {
            self.pending_claude_fork(session_id)?.is_some()
        };
        if pending_fork
            || binding
                .as_ref()
                .is_some_and(|binding| binding.restore_state == "restoring")
            || live.is_some_and(|shell| shell.provider_startup_pending || shell.retiring)
        {
            return Ok(Err("restoring"));
        }
        if matches!(status.as_str(), "starting" | "running" | "needs-input") {
            return Ok(Err("source-busy"));
        }
        let Some(binding) = binding else {
            return Ok(Err("no-fork-binding"));
        };
        if fork_source::disabled_reason(&kind, &status, Some(&binding)).is_some()
            || !Path::new(&cwd).is_dir()
        {
            return Ok(Err("source-not-ready"));
        }
        if let Some(shell) = live {
            let Some(hook) = &shell.hook else {
                return Ok(Err("source-boundary-unknown"));
            };
            if shell.worker.is_finished()
                || hook
                    .last_observation
                    .as_ref()
                    .and_then(|event| event.identity.as_deref())
                    != Some(binding.provider_session_id.as_str())
            {
                return Ok(Err("source-boundary-unknown"));
            }
            let hud = hook.hud.snapshot(now() as f64);
            if hook.context_guard.has_active_tool()
                || RunHook::awaiting_user(hook.context_tools(&hud))
                || matches!(
                    hud.task_status,
                    TaskStatus::Running | TaskStatus::NeedsInput
                )
            {
                return Ok(Err("source-busy"));
            }
        }
        if !matches!(status.as_str(), "idle" | "exited" | "interrupted" | "error") {
            return Ok(Err("source-boundary-unknown"));
        }
        if kind == "codex" {
            let history_available = if let Some(shell) = live {
                shell
                    .hook
                    .as_ref()
                    .and_then(|hook| hook.codex.as_ref())
                    .and_then(|codex| codex.transcript_path())
                    .is_some_and(|path| path.is_file())
            } else {
                self.codex_session_root().is_some_and(|root| {
                    crate::codex_catalog::Catalog::new(Some(root))
                        .load(&cwd, &binding.provider_session_id)
                        .is_ok()
                })
            };
            if !history_available {
                return Ok(Err("source-not-ready"));
            }
        }
        Ok(Ok(binding))
    }

    pub(crate) fn native_handoff_source_for_submission(
        &mut self,
        session_id: &str,
        target: &str,
    ) -> Result<std::result::Result<ForkBinding, &'static str>> {
        self.flush_handoff_source_hooks(session_id, target);
        self.native_handoff_source(session_id, Some(target))
    }

    pub(crate) fn prepare_session_handoff(
        &self,
        key: HandoffPreviewKey,
    ) -> Option<HandoffSnapshot> {
        if self.conversation_modes.contains(&key.session_id) {
            let card=self.conversation_cards.get(&key.session_id)?;
            let hud=card.hud.as_ref()?;
            if !card.hud_ready() || !card.binding_recorded || !self.handoff_in_main_window(&key.session_id).ok()? {
                return None;
            }
            let session=self.session(&key.session_id).ok().flatten()?;
            let busy=!matches!(card.state,EngineState::Ready{idle:true,..});
            let mut guard=hud.guard.clone();
            let window=self.continuity_window(card,busy);
            guard.include_visible_turns(window.visible());
            return Some(HandoffSnapshot{
                key, title:session.provider_title.unwrap_or(session.title),cwd:session.cwd,
                context_guard:guard, secrets:hud.secrets.clone(),provider_session_id:card.identity.clone(),
                transcript_path:None,source_busy:busy,capabilities:HandoffCapabilities::for_path(None),
            });
        }
        let session_id = &key.session_id;
        let shell = self.shells.get(session_id)?;
        let hook = shell.hook.as_ref()?;
        let session = self.session(session_id).ok().flatten()?;
        if session.kind == LaunchProfile::Shell.kind()
            || !self.handoff_in_main_window(session_id).ok()?
        {
            return None;
        }
        let (provider_session_id, transcript_path) = self.handoff_transcript(session_id, hook);
        let capabilities = self
            .handoff_capabilities_for_path(session_id, transcript_path.as_deref())
            .ok()?;
        let source_busy = self.session_source_busy(session_id, hook);
        Some(HandoffSnapshot {
            key,
            title: session.provider_title.unwrap_or(session.title),
            cwd: shell.cwd.clone(),
            context_guard: hook.context_guard.clone(),
            secrets: hook.secrets.clone(),
            provider_session_id,
            transcript_path,
            source_busy,
            capabilities,
        })
    }

    pub fn session_handoff_brief_with_options(
        &self,
        session_id: &str,
        data_root: &Path,
        target_kind: Option<&str>,
        supplement: Option<&str>,
    ) -> Option<HandoffBrief> {
        self.prepare_session_handoff(HandoffPreviewKey::new(
            session_id,
            target_kind,
            supplement,
            HandoffContentMode::Brief,
            data_root,
        ))
        .map(build_handoff_from_snapshot)
    }

    pub(crate) fn handoff_creation_receipt(
        &self,
        command: &CommandMetadata,
    ) -> Result<Option<(Value, Option<String>)>> {
        let stored: Option<(String, String)> = self.connection.query_row(
            "SELECT request_hash, response_json FROM command_deduplication WHERE command_id = ?",
            [&command.command_id], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        stored
            .map(|(hash, response)| {
                let (inputs, brief_id) = hash.split_once(':').unwrap_or((&hash, ""));
                let submitted_inputs = command.request_hash.split(':').next().unwrap_or_default();
                ensure!(
                    inputs == submitted_inputs,
                    "Handoff operation ID was used with different inputs"
                );
                let response: Value = serde_json::from_str(&response)?;
                let created = if command.command_type == HANDOFF_FORK_COMMAND {
                    hierarchy::read_created_path(
                        &self.connection,
                        response["sessionId"].as_str().context("Handoff fork has no session ID")?,
                    )?
                } else {
                    response["created"].clone()
                };
                Ok((created, (!brief_id.is_empty()).then(|| brief_id.into())))
            })
            .transpose()
    }

    pub(crate) fn handoff_in_canvas(&self, session_id: &str, scene_id: &str) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM session_mounts WHERE session_id = ? AND scene_id = ?
                AND scene_node_id IS NOT NULL AND scene_window_id IS NULL
            )",
            [session_id, scene_id],
            |row| row.get::<_, bool>(0),
        )?)
    }

    pub(crate) fn handoff_delivery_receipt(&self, session_id: &str) -> Result<HandoffPhase> {
        let state: Option<String> = self.connection.query_row(
            "SELECT json_extract(response_json, '$') FROM command_deduplication WHERE command_id = ?",
            [format!("host-rescue-prompt:{session_id}")], |row| row.get(0),
        ).optional()?;
        Ok(match state.as_deref() {
            None => HandoffPhase::CardCreated,
            Some("completed") => HandoffPhase::Delivered,
            Some("unsent") => HandoffPhase::NotSent,
            // A previous owner may have written part or all of the prompt.
            Some(_) => HandoffPhase::Uncertain,
        })
    }

    /// Only called for a failed launch while the prompt was still waiting.
    /// Removing that reservation lets a retry use the same card and preview.
    pub(crate) fn release_unsent_handoff(&self, session_id: &str) -> Result<bool> {
        Ok(self.connection.execute(
            "DELETE FROM command_deduplication WHERE command_id = ?
             AND command_type = 'rescue.prompt.delivery' AND response_json IN (?, ?)",
            params![
                format!("host-rescue-prompt:{session_id}"),
                json!("uncertain").to_string(),
                json!("unsent").to_string()
            ],
        )? == 1)
    }

    pub(crate) fn handoff_fork_state(&self, session_id: &str) -> Result<Option<String>> {
        Ok(self.connection.query_row(
            "SELECT state FROM session_fork_intents WHERE session_id = ?
             AND source_provider IN ('claude-code', 'codex')
             AND substr(submission_key, 1, length(?2)) = ?2",
            params![session_id, HANDOFF_FORK_KEY_PREFIX], |row| row.get(0),
        ).optional()?)
    }

    fn session_source_busy(&self, session_id: &str, hook: &RunHook) -> bool {
        let status = self
            .connection
            .query_row(
                "SELECT work_status FROM sessions WHERE id = ? AND archived_at IS NULL",
                [session_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten();
        source_busy_for_state(
            status.as_deref(),
            hook.context_session_ended,
            hook.context_guard.has_active_tool(),
            hook.hud
                .snapshot(
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0., |elapsed| elapsed.as_millis() as f64),
                )
                .task_status,
        )
    }

    pub(crate) fn rescue_terminal(&self, session_id: &str, native: bool) -> Option<&str> {
        let shell = self.shells.get(session_id)?;
        let hook = shell.hook.as_ref()?;
        if !shell.emitted_output
            || shell.provider_startup_pending
            || !hook.rescue_ready
            || shell.worker.is_finished()
        {
            return None;
        }
        if native {
            let confirmed = match hook.profile {
                LaunchProfile::ClaudeCode => hook.resume.as_ref().is_some_and(|resume| {
                    resume.binding_id.is_none()
                        && resume.expected_id.is_some()
                        && resume.rebuild_parent.is_none()
                }),
                LaunchProfile::Codex => {
                    hook.codex_handoff
                        .as_ref()
                        .is_some_and(|startup| startup.confirmed)
                        && !hook.context_session_ended
                }
                _ => false,
            };
            if !confirmed {
                return None;
            }
        }
        self.control_terminal(session_id).map(|(run, _)| run)
    }

    pub(crate) fn can_create_agent_sibling(&self, id: &str) -> bool {
        self.conversation_cards.get(id).is_some_and(|card| {
            matches!(card.state, EngineState::Ready { .. }) && !card.gate.locked()
                && !card.continuation.replacing() && !card.composer.permission_locked()
        })
    }

    pub(crate) fn create_agent_sibling(
        &mut self,
        command: &CommandMetadata,
        input: &canvas::CreateShellSiblingInput,
        ids: &canvas::CanvasIds,
        messages: &canvas::CanvasMessages<'_>,
        resume: Option<&(String, String)>,
        branch: Option<&str>,
        checkout: Option<PreparedBranch>,
    ) -> Result<Value> {
        let session = self
            .session(&input.source_session_id)?
            .filter(|s| s.archived_at.is_none())
            .context("Session does not exist")?;
        ensure!(branch.is_none() || resume.is_none(), "不能同时载入和创建分支。");
        let provider = resume.map_or(session.kind.as_str(), |(provider, _)| provider.as_str());
        let kind = match provider {
            "claude-code" => LaunchProfile::ClaudeCode,
            "codex" => LaunchProfile::Codex,
            "antigravity" => LaunchProfile::Antigravity,
            "dsh" => LaunchProfile::Dsh,
            _ => anyhow::bail!("No handoff for a Shell session"),
        };
        let mut directory = checkout
            .as_ref()
            .map(|job| core_worktree(&job.binding))
            .transpose()?;
        let mut isolated_session_cwd = None;
        if let (Some(job), Some(dir)) = (&checkout, &mut directory) {
            let candidate = if job.relative_cwd.as_os_str().is_empty() {
                job.binding.cwd.clone()
            } else {
                let sub = job.binding.cwd.join(&job.relative_cwd);
                if sub.is_dir() {
                    sub
                } else {
                    job.binding.cwd.clone()
                }
            };
            if candidate != job.binding.cwd
                && let Some(utf8) = candidate.to_str()
            {
                dir.session_cwd = Some(utf8.to_owned());
            }
            isolated_session_cwd = Some(candidate);
        }
        let initial_options = if let (Some(job), Some(directory)) = (&checkout, &directory) {
            ensure!(
                resume.is_none()
                    && branch == Some(job.binding.identity.submission_key.as_str())
                    && job.binding.identity.source_session_id == input.source_session_id
                    && job.binding.identity.session_id == ids.session_id,
                "工作树和会话来源不符。"
            );
            job.binding.verify()?;
            for path in [Path::new(&session.cwd), job.binding.cwd.as_path()] {
                let repo = git2::Repository::discover(path)?;
                ensure!(
                    repo.head()?.peel_to_commit()?.id().to_string() == job.binding.base_revision,
                    "创建期间 Git 提交已变化，请重新确认。"
                );
            }
            Some(canvas::SiblingStart::Isolated(directory))
        } else if let Some((_, native_id)) = resume {
            // A live session already owns its writer. Return to that card,
            // including across canvases, without launching another process.
            let mut owners =
                sessions::catalog_binding_owners(&self.connection, provider, &[native_id])?;
            if owners.is_empty()
                && let Some((id, title)) = self
                    .imported_cards(provider, &session.cwd)?
                    .remove(native_id)
            {
                owners.push((native_id.clone(), id, title));
            }
            ensure!(
                owners.len() <= 1,
                "这条历史关联了多张卡片，请先检查原会话。"
            );
            if let Some((_, target, _)) = owners.first() {
                let scene: String = self
                    .connection
                    .query_row(
                        "SELECT m.scene_id FROM session_canvas_memberships m
                       JOIN scenes ON scenes.id = m.scene_id
                      WHERE m.session_id = ?1 AND scenes.archived_at IS NULL
                      ORDER BY m.scene_id = ?2 DESC LIMIT 1",
                        rusqlite::params![target, input.scene_id],
                        |row| row.get(0),
                    )
                    .context("原卡片已不在画布中，请刷新后重试。")?;
                return self.focus_session(
                    &input.window_id,
                    &scene,
                    target,
                    input.now,
                    "无法定位原会话",
                );
            }
            Some(canvas::SiblingStart::Resume(native_id))
        } else if command.command_type == "hierarchy.create-agent-sibling"
            && session.kind == "codex"
        {
            let source = self
                .conversation_cards
                .get(&input.source_session_id)
                .context("请先打开原会话。")?;
            Some(canvas::SiblingStart::Options(composer::sibling_settings(
                source,
            )?))
        } else {
            None
        };
        let profile = canvas::SessionSiblingProfile {
            kind,
            cwd: Some(&session.cwd),
            initial_options,
        };
        let marker = if let Some(ticket) = branch {
            let source = &input.source_session_id;
            let mut cut = self.take_offer(source,checkout.as_ref().map_or(ticket,|job|&job.original))?;
            ensure!(cut.purpose == conversation::continuation::Purpose::Branch
                && cut.cwd == Path::new(&session.cwd), "分支来源已变化。");
            if let Some(job)=&checkout{
                ensure!(!cut.rows.is_empty(),"没有可交接的文字。");
                // Provider history and permissions belong to the original
                // directory. Only the quoted conversation can cross to a new one.
                cut.checkpoint = None;
                cut.cwd = isolated_session_cwd
                    .clone()
                    .unwrap_or_else(|| job.binding.cwd.clone());
            }
            let root = self.conversation_cards[source].continuation.branch_root()?;
            let mut record = ConversationModeRecord {
                conversation_mode: ConversationMode::Conversation,
                manual_override: ConversationMode::agent_launch_mode(&root)
                    != ConversationMode::Conversation,
                ..Default::default()
            };
            record.continuations.start(cut);
            record.save(&root, &ids.session_id)?;
            Some(conversation_mode_path(&root,&ids.session_id))
        } else if let Some(source) = self.conversation_cards.get(&input.source_session_id)
            && let Ok(root) = source.continuation.branch_root()
            && ConversationMode::agent_launch_mode(&root) != ConversationMode::Conversation
        {
            let record = ConversationModeRecord {
                conversation_mode: ConversationMode::Conversation,
                manual_override: true,
                ..Default::default()
            };
            record.save(&root, &ids.session_id)?;
            Some(conversation_mode_path(&root, &ids.session_id))
        } else {None};
        let created = canvas::create_session_sibling(
            &mut self.connection,
            command,
            input,
            ids,
            messages,
            input.now,
            &profile,
        );
        if created.is_err() && let Some(path) = marker { let _ = std::fs::remove_file(path); }
        if created.is_ok() && let Some(job)=checkout{job.accept();}
        created
    }

    pub(crate) fn codex_handoff_waiting_for_trust(&self, session_id: &str) -> bool {
        self.shells.get(session_id).is_some_and(|shell| {
            !shell.ended
                && !shell.retiring
                && !shell.worker.is_finished()
                && shell.hook.as_ref().is_some_and(|hook| {
                    hook.codex_handoff
                        .as_ref()
                        .is_some_and(|startup| startup.waiting_for_trust)
                })
        })
    }

    pub(crate) fn is_codex_handoff_run(&self, session_id: &str) -> bool {
        self.shells
            .get(session_id)
            .and_then(|shell| shell.hook.as_ref())
            .is_some_and(|hook| hook.codex_handoff.is_some())
    }

    /// Resolve only a mounted root card in the selected, still available
    /// workspace. A checkout, detached child or stale path cannot be used
    /// as an implicit destination. The source graph stays untouched.
    fn project_handoff_target(&self, workspace: &str, expected: &str) -> Result<(String, String)> {
        let path = Path::new(expected);
        ensure!(
            path.is_absolute()
                && self.workspace_path_target(workspace)? == expected
                && self
                    .workspace_path_state(workspace)?
                    .is_none_or(|s| s.status != "invalid")
                && matou_native_core::workspace_paths::inspect(path).is_empty(),
            "目标工作空间已变更或不可访问。"
        );
        self.connection.query_row(
             "SELECT m.scene_id,s.id FROM sessions s
              JOIN tasks t ON t.id=s.task_id
              JOIN session_canvas_memberships m ON m.session_id=s.id
              JOIN scenes sc ON sc.id=m.scene_id AND sc.task_id=t.id
              JOIN session_mounts sm ON sm.scene_id=sc.id AND sm.session_id=s.id
              JOIN execution_contexts c ON c.id=s.execution_context_id
              WHERE t.workspace_id=?1 AND s.cwd=?2 AND c.workspace_id=?1 AND c.cwd=?2
                AND c.kind='plain-directory' AND c.archived_at IS NULL
                AND sm.scene_window_id IS NULL AND sm.scene_node_id IS NOT NULL
                AND s.archived_at IS NULL AND t.archived_at IS NULL AND sc.archived_at IS NULL
                AND NOT EXISTS(SELECT 1 FROM session_relations_current r
                    WHERE r.from_session_id=s.id AND r.relation_kind IN ('derived-from','forked-from'))
              ORDER BY t.last_opened_at DESC,s.last_activity_at DESC,sc.id,s.id LIMIT 1",
             rusqlite::params![workspace,expected],|r|Ok((r.get(0)?,r.get(1)?)))
             .context("请先在目标工作空间打开一个使用项目根目录的画布。")
    }

    /// The UI handoff stops at an editable draft. Persist it before making
    /// the card visible. Never route this action through PTY startup or
    /// transfer an approval policy to another provider.
    pub(crate) fn create_handoff_draft(
        &mut self, command:&CommandMetadata, input:&canvas::CreateShellSiblingInput,
        ids:&canvas::CanvasIds, messages:&canvas::CanvasMessages<'_>, brief:&HandoffBrief,
        destination:Option<&(String,String)>,
    )->Result<Value>{
        let id=&input.source_session_id;
        let source=self.conversation_cards.get(id).context("原会话已关闭。")?;
        let root=source.continuation.branch_root()?;
        ensure!(source.hud_ready() && source.binding_recorded && !source.continuation.replacing()
            && !self.agent_view_busy() && !self.mode_switches.contains_key(id)
            && brief.source_session_id==*id && brief.provider_session_id==source.identity
            && brief.cwd.as_deref().map(Path::new)==Some(source.spec.cwd.as_path())
            && !brief.markdown.trim().is_empty(),"交接来源已变化，请重新预览。");
        let kind=parse_handoff_profile(&brief.target_kind)?;
        let current=self.session(id)?.filter(|row|row.archived_at.is_none()).context("原会话已移除。")?;
        ensure!(Path::new(&current.cwd)==source.spec.cwd,"目录已变化，请重新预览。");
        let mut target=input.clone();
        let mut path=&current.cwd;
        if let Some((workspace,expected))=destination{
            ensure!(matches!(source.state,EngineState::Ready{idle:true,waiting:false,..}) && !source.composer.busy(&source.draft)
                && !source.outbox.active() && !self.asides.contains_key(id),"请先处理原卡的当前任务或旁聊。");
            ensure!(self.session_workspace(id)?.as_deref()!=Some(workspace.as_str())
                && self.handoff_in_main_window(id)?
                && self.connection.query_row("SELECT EXISTS(SELECT 1 FROM session_canvas_memberships WHERE scene_id=? AND session_id=?)",
                     rusqlite::params![input.scene_id,id],|r|r.get::<_,bool>(0))?,
                "来源画布已变化，请重新确认。");
            let (scene,anchor)=self.project_handoff_target(workspace,expected)?;
            target.scene_id=scene;
            target.source_session_id=anchor;
            path=expected;
        }
        let profile=canvas::SessionSiblingProfile{kind,cwd:Some(path),initial_options:None};
        let record=ConversationModeRecord{
            conversation_mode:ConversationMode::Conversation,
            handoff_seed:Some(brief.markdown.clone()),
            ..Default::default()
        };
        record.save(&root,&ids.session_id)?;
        let created=canvas::create_session_sibling(&mut self.connection,command,&target,ids,messages,input.now,&profile);
        if created.is_err(){let _=std::fs::remove_file(conversation_mode_path(&root,&ids.session_id));}
        let created=created?;
        self.conversation_modes.insert(ids.session_id.clone());
        self.pending_conversation_starts.insert(ids.session_id.clone());
        Ok(created)
    }

    pub(crate) fn create_rescue_sibling(
        &mut self,
        command: &CommandMetadata,
        input: &canvas::CreateShellSiblingInput,
        ids: &canvas::CanvasIds,
        messages: &canvas::CanvasMessages<'_>,
        target_kind: Option<&str>,
    ) -> Result<Value> {
        let session = self
            .session(&input.source_session_id)?
            .filter(|s| s.archived_at.is_none())
            .context("Session does not exist")?;
        let source_kind = match session.kind.as_str() {
            "claude-code" => LaunchProfile::ClaudeCode,
            "codex" => LaunchProfile::Codex,
            "antigravity" => LaunchProfile::Antigravity,
            "dsh" => LaunchProfile::Dsh,
            _ => anyhow::bail!("No handoff for a Shell session"),
        };
        let kind = target_kind.map_or(Ok(source_kind), parse_handoff_profile)?;
        // Resolve at creation, not preview time. Retries reuse the created card.
        let source = &input.source_session_id;
        self.flush_handoff_source_hooks(source, source_kind.kind());
        let binding = self.environment_provider_binding(source, source_kind.kind())?;
        let mode = binding
            .as_ref()
            .filter(|binding| binding.resumable)
            .and_then(|binding| binding.metadata["permissionMode"].as_str())
            .or_else(|| self.fresh_provider_permission(source))
            .or_else(|| {
                // A new Claude card can be handed off before its first identity hook.
                let hook = self.shells.get(source)?.hook.as_ref()?;
                if source_kind != LaunchProfile::ClaudeCode || hook.profile != source_kind
                    || hook.last_observation.is_some()
                {
                    return None;
                }
                hook.launch_metadata["permissionMode"].as_str()
            });
        let profile = canvas::SessionSiblingProfile {
            kind,
            cwd: Some(&session.cwd),
            initial_options: mode.and_then(|mode| handoff_permission(source_kind, kind, mode))
                .map(|mode| canvas::SiblingStart::Options(json!({"permissionMode": mode}))),
        };
        canvas::create_session_sibling(
            &mut self.connection,
            command,
            input,
            ids,
            messages,
            input.now,
            &profile,
        )
    }

    // The live binding owns the current selection. Keep only the last validated
    // level for each previously visited destination, including explicit default.
    pub(crate) fn card_effort(
        &self, id: &str, agent: &str, target: &matou_native_core::provider_config::AgentTarget,
    ) -> Result<Option<Option<String>>> {
        Self::read_card_effort(&self.connection,id,agent,target)
    }

    fn read_card_effort(
        db:&Connection,id:&str,agent:&str,target:&matou_native_core::provider_config::AgentTarget,
    ) -> Result<Option<Option<String>>> {
        let key = format!("card.effort.{}", json!([id, agent, target]));
        let saved: Option<String> = db.query_row(
            "SELECT value_json FROM preferences WHERE key = ?", [key], |row| row.get(0),
        ).optional()?;
        Ok(saved.map(|v| serde_json::from_str(&v)).transpose()?)
    }

    pub(crate) fn remember_effort(
        &self, id: &str, agent: &str, target: &matou_native_core::provider_config::AgentTarget,
        effort: Option<&str>,
    ) -> Result<()> {
        Self::save_card_effort(&self.connection, id, agent, target, effort)
    }

    fn save_card_effort(
        db: &Connection, id: &str, agent: &str,
        target: &matou_native_core::provider_config::AgentTarget, effort: Option<&str>,
    ) -> Result<()> {
        let key = format!("card.effort.{}", json!([id, agent, target]));
        db.execute(
            "INSERT INTO preferences (key, value_json, updated_at) VALUES (?, ?, ?)
             ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json, updated_at=excluded.updated_at
             WHERE preferences.value_json <> excluded.value_json",
            params![key, json!(effort).to_string(), now()],
        )?;
        Ok(())
    }

    pub fn session(&self, id: &str) -> Result<Option<StoredSession>> {
        sessions::get_session(&self.connection, id)
    }
    pub fn runs(&self, id: &str) -> Result<Vec<SessionRun>> {
        sessions::list_runs(&self.connection, id)
    }
    pub(crate) fn handoff_source(session_id: &str, brief: &HandoffBrief) -> HandoffSource {
        HandoffSource {
            source_session_id: session_id.to_owned(),
            source_title: brief.session_name.clone().unwrap_or_default(),
            source_used_tokens: brief.source_used_tokens,
            source_context_percent: brief.context_percent,
        }
    }

    pub(crate) fn show_handoff_source(&mut self, session_id: String, source: HandoffSource) {
        self.handoff_sources.insert(session_id, source);
        self.context_cards_changed = true;
    }

    pub(crate) fn context_user_submitted(&mut self, session_id: &str) {
        self.context_cards_changed |= self.handoff_sources.remove(session_id).is_some();
    }

    pub fn graph(&self, scene_id: &str, window_id: Option<&str>) -> Result<Value> {
        let mut graph = session_graph::project_scene_graph(&self.connection, scene_id, window_id)?;
        graph["codexForkWorktreeAvailable"] =
            json!(self.fork_worktree_root.as_deref().is_some_and(Path::is_dir));
        let focused = graph["focusedSessionId"].as_str().map(str::to_owned);
        if let Some(nodes) = graph["nodes"].as_array_mut() {
            for node in nodes {
                if let Some(id) = node["sessionId"].as_str().map(str::to_owned) {
                    if let Some(source) = self.handoff_sources.get(&id) {
                        node["handoffSource"] = json!(source);
                    }
                }
                if node["environment"]["kind"] == "worktree"
                    && node["environment"]["state"] == "ready"
                    && node["environment"]["path"]
                        .as_str()
                        .is_some_and(|path| !Path::new(path).is_dir())
                {
                    node["environment"]["state"] = json!("missing");
                    node["environment"]["error"] = json!("path-missing");
                }
                if let Some(id) = focused.as_deref()
                    && node["sessionId"].as_str() == Some(id)
                {
                    let shell = self
                        .shells
                        .get(id)
                        .filter(|shell| !shell.ended && !shell.retiring);
                    let bound = [&node["environment"]["path"], &node["worktree"]["path"]]
                        .into_iter()
                        .filter_map(Value::as_str)
                        .map(Path::new)
                        .find(|path| path.is_absolute());
                    let cwd = shell
                        .and_then(RunningShell::live_git_cwd)
                        .or_else(|| {
                            node["cwd"]
                                .as_str()
                                .map(Path::new)
                                .filter(|path| path.is_absolute())
                        })
                        .or(bound);
                    if let Some(cwd) = cwd {
                        let git = if let Some(head) = git_repo::current_head(cwd) {
                            let same_directory = bound.is_some_and(|bound| {
                                bound == cwd
                                    || cwd.canonicalize().ok().is_some_and(|canonical| {
                                        bound.canonicalize().is_ok_and(|path| path == canonical)
                                    })
                            });
                            let dirty = if same_directory {
                                node["git"]["dirty"].as_bool().unwrap_or(false)
                            } else {
                                shell
                                    .and_then(|shell| shell.hook.as_ref())
                                    .and_then(|hook| hook.git_status.as_ref())
                                    .filter(|(path, at, _)| {
                                        path == cwd && at.elapsed() < Duration::from_secs(2)
                                    })
                                    .map(|(_, _, dirty)| *dirty)
                                    .or_else(|| git_repo::is_dirty(cwd))
                                    .unwrap_or(false)
                            };
                            Some(match head {
                                Head::Branch(branch) => json!({
                                    "cwd": cwd, "state": "ready", "branch": branch, "dirty": dirty,
                                }),
                                Head::Detached(revision) => json!({
                                    "cwd": cwd, "state": "ready", "detachedHead": revision, "dirty": dirty,
                                }),
                            })
                        } else {
                            node["git"].is_object().then(
                                || json!({"cwd": cwd, "state": "unavailable", "dirty": false}),
                            )
                        };
                        if let Some(git) = git {
                            node["git"] = git;
                        }
                    }
                }
            }
        }
        Ok(graph)
    }

    pub(crate) fn notification_scene_id(
        &self,
        window_id: &str,
        session_id: &str,
    ) -> Result<Option<String>> {
        // FocusSession accepts the session's canvas membership. Among eligible
        // mounts prefer the latest activation, then the newest mount.
        Ok(self.connection.query_row(
            "SELECT mount.scene_id FROM session_mounts mount
             JOIN session_canvas_memberships member
               ON member.session_id = mount.session_id AND member.scene_id = mount.scene_id
             JOIN sessions ON sessions.id = mount.session_id AND sessions.archived_at IS NULL
             JOIN scenes ON scenes.id = mount.scene_id AND scenes.archived_at IS NULL
             LEFT JOIN window_scene_focus focus ON focus.scene_id = mount.scene_id AND focus.window_id = ?1
             WHERE mount.session_id = ?2
             ORDER BY focus.updated_at DESC, mount.created_at DESC, mount.id DESC LIMIT 1",
            params![window_id, session_id],
            |row| row.get(0),
        ).optional()?)
    }

    pub(crate) fn scene_workspace_session_counts(
        &self,
        scene_id: &str,
    ) -> Result<HashMap<String, i64>> {
        cards::scene_workspace_session_counts(&self.connection, scene_id)
    }

    pub fn hierarchy(&self, window_id: &str) -> Result<HierarchyResult> {
        hierarchy::read_hierarchy(&self.connection, window_id)
    }

    pub fn scenes(&self, task_id: &str) -> Result<Vec<Scene>> {
        hierarchy::list_scenes(&self.connection, task_id)
    }

    pub fn task_activity(&self) -> Result<Vec<tasks::TaskActivity>> {
        tasks::list_task_activity(&self.connection)
    }

    pub fn tasks(&self, window_id: &str, workspace_id: &str) -> Result<Vec<Task>> {
        tasks::list_tasks(&self.connection, window_id, workspace_id)
    }

    pub fn workspace_path_states(
        &self,
    ) -> Result<Vec<matou_native_core::workspace_paths::WorkspacePathState>> {
        matou_native_core::workspace_paths::list(&self.connection)
    }
    pub fn workspace_path_state(
        &self,
        workspace_id: &str,
    ) -> Result<Option<matou_native_core::workspace_paths::WorkspacePathState>> {
        matou_native_core::workspace_paths::get(&self.connection, workspace_id)
    }
    pub fn workspace_path_target(&self, workspace_id: &str) -> Result<String> {
        matou_native_core::workspace_paths::target(&self.connection, workspace_id)
    }
    pub(crate) fn last_workspace_validation_generation(&self, workspace_id: &str) -> Result<i64> {
        // Relinking deletes the current row. Receipts still include any generations
        // written by older runtimes between path change events.
        Ok(self.connection.query_row(
            "SELECT CASE WHEN EXISTS (
                SELECT 1 FROM domain_events
                WHERE aggregate_type = 'workspace' AND aggregate_id = ?1
                  AND event_type = 'workspace.path-status-changed'
             ) THEN (
                SELECT COALESCE(MAX(json_extract(response_json, '$.validationGeneration')), 0)
                FROM command_deduplication
                WHERE command_type = 'workspace.validate-path'
                  AND substr(request_hash, 1, length(?1) + 1) = ?1 || ':'
             ) ELSE 0 END",
            [workspace_id],
            |row| row.get(0),
        )?)
    }
    pub fn workspace_path_poll_targets(&self) -> Result<Vec<String>> {
        matou_native_core::workspace_paths::poll_targets(&self.connection)
    }
    pub fn session_workspace(&self, session_id: &str) -> Result<Option<String>> {
        matou_native_core::workspace_paths::session_workspace(&self.connection, session_id)
    }
    pub fn commit_workspace_path(
        &mut self,
        state: &matou_native_core::workspace_paths::WorkspacePathState,
    ) -> Result<()> {
        let command_id = format!("workspace-path-{}", (self.next_id)());
        matou_native_core::workspace_paths::commit(&mut self.connection, command_id, state, now())?;
        Ok(())
    }

    pub fn workspaces(&self) -> Result<Vec<Workspace>> {
        workspaces::list_workspaces(&self.connection)
    }

    pub fn create_workspace(
        &mut self,
        command: &CommandMetadata,
        input: &workspaces::CreateWorkspaceInput,
        ids: &HierarchyIds,
        committed_at: i64,
    ) -> Result<Value> {
        self.create_workspace_with_profile(command, input, ids, LaunchProfile::Shell, committed_at)
    }

    pub fn create_workspace_with_profile(
        &mut self,
        command: &CommandMetadata,
        input: &workspaces::CreateWorkspaceInput,
        ids: &HierarchyIds,
        initial_profile: LaunchProfile,
        committed_at: i64,
    ) -> Result<Value> {
        workspaces::create_workspace_with_profile(
            &mut self.connection,
            command,
            input,
            ids,
            "默认",
            initial_profile,
            committed_at,
        )
    }

    pub fn select_workspace(
        &mut self,
        input: &workspaces::SelectWorkspaceInput,
    ) -> Result<HierarchyResult> {
        workspaces::select_workspace(&mut self.connection, input)
    }

    pub fn rename_workspace(&self, input: &workspaces::RenameWorkspaceInput) -> Result<Value> {
        workspaces::rename_workspace(&self.connection, input, "工作空间名称跟随目录名称")
    }

    pub fn relink_workspace(
        &mut self,
        command: &CommandMetadata,
        input: &workspaces::RelinkWorkspaceInput,
        committed_at: i64,
    ) -> Result<Value> {
        workspaces::relink_workspace(
            &mut self.connection,
            command,
            input,
            "默认工作空间始终指向 macOS 用户目录",
            "该目录已经属于另一个工作空间",
            committed_at,
        )
    }

    pub fn set_workspace_pinned(
        &mut self,
        command: &CommandMetadata,
        input: &workspaces::SetWorkspacePinnedInput,
        committed_at: i64,
    ) -> Result<Value> {
        workspaces::set_workspace_pinned(&mut self.connection, command, input, committed_at)
    }

    pub fn reorder_pinned_workspace(
        &mut self,
        command: &CommandMetadata,
        input: &workspaces::ReorderPinnedWorkspaceInput,
        committed_at: i64,
    ) -> Result<Value> {
        workspaces::reorder_pinned_workspace(&mut self.connection, command, input, committed_at)
    }

    pub fn remove_workspace(
        &mut self,
        command: &CommandMetadata,
        input: &workspaces::RemoveWorkspaceInput,
        committed_at: i64,
    ) -> Result<Vec<String>> {
        let result = workspaces::remove_workspace(
            &mut self.connection,
            command,
            input,
            "默认工作空间会保留在侧栏中",
            committed_at,
        )?;
        let disposed: Vec<String> = serde_json::from_value(result["disposedSessionIds"].clone())?;
        self.retire_sessions(&disposed);
        Ok(disposed)
    }

    pub fn set_card_dynamic_sort(&mut self, enabled: bool) -> Result<bool> {
        let time = now();
        let command = command(
            (self.next_id)(),
            "canvas.set-card-dynamic-sort",
            enabled.to_string(),
        );
        session_graph::set_dynamic_card_sort(&mut self.connection, &command, enabled, time, time)
    }

    pub fn set_card_sort_mode(
        &mut self,
        mode: session_graph::CardSortMode,
    ) -> Result<session_graph::CardSortMode> {
        let time = now();
        let command = command(
            (self.next_id)(),
            "canvas.set-card-sort-mode",
            serde_json::to_string(&mode)?,
        );
        session_graph::set_card_sort_mode(&mut self.connection, &command, mode, time, time)
    }

    pub fn reorder_session_cards(
        &mut self,
        scene_id: String,
        parent_session_id: Option<String>,
        ordered_session_ids: Vec<String>,
        window_id: &str,
    ) -> Result<()> {
        let input = session_graph::ReorderSessionCardsInput {
            scene_id,
            parent_session_id,
            ordered_session_ids,
            now: now(),
        };
        let command = command(
            (self.next_id)(),
            "canvas.reorder-session-cards",
            serde_json::to_string(&input)?,
        );
        session_graph::reorder_session_cards(
            &mut self.connection,
            &command,
            &input,
            Some(window_id),
            input.now,
        )?;
        Ok(())
    }

    pub fn set_session_card_width(
        &mut self,
        scene_id: String,
        session_id: String,
        custom_width: Option<f64>,
        window_id: &str,
    ) -> Result<()> {
        let input = session_graph::SetSessionCardWidthInput {
            scene_id,
            session_id,
            custom_width,
            now: now(),
        };
        let command = command(
            (self.next_id)(),
            "canvas.set-session-card-width",
            serde_json::to_string(&input)?,
        );
        session_graph::set_session_card_width(
            &mut self.connection,
            &command,
            &input,
            Some(window_id),
            input.now,
        )?;
        Ok(())
    }

    pub fn record_interaction(
        &mut self,
        session_id: &str,
        kind: &str,
        defer_ordering: bool,
    ) -> Result<Value> {
        let time = now();
        let input = session_graph::RecordInteractionInput {
            session_id: session_id.into(),
            interaction_kind: kind.into(),
            defer_ordering: Some(defer_ordering),
            now: time,
        };
        let command = command(
            (self.next_id)(),
            "session.user-interaction",
            serde_json::to_string(&input)?,
        );
        session_graph::record_interaction(
            &mut self.connection,
            &command,
            &input,
            "用户交互类型不参与会话排序",
            time,
        )
    }

    pub fn create_task(
        &mut self,
        command: &CommandMetadata,
        input: &tasks::CreateTaskInput,
        ids: &HierarchyIds,
        committed_at: i64,
    ) -> Result<Value> {
        self.create_task_with_profile(command, input, ids, LaunchProfile::Shell, committed_at)
    }

    pub fn create_task_with_profile(
        &mut self,
        command: &CommandMetadata,
        input: &tasks::CreateTaskInput,
        ids: &HierarchyIds,
        initial_profile: LaunchProfile,
        committed_at: i64,
    ) -> Result<Value> {
        tasks::create_task_with_profile(
            &mut self.connection,
            command,
            input,
            ids,
            "新事项",
            "工作区目录不可用，请先在本地恢复原路径，或移出该工作区",
            initial_profile,
            committed_at,
        )
    }

    pub fn select_task(&mut self, input: &tasks::SelectTaskInput) -> Result<HierarchyResult> {
        tasks::select_task(&mut self.connection, input)
    }

    pub fn rename_task(
        &mut self,
        command: &CommandMetadata,
        input: &tasks::RenameTaskInput,
        committed_at: i64,
    ) -> Result<Value> {
        tasks::rename_task(&mut self.connection, command, input, committed_at)
    }

    pub(crate) fn move_task_on_board(
        &mut self,
        command: &CommandMetadata,
        input: &tasks::MoveTaskOnBoardInput,
        committed_at: i64,
    ) -> Result<Value> {
        tasks::move_task_on_board(&mut self.connection, command, input, committed_at)
    }

    pub fn set_task_pinned(
        &mut self,
        command: &CommandMetadata,
        input: &tasks::SetTaskPinnedInput,
        committed_at: i64,
    ) -> Result<Value> {
        tasks::set_task_pinned(&mut self.connection, command, input, committed_at)
    }

    pub fn reorder_pinned_task(
        &mut self,
        command: &CommandMetadata,
        input: &tasks::ReorderPinnedTaskInput,
        committed_at: i64,
    ) -> Result<Value> {
        tasks::reorder_pinned_task(&mut self.connection, command, input, committed_at)
    }

    pub fn delete_task(
        &mut self,
        command: &CommandMetadata,
        input: &tasks::DeleteTaskInput,
        ids: &HierarchyIds,
        committed_at: i64,
    ) -> Result<Vec<String>> {
        let (disposed, _) =
            self.delete_task_with_profile(command, input, ids, LaunchProfile::Shell, committed_at)?;
        Ok(disposed)
    }

    pub fn delete_task_with_profile(
        &mut self,
        command: &CommandMetadata,
        input: &tasks::DeleteTaskInput,
        ids: &HierarchyIds,
        replacement_profile: LaunchProfile,
        committed_at: i64,
    ) -> Result<(Vec<String>, Value)> {
        let result = tasks::delete_task_with_profile(
            &mut self.connection,
            command,
            input,
            ids,
            "默认",
            replacement_profile,
            committed_at,
        )?;
        let disposed: Vec<String> = serde_json::from_value(result["disposedSessionIds"].clone())?;
        self.retire_sessions(&disposed);
        Ok((disposed, result))
    }

    pub fn geometry(
        &self,
        scene_id: &str,
    ) -> Result<Vec<matou_native_core::geometry::GeometryUpdate>> {
        matou_native_core::geometry::list(&self.connection, scene_id)
    }
    pub fn put_geometry(
        &self,
        update: &matou_native_core::geometry::GeometryUpdate,
    ) -> Result<matou_native_core::geometry::GeometryUpdate> {
        matou_native_core::geometry::put(&self.connection, update)
    }

    pub fn select_scene(
        &mut self,
        window_id: &str,
        scene_id: &str,
        now: i64,
    ) -> Result<HierarchyResult> {
        hierarchy::select_scene(&mut self.connection, window_id, scene_id, now)
    }

    pub fn focus_session(
        &mut self,
        window_id: &str,
        scene_id: &str,
        session_id: &str,
        now: i64,
        message: &str,
    ) -> Result<Value> {
        hierarchy::focus_session(
            &mut self.connection,
            window_id,
            scene_id,
            session_id,
            now,
            message,
        )
    }

    pub fn create_canvas(
        &mut self,
        command: &CommandMetadata,
        input: &canvas::CreateCanvasInput,
        ids: &canvas::CanvasIds,
        messages: &canvas::CanvasMessages<'_>,
        committed_at: i64,
    ) -> Result<Value> {
        self.create_canvas_with_profile(
            command,
            input,
            ids,
            messages,
            LaunchProfile::Shell,
            committed_at,
        )
    }

    pub fn create_canvas_with_profile(
        &mut self,
        command: &CommandMetadata,
        input: &canvas::CreateCanvasInput,
        ids: &canvas::CanvasIds,
        messages: &canvas::CanvasMessages<'_>,
        initial_profile: LaunchProfile,
        committed_at: i64,
    ) -> Result<Value> {
        canvas::create_canvas_with_profile(
            &mut self.connection,
            command,
            input,
            ids,
            messages,
            initial_profile,
            committed_at,
        )
    }

    pub fn create_primary_session_sibling(
        &mut self,
        root: &Path,
        command: &CommandMetadata,
        input: &canvas::CreateShellSiblingInput,
        ids: &canvas::CanvasIds,
        messages: &canvas::CanvasMessages<'_>,
        profile: LaunchProfile,
        awaiting_choice: bool,
        committed_at: i64,
    ) -> Result<Value> {
        ensure!(profile.is_agent(), "Primary session sibling must be an agent profile");
        let session = self
            .session(&input.source_session_id)?
            .filter(|s| s.archived_at.is_none())
            .context("Session does not exist")?;
        let sibling_profile = canvas::SessionSiblingProfile {
            kind: profile,
            cwd: Some(&session.cwd),
            initial_options: None,
        };
        let created = canvas::create_session_sibling(
            &mut self.connection,
            command,
            input,
            ids,
            messages,
            committed_at,
            &sibling_profile,
        )?;
        if awaiting_choice {
            self.open_standby_agent_launchpad(root, &ids.session_id)?;
        } else {
            self.open_promoted_agent_in_conversation(root, &ids.session_id, "default")?;
        }
        Ok(created)
    }

    pub fn reconfigure_empty_card(
        &mut self,
        root: &Path,
        session_id: &str,
        target_profile: LaunchProfile,
        target_cwd: Option<&str>,
        draft_text: Option<&str>,
    ) -> Result<()> {
        ensure!(!self.control_is_read_only()?, "当前为只读模式，无法修改会话。");
        ensure!(
            target_profile.is_agent(),
            "如需普通终端，请直接新建终端卡。"
        );
        let stored = self
            .session(session_id)?
            .filter(|s| s.archived_at.is_none())
            .context("会话不存在或已关闭。")?;
        ensure!(
            stored.kind != "shell",
            "仅待选 Agent 的新建会话卡可点火启动。"
        );
        ensure!(
            !self.has_shell_worker(session_id)
                && !self.mode_switches.contains_key(session_id)
                && !self.asides.contains_key(session_id),
            "当前卡片忙碌中，请稍后再试。"
        );
        let record = ConversationModeRecord::load(root, session_id)?;
        ensure!(
            record.awaiting_agent_choice,
            "当前卡片已选定 Agent，如需更换请新建会话卡。"
        );
        ensure!(
            record.continuations.empty() && record.backfill.is_none(),
            "已有对话记录的卡片不能从空卡启动台改写。"
        );
        let validated_cwd = match target_cwd {
            Some(raw) => {
                let path = Path::new(raw.trim());
                ensure!(path.is_absolute() && path.is_dir(), "所选目录不存在或不可访问。");
                Some(raw.trim().to_owned())
            }
            None => None,
        };
        let mut preserved_draft = self
            .conversation_cards
            .get(session_id)
            .map(|c| c.draft.clone())
            .or(record.draft);
        if let Some(latest_text) = draft_text {
            let mut updated = preserved_draft.unwrap_or_default();
            updated.text = latest_text.to_owned();
            updated.version = updated.version.saturating_add(1);
            preserved_draft = Some(updated);
        }
        let preserved_reattach = self
            .conversation_cards
            .get(session_id)
            .map_or(record.reattach_materials, |c| !c.materials.anchors.is_empty());
        let owned_run_id = self
            .conversation_cards
            .get(session_id)
            .and_then(|c| c.conversation_run_id.clone());

        if let Some(card) = self.conversation_cards.remove(session_id) {
            let _ = card.worker.shutdown();
        }
        self.conversation_timelines.remove(session_id);
        self.conversation_replay.remove(session_id);
        self.switch_blocked.remove(session_id);

        let cmd_id = (self.next_id)();
        let commit = sessions::reconfigure_untouched_session(
            &mut self.connection,
            &command(
                cmd_id.clone(),
                "session.reconfigure-untouched",
                format!("{session_id}:{cmd_id}"),
            ),
            session_id,
            target_profile,
            validated_cwd.as_deref(),
            owned_run_id.as_deref(),
            now(),
        )?;
        self.pending.push(OwnerEvent::Domain(commit));

        let next_record = ConversationModeRecord {
            conversation_mode: ConversationMode::Conversation,
            awaiting_agent_choice: false,
            initial_permission: target_profile.default_permission(root),
            draft: preserved_draft,
            reattach_materials: preserved_reattach,
            ..Default::default()
        };
        next_record.save(root, session_id)?;
        self.conversation_modes.insert(session_id.to_owned());
        self.pending_conversation_starts.insert(session_id.to_owned());
        self.fresh_conversation_starts.insert(session_id.to_owned());
        self.pending.push(conversation_update(
            session_id,
            ConversationUpdate::AwaitingAgentChoice(false),
        ));
        self.conversation_action(root, session_id, ConversationAction::Inspect);
        if self.composer_v1
            && let Some(card) = self.conversation_cards.get_mut(session_id)
        {
            let subscribed = card.subscribe();
            self.pending.extend(
                subscribed
                    .into_iter()
                    .map(|update| conversation_update(session_id, update)),
            );
        }
        Ok(())
    }

    pub(crate) fn clear_stale_restoring_agent_bindings(&mut self) -> Result<usize> {
        sessions::clear_stale_restoring_agent_bindings(&mut self.connection, now())
    }

    /// Escape hatch for cards whose historical provider session can no longer be
    /// restored: expires the stale provider binding (preserving history records),
    /// keeps the card's current working directory and draft, and boots a clean
    /// fresh conversation of the same Agent.
    pub fn start_fresh_conversation_in_same_dir(
        &mut self,
        root: &Path,
        session_id: &str,
    ) -> Result<()> {
        ensure!(!self.control_is_read_only()?, "当前为只读模式，无法新建会话。");
        let stored = self
            .session(session_id)?
            .filter(|s| s.archived_at.is_none())
            .context("会话不存在或已关闭。")?;
        ensure!(stored.kind != "shell", "普通终端卡无需重开 UI 会话。");
        ensure!(
            !self.has_shell_worker(session_id) && !self.mode_switches.contains_key(session_id),
            "当前卡片忙碌中，请稍后再试。"
        );
        let record = ConversationModeRecord::load(root, session_id)?;
        let preserved_draft = self
            .conversation_cards
            .get(session_id)
            .map(|c| c.draft.clone())
            .or(record.draft);
        let preserved_reattach = self
            .conversation_cards
            .get(session_id)
            .map_or(record.reattach_materials, |c| !c.materials.anchors.is_empty());
        let owned_run_id = self
            .conversation_cards
            .get(session_id)
            .and_then(|c| c.conversation_run_id.clone());

        if let Some(card) = self.conversation_cards.remove(session_id) {
            let _ = card.worker.shutdown();
        }
        self.conversation_timelines.remove(session_id);
        self.conversation_replay.remove(session_id);
        self.switch_blocked.remove(session_id);

        let cmd_id = (self.next_id)();
        let commit = sessions::expire_provider_bindings_for_fresh_start(
            &mut self.connection,
            &command(
                cmd_id.clone(),
                "session.start-fresh-same-dir",
                format!("{session_id}:{cmd_id}"),
            ),
            session_id,
            owned_run_id.as_deref(),
            now(),
        )?;
        self.pending.push(OwnerEvent::Domain(commit));

        let next_record = ConversationModeRecord {
            conversation_mode: ConversationMode::Conversation,
            awaiting_agent_choice: false,
            initial_permission: LaunchProfile::from_agent_kind(&stored.kind)
                .and_then(|profile| profile.default_permission(root)),
            draft: preserved_draft,
            reattach_materials: preserved_reattach,
            ..Default::default()
        };
        next_record.save(root, session_id)?;
        self.conversation_modes.insert(session_id.to_owned());
        self.pending_conversation_starts.insert(session_id.to_owned());
        self.fresh_conversation_starts.insert(session_id.to_owned());
        self.pending.push(conversation_update(
            session_id,
            ConversationUpdate::AwaitingAgentChoice(false),
        ));
        self.conversation_action(root, session_id, ConversationAction::Inspect);
        if self.composer_v1
            && let Some(card) = self.conversation_cards.get_mut(session_id)
        {
            let subscribed = card.subscribe();
            self.pending.extend(
                subscribed
                    .into_iter()
                    .map(|update| conversation_update(session_id, update)),
            );
        }
        Ok(())
    }

    pub fn create_shell_sibling(
        &mut self,
        command: &CommandMetadata,
        input: &canvas::CreateShellSiblingInput,
        ids: &canvas::CanvasIds,
        messages: &canvas::CanvasMessages<'_>,
        committed_at: i64,
    ) -> Result<Value> {
        canvas::create_shell_sibling(
            &mut self.connection,
            command,
            input,
            ids,
            messages,
            committed_at,
        )
    }

    pub(crate) fn create_fork_child(
        &mut self,
        command: &CommandMetadata,
        input: &canvas::ForkSessionInput,
        ids: &canvas::CanvasIds,
        messages: &canvas::CanvasMessages<'_>,
    ) -> Result<Value> {
        // The native handoff checks idle status after flushing and before this transaction.
        if command.command_type != HANDOFF_FORK_COMMAND {
            self.flush_claude_hooks(&input.source_session_id);
        }
        canvas::create_fork_child(
            &mut self.connection,
            command,
            input,
            ids,
            messages,
            input.now,
        )
    }

    pub(crate) fn retry_fork(
        &mut self,
        command: &CommandMetadata,
        window_id: &str,
        session_id: &str,
        time: i64,
    ) -> Result<Value> {
        // An Antigravity exit is already committed when the failed fork is
        // published. The worker thread can still be unwinding at that point.
        if !self.can_launch_provider(session_id)
            && !(self.shell_worker_is_retiring(session_id)
                && self
                    .session(session_id)?
                    .is_some_and(|session| session.kind == "antigravity"))
        {
            return Err(canvas::CanvasError {
                fork_reason: None,
                code: "FORK_NOT_FAILED",
                message: "当前分支无需重试".into(),
            }
            .into());
        }
        canvas::retry_fork_with_navigation(
            &mut self.connection,
            command,
            window_id,
            session_id,
            time,
            command.command_type == "structure.fork.children",
        )
    }

    pub fn rename_scene(
        &mut self,
        command: &CommandMetadata,
        input: &tabs::RenameSceneInput,
        duplicate_scene_name: &str,
        committed_at: i64,
    ) -> Result<Value> {
        tabs::rename_scene(
            &mut self.connection,
            command,
            input,
            duplicate_scene_name,
            committed_at,
        )
    }

    pub fn reorder_scene(
        &mut self,
        command: &CommandMetadata,
        input: &tabs::ReorderSceneInput,
        committed_at: i64,
    ) -> Result<Value> {
        tabs::reorder_scene(&mut self.connection, command, input, committed_at)
    }

    pub fn scene_close_preview(&self, window_id: &str, scene_id: &str) -> Result<(Value, bool)> {
        let is_last = self.connection.query_row(
            "SELECT (SELECT COUNT(*) FROM scenes AS active
                       WHERE active.task_id = task.id AND active.archived_at IS NULL) = 1
                AND (SELECT COUNT(*) FROM tasks AS active
                       WHERE active.workspace_id = task.workspace_id AND active.archived_at IS NULL) = 1
             FROM scenes AS scene JOIN tasks AS task ON task.id = scene.task_id
             WHERE scene.id = ? AND scene.archived_at IS NULL AND task.archived_at IS NULL",
            [scene_id],
            |row| row.get(0),
        )?;
        Ok((self.graph(scene_id, Some(window_id))?, is_last))
    }

    pub fn close_scene(
        &mut self,
        command: &CommandMetadata,
        input: &tabs::CloseSceneInput,
        committed_at: i64,
    ) -> Result<Vec<String>> {
        let result = tabs::close_scene(&mut self.connection, command, input, committed_at)?;
        let disposed: Vec<String> = serde_json::from_value(result["disposedSessionIds"].clone())?;
        self.retire_sessions(&disposed);
        Ok(disposed)
    }

    pub fn close_session_card(
        &mut self,
        command: &CommandMetadata,
        input: &cards::CloseSessionCardInput,
        replacement_ids: &HierarchyIds,
        committed_at: i64,
    ) -> Result<Value> {
        self.close_session_card_with_profile(
            command,
            input,
            replacement_ids,
            LaunchProfile::Shell,
            committed_at,
        )
    }

    pub fn close_session_card_with_profile(
        &mut self,
        command: &CommandMetadata,
        input: &cards::CloseSessionCardInput,
        replacement_ids: &HierarchyIds,
        replacement_profile: LaunchProfile,
        committed_at: i64,
    ) -> Result<Value> {
        let owned_run_id = self
            .shells
            .get(&input.session_id)
            .filter(|shell| !shell.ended && (!shell.retiring || shell.stop_completion.is_some()))
            .map(|shell| shell.run_id.clone())
            .or_else(|| {
                self.conversation_cards
                    .get(&input.session_id)
                    .and_then(|card| card.conversation_run_id.clone())
            });
        let result = cards::close_card_with_profile(
            &mut self.connection,
            command,
            input,
            replacement_ids,
            "默认",
            owned_run_id.as_deref(),
            replacement_profile,
            committed_at,
        )?;
        self.retire_sessions(std::slice::from_ref(&input.session_id));
        Ok(result)
    }

    pub fn remove_session_branch(
        &mut self,
        command: &CommandMetadata,
        input: &cards::RemoveSessionBranchInput,
        committed_at: i64,
    ) -> Result<Value> {
        let result = cards::remove_branch(&mut self.connection, command, input, committed_at)?;
        let disposed: Vec<String> = serde_json::from_value(result["disposedSessionIds"].clone())?;
        self.retire_sessions(&disposed);
        Ok(result)
    }

    /// Stop runs without blocking the other sessions. The stable sessions remain in storage.
    pub fn retire_sessions(&mut self, disposed: &[String]) {
        self.retire_sessions_inner(disposed, true);
    }

    fn retire_sessions_inner(&mut self, disposed: &[String], queue_shutdown: bool) {
        self.retired_workers.retain_mut(|(_, worker)| !worker.finished_ok());
        for id in disposed {
            self.conversation_replay.remove(id);
            if queue_shutdown && !self.mode_switches.contains_key(id) {
                self.codex_terminals.remove(id);
            }
            if !self.mode_switches.contains_key(id) {
                self.conversation_modes.remove(id);
                self.pending_conversation_starts.remove(id);
                self.starting_agent_terminals.remove(id);
                if let Some(card) = self.conversation_cards.remove(id) {
                    self.retired_workers.push((id.clone(), card.worker.retire()));
                }
            }
            self.egress.unregister_session(id, now() as u64);
            self.summaries.remove(id);
            self.handoff_sources.remove(id);
            if let Some(shell) = self.shells.get_mut(id)
                && !shell.retiring
            {
                self.egress_membership_changed |= shell
                    .hook
                    .as_ref()
                    .is_some_and(|hook| tracks_egress(hook.profile));
                if let Some(control) = &self.run_control {
                    control.revoke(&shell.run_id);
                }
                shell.retiring = true;
                shell.gateway.take();
                shell.codex_router.take();
                shell.search_router.take();
                shell.dsh_adapter.take();
                shell.hook = None;
                shell.cwd_capture = None;
                // Keep the run registered until its final exit record is handled.
                // If the channel already closed, poll will reap and report the worker.
                if queue_shutdown {
                    let _ = shell.worker.send(WorkerCommand::Shutdown { reply: None });
                }
            }
        }
    }

    /// Candidate order follows the frozen runtime's firstUsableDirectory call.
    /// The desktop supplies its isolated HOME for both final home candidates.
    pub fn shell_directory_candidates(
        &self,
        session_id: &str,
        shell_home: &Path,
    ) -> Result<Vec<String>> {
        let (cwd, root, context): (String, String, Option<String>) = self.connection.query_row(
            "SELECT sessions.cwd, workspaces.root_directory, contexts.cwd FROM sessions
             JOIN tasks ON tasks.id=sessions.task_id
             JOIN workspaces ON workspaces.id=tasks.workspace_id
             LEFT JOIN execution_contexts contexts ON contexts.id=sessions.execution_context_id AND contexts.archived_at IS NULL
             WHERE sessions.id=? AND sessions.archived_at IS NULL",
            [session_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let mut candidates = vec![cwd, root];
        candidates.extend(context);
        candidates.push(shell_home.to_string_lossy().into_owned());
        Ok(candidates)
    }

    /// Called after the off-thread directory stat, before the launch authority check.
    pub fn set_shell_launch_directory(&mut self, session_id: &str, cwd: &str) -> Result<()> {
        self.set_shell_launch_directory_with_activity(session_id, cwd, LaunchActivity::Record)
    }

    pub(crate) fn set_shell_launch_directory_with_activity(
        &mut self,
        session_id: &str,
        cwd: &str,
        activity: LaunchActivity,
    ) -> Result<()> {
        let mut events = Vec::new();
        self.commit_cwd(session_id, cwd, &mut events, activity)?;
        self.pending.extend(events);
        Ok(())
    }

    pub fn has_shell_worker(&self, session_id: &str) -> bool {
        self.shells.contains_key(session_id)
    }

    pub(crate) fn shell_worker_is_retiring(&self, session_id: &str) -> bool {
        self.shells
            .get(session_id)
            .is_some_and(|shell| shell.retiring)
    }

    pub(crate) fn has_agent_run(&self, session_id: &str) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM session_runs WHERE session_id=? AND profile <> 'shell')",
            [session_id],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn has_shell_run(&self, session_id: &str) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM session_runs WHERE session_id=?)",
            [session_id],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn can_restart_session(&self, session_id: &str, start_failed: bool) -> Result<bool> {
        Ok(!self.closing
            && self
                .shells
                .get(session_id)
                .is_none_or(|shell| shell.ended && !shell.retiring)
            && self.session(session_id)?.is_some_and(|session| {
                matches!(
                    session.kind.as_str(),
                    "shell" | "claude-code" | "codex" | "dsh" | "antigravity"
                ) && session.archived_at.is_none()
                    && (start_failed || session.status == "exited")
            })
            && !sessions::has_unconfirmed_claude_fork(&self.connection, session_id)?
            && !self
                .claude_binding(session_id)?
                .is_some_and(|binding| binding.restore_state == "failed")
            && !self
                .antigravity_binding(session_id)?
                .is_some_and(|binding| binding.restore_state == "failed"))
    }

    pub(crate) fn claude_binding(&self, session_id: &str) -> Result<Option<ClaudeBinding>> {
        sessions::claude_binding(&self.connection, session_id)
    }

    pub(crate) fn advance_claude_continuation_binding(
        &mut self,
        session_id: &str,
        source_binding_id: &str,
        source_id: &str,
        target_id: &str,
    ) -> Result<ClaudeBinding> {
        let id = (self.next_id)();
        let (binding, commit) = sessions::advance_claude_continuation_binding(
            &mut self.connection,
            &command(
                id.clone(),
                "provider-binding.claude-continuation",
                id.clone(),
            ),
            &sessions::ClaudeContinuation {
                session_id,
                source_provider_session_id: source_id,
                target_provider_session_id: target_id,
                new_binding_id: &id,
            },
            source_binding_id,
            now(),
        )?;
        self.pending.push(OwnerEvent::Domain(commit));
        Ok(binding)
    }

    pub(crate) fn empty_claude_fork_parent(
        &self,
        session_id: &str,
        binding: &ClaudeBinding,
    ) -> Result<Option<String>> {
        provider_resume::empty_fork_parent(&self.connection, session_id, binding, SESSION_NOT_FOUND)
    }

    pub(crate) fn pending_claude_fork(&self, session_id: &str) -> Result<Option<ClaudeFork>> {
        sessions::pending_claude_fork(&self.connection, session_id)
    }

    pub(crate) fn fail_claude_fork(&mut self, session_id: &str, error: &str) -> Result<bool> {
        let mut events = Vec::new();
        let failed = self.commit_fork_failure(session_id, None, error, &mut events)?;
        self.pending.extend(events);
        Ok(failed)
    }

    pub(crate) fn load_provider_catalog_binding(
        &mut self,
        input: &sessions::ClaudeCatalogLoad<'_>,
        provider: &str,
        completed_turn: bool,
        replacement: Option<sessions::CatalogReplacement<'_>>,
    ) -> Result<i64> {
        let id = (self.next_id)();
        let commit = sessions::load_provider_catalog_binding_with_rollback(
            &mut self.connection,
            &command(id.clone(), "session.load-provider-catalog", id),
            input,
            provider,
            completed_turn,
            replacement,
            now(),
        )?;
        let revision = commit.result["spawnRevision"]
            .as_i64()
            .context("catalog binding is missing its spawn revision")?;
        self.pending.push(OwnerEvent::Domain(commit));
        Ok(revision)
    }

    pub(crate) fn claude_catalog_source(
        &self,
        scene_id: &str,
        target: &str,
        provider_session_id: &str,
        expected_source: Option<&str>,
    ) -> Result<Option<String>> {
        sessions::claude_catalog_source(
            &self.connection,
            scene_id,
            target,
            provider_session_id,
            expected_source,
        )
    }

    pub(crate) fn cancel_provider_catalog_load(
        &mut self,
        session_id: &str,
        provider: &str,
        revision: i64,
    ) -> Result<()> {
        let id = (self.next_id)();
        sessions::cancel_provider_catalog_load(
            &mut self.connection,
            &command(id.clone(), "session.cancel-catalog-load", id),
            session_id,
            provider,
            revision,
            now(),
        )
    }

    pub(crate) fn rollback_interrupted_catalog_loads(&mut self) -> Result<()> {
        sessions::rollback_interrupted_catalog_loads(&mut self.connection, now())
    }

    pub(crate) fn provider_session_manual_titles(
        &self,
        provider: &str,
    ) -> Result<HashMap<String, String>> {
        sessions::provider_session_manual_titles(&self.connection, provider)
    }

    pub(crate) fn other_claude_binding_owner(
        &self,
        session_id: &str,
        target: &str,
    ) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM provider_bindings AS binding
                 JOIN sessions AS session ON session.id = binding.session_id
                 JOIN tasks AS task ON task.id = session.task_id
                 JOIN workspaces AS workspace ON workspace.id = task.workspace_id
                 WHERE binding.provider = 'claude-code' AND session.kind = 'claude-code'
                   AND binding.resume_state = 'available' AND binding.invalidated_at IS NULL
                   AND binding.user_exited_at IS NULL AND session.id != ?1
                   AND session.archived_at IS NULL AND task.archived_at IS NULL
                   AND workspace.archived_at IS NULL
                   AND binding.provider_session_id = ?2 COLLATE NOCASE
             )",
            rusqlite::params![session_id, target],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn claude_restore_will_rebuild(
        &self,
        session_id: &str,
        binding: &ClaudeBinding,
        launch: &ShellLaunch,
    ) -> Result<bool> {
        Ok(self
            .empty_claude_fork_parent(session_id, binding)?
            .is_some_and(|parent| {
                provider_resume::fork_rebuild_blocker(
                    claude_projects(launch).as_deref(),
                    &parent,
                    &binding.provider_session_id,
                )
                .is_none()
            }))
    }

    pub(crate) fn catalog_binding_owners(
        &self,
        provider: &str,
        provider_ids: &[&str],
    ) -> Result<HashMap<String, Value>> {
        let mut owners = HashMap::new();
        for (provider_id, session_id, title) in
            sessions::catalog_binding_owners(&self.connection, provider, provider_ids)?
        {
            owners
                .entry(provider_id)
                .or_insert_with(|| json!({"sessionId": session_id, "title": title}));
        }
        Ok(owners)
    }

    pub(crate) fn ensure_codex_catalog_available(
        &self,
        session_id: &str,
        provider_session_id: &str,
    ) -> Result<()> {
        sessions::ensure_codex_catalog_available(&self.connection, session_id, provider_session_id)
    }

    pub(crate) fn startup_recovery_candidates(
        &mut self,
        scene_id: Option<&str>,
        shell_home: &Path,
    ) -> Result<Vec<(String, String, bool)>> {
        let mut query = self.connection.prepare(
            "SELECT sessions.id, tasks.workspace_id, sessions.kind, sessions.status,
                    EXISTS(SELECT 1 FROM session_runs WHERE session_id = sessions.id),
                    (sessions.work_status IN ('starting', 'running', 'needs-input', 'interrupted')
                        OR EXISTS (
                            SELECT 1 FROM domain_events
                            WHERE event_id = 'runtime-shutdown-' || (
                                SELECT id FROM session_runs WHERE session_id = sessions.id
                                ORDER BY ordinal DESC LIMIT 1
                            )
                        )) AS automatic,
                    CASE WHEN environment.active_target = 'worktree' THEN owned.worktree_path END
             FROM sessions
             JOIN tasks ON tasks.id = sessions.task_id AND tasks.archived_at IS NULL
             JOIN workspaces ON workspaces.id = tasks.workspace_id AND workspaces.archived_at IS NULL
             LEFT JOIN session_environment_bindings environment ON environment.session_id = sessions.id
             LEFT JOIN worktrees owned ON owned.id = environment.managed_worktree_id
             WHERE sessions.kind IN ('shell', 'claude-code', 'codex', 'dsh', 'antigravity') AND sessions.archived_at IS NULL
               AND COALESCE(environment.state, 'ready') = 'ready'
               AND EXISTS (
                   SELECT 1 FROM session_mounts JOIN scenes ON scenes.id = session_mounts.scene_id
                   WHERE session_mounts.session_id = sessions.id AND scenes.archived_at IS NULL
               )
             ORDER BY sessions.last_activity_at DESC,
               EXISTS (
                   SELECT 1 FROM session_mounts WHERE session_id = sessions.id AND scene_id = ?
               ) DESC, sessions.id",
        )?;
        let rows = query.query_map([scene_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, bool>(4)?,
                row.get::<_, bool>(5)?,
                row.get::<_, Option<String>>(6)?,
            ))
        })?;
        let mut candidates = Vec::new();
        let mut legacy_retries = Vec::new();
        for row in rows {
            let (id, workspace, kind, status, has_run, automatic, worktree_path) = row?;
            if worktree_path
                .as_deref()
                .is_some_and(|path| !Path::new(path).is_dir())
            {
                continue;
            }
            if kind == "shell" {
                if has_run {
                    candidates.push((id, workspace, automatic));
                }
                continue;
            }
            if self.unified_agent_view() {
                // All Agent cards run in UI Conversation mode; never schedule legacy
                // PTY startup launches or flip provider_bindings.restore_state to
                // 'restoring' for cards that will not spawn a terminal PTY.
                continue;
            }
            if kind == "antigravity" {
                let binding = self.antigravity_binding(&id)?;
                // Failed restores normally stay parked across restarts. Retry cards
                // parked by an account check (missing login or legacy cross-account
                // rejection) once a valid local login is available, never a user exit.
                if let Some(binding) = &binding
                    && binding.restore_state == "failed"
                    && antigravity_launch::recoverable_google_binding(&binding.metadata, shell_home)
                    && self.connection.query_row(
                        "SELECT restore_error IN (?2, ?3) AND resume_state = 'failed'
                            AND validated_at IS NOT NULL AND user_exited_at IS NULL
                         FROM provider_bindings WHERE id = ?1",
                        [
                            &binding.id,
                            antigravity_launch::UNCONFIRMED_ACCOUNT,
                            antigravity_launch::LEGACY_UNCONFIRMED_ACCOUNT,
                        ],
                        |row| row.get::<_, bool>(0),
                    )?
                {
                    legacy_retries.push(id.clone());
                    candidates.push((id, workspace, true));
                    continue;
                }
                if self.pending_antigravity_fork(&id)?.is_some()
                    || binding.is_some_and(|binding| binding.resumable)
                    || self.unbound_provider_can_start_fresh(&id, "antigravity")?
                {
                    candidates.push((id, workspace, true));
                }
                continue;
            }
            if kind == "dsh" {
                if self
                    .dsh_binding(&id)?
                    .is_some_and(|binding| binding.resumable)
                {
                    candidates.push((id, workspace, true));
                }
                continue;
            }
            if kind == "codex" {
                if sessions::has_unconfirmed_claude_fork(&self.connection, &id)? {
                    continue;
                }
                let binding = self.codex_binding(&id)?;
                let failed = binding
                    .as_ref()
                    .is_some_and(|b| b.restore_state == "failed")
                    || (binding.is_none()
                        && sessions::unbound_codex_restore(&self.connection, &id)?
                            .is_some_and(|event| event["restoreState"] == "failed"));
                if (!failed && (has_run || binding.is_some()))
                    || self.unbound_provider_can_start_fresh(&id, "codex")?
                {
                    candidates.push((id, workspace, true));
                }
                continue;
            }
            if self.pending_claude_fork(&id)?.is_some() {
                continue;
            }
            let binding = self.claude_binding(&id)?;
            if binding.as_ref().is_some_and(|binding| binding.resumable) {
                candidates.push((id, workspace, true));
                continue;
            }
            // A card that normally starts fresh still follows its existing launch
            // path. Failed restores have their own recovery banner and commands.
            let starts_fresh =
                (status == "created" && !has_run) || (status == "starting" && binding.is_some());
            if !starts_fresh
                && (has_run || binding.is_some())
                && !binding.is_some_and(|binding| binding.restore_state == "failed")
            {
                candidates.push((id, workspace, false));
            }
        }
        drop(query);
        for id in legacy_retries {
            self.change_antigravity_restore(&id, ClaudeRestore::Retry)?;
        }
        Ok(candidates)
    }

    pub(crate) fn change_claude_restore(
        &mut self,
        session_id: &str,
        change: ClaudeRestore<'_>,
    ) -> Result<bool> {
        let mut events = Vec::new();
        let changed = self.commit_claude_restore(session_id, change, None, &mut events)?;
        self.pending.extend(events);
        Ok(changed)
    }

    fn commit_claude_restore(
        &mut self,
        session_id: &str,
        change: ClaudeRestore<'_>,
        run_id: Option<&str>,
        events: &mut Vec<OwnerEvent>,
    ) -> Result<bool> {
        self.commit_claude_restore_issue(session_id, change, run_id, events, None)
    }

    pub(crate) fn fail_claude_with_issue(
        &mut self,
        session_id: &str,
        change: ClaudeRestore<'_>,
        issue: Option<&Value>,
    ) -> Result<bool> {
        let mut events = Vec::new();
        let changed =
            self.commit_claude_restore_issue(session_id, change, None, &mut events, issue)?;
        self.pending.extend(events);
        Ok(changed)
    }

    fn commit_claude_restore_issue(
        &mut self,
        session_id: &str,
        change: ClaudeRestore<'_>,
        run_id: Option<&str>,
        events: &mut Vec<OwnerEvent>,
        issue: Option<&Value>,
    ) -> Result<bool> {
        let (result, mismatch) = match change {
            ClaudeRestore::Begin(_) => ("restoring", false),
            ClaudeRestore::Fail { error, .. } | ClaudeRestore::FailToStart { error, .. } => (
                "restore-failed",
                error.strip_prefix(FORK_REBUILD_FAILED).unwrap_or(error) == IDENTITY_MISMATCH,
            ),
            ClaudeRestore::Retry => ("retrying", false),
            ClaudeRestore::Fresh | ClaudeRestore::PermissionFresh => ("starting-fresh", false),
            ClaudeRestore::Ready { .. } => unreachable!(),
        };
        let id = (self.next_id)();
        let Some(commit) = sessions::change_claude_restore_with_issue(
            &mut self.connection,
            &command(id.clone(), "session.restore-state-changed", id),
            session_id,
            change,
            issue,
            now(),
        )?
        else {
            return Ok(false);
        };
        let mut payload = commit.result.clone();
        payload["result"] = json!(result);
        if let Some(run_id) = run_id {
            payload["runId"] = json!(run_id);
        }
        if mismatch {
            let mut rejected = payload.clone();
            rejected["result"] = json!("rejected");
            rejected["reason"] = json!("identity-mismatch");
            events.push(OwnerEvent::ProviderIdentity(rejected));
        }
        events.push(OwnerEvent::ProviderIdentity(payload));
        events.push(OwnerEvent::Domain(commit));
        Ok(true)
    }

    pub(crate) fn codex_binding(&self, id: &str) -> Result<Option<sessions::ProviderBinding>> {
        sessions::codex_binding(&self.connection, id)
    }

    pub(crate) fn unbound_provider_can_start_fresh(
        &self,
        id: &str,
        provider: &str,
    ) -> Result<bool> {
        // A previous run can have stopped before the provider created a conversation.
        // A title or a recorded identity is evidence of a conversation even if its binding is lost.
        Ok(self.connection.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM sessions WHERE id = ?1 AND kind = ?2
                  AND kind IN ('codex', 'antigravity') AND archived_at IS NULL
                  AND status IN ('exited', 'interrupted') AND provider_title IS NULL
                  AND NOT EXISTS (
                      SELECT 1 FROM provider_bindings WHERE session_id = ?1 AND provider = ?2
                  ) AND NOT EXISTS (
                      SELECT 1 FROM domain_events WHERE session_id = ?1
                        AND event_type IN ('provider-binding.recorded', 'session.mode-changed', 'session.restore-state-changed')
                        AND json_extract(payload_json, '$.provider') = ?2
                        AND json_type(payload_json, '$.providerSessionId') = 'text'
                  )
            )",
            params![id, provider],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn prepare_fresh_codex_start(&mut self, id: &str) -> Result<bool> {
        if self.unbound_provider_can_start_fresh(id, "codex")? {
            // Clear a legacy no-binding failure and its notification before projecting the card.
            self.change_codex_restore(id, ClaudeRestore::Fresh)?;
            Ok(true)
        } else {
            self.pending_codex_fresh(id)
        }
    }

    pub(crate) fn pending_codex_fresh(&self, id: &str) -> Result<bool> {
        // A committed fresh action has no run ID. The first verified identity
        // supersedes it, even if the owner was restarted between the two.
        Ok(self
            .connection
            .query_row(
                "SELECT event_type = 'session.restore-state-changed'
                    AND json_extract(payload_json, '$.restoreState') = 'none'
                    AND json_type(payload_json, '$.runId') IS NULL
             FROM domain_events WHERE session_id = ?
               AND event_type IN ('session.restore-state-changed', 'provider-binding.recorded')
               AND json_extract(payload_json, '$.provider') = 'codex'
             ORDER BY seq DESC LIMIT 1",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    pub(crate) fn change_codex_restore(
        &mut self,
        session_id: &str,
        change: ClaudeRestore<'_>,
    ) -> Result<bool> {
        let mut events = Vec::new();
        let changed = self.commit_codex_restore(session_id, change, None, &mut events)?;
        self.pending.extend(events);
        Ok(changed)
    }

    fn commit_codex_restore(
        &mut self,
        session_id: &str,
        change: ClaudeRestore<'_>,
        run_id: Option<&str>,
        events: &mut Vec<OwnerEvent>,
    ) -> Result<bool> {
        let result = match change {
            ClaudeRestore::Begin(_) => "restoring",
            ClaudeRestore::Ready { .. } => "timed-out",
            ClaudeRestore::Fail { .. } | ClaudeRestore::FailToStart { .. } => "restore-failed",
            ClaudeRestore::Retry => "retrying",
            ClaudeRestore::Fresh => "starting-fresh",
            ClaudeRestore::PermissionFresh => unreachable!("Codex uses its own permission restart"),
        };
        let id = (self.next_id)();
        let Some(commit) = sessions::change_codex_restore(
            &mut self.connection,
            &command(id.clone(), "session.restore-state-changed", id),
            session_id,
            change,
            codex_resume::failure_title(),
            now(),
        )?
        else {
            return Ok(false);
        };
        let mut payload = commit.result.clone();
        payload
            .as_object_mut()
            .expect("restore payload")
            .remove("agentNotification");
        payload["result"] = json!(result);
        if let Some(run_id) = run_id {
            payload["runId"] = json!(run_id);
        }
        events.push(OwnerEvent::ProviderIdentity(payload));
        events.push(OwnerEvent::Domain(commit));
        Ok(true)
    }

    fn park_codex_run(
        &mut self,
        session_id: &str,
        run_id: &str,
        binding_id: &str,
        error: &str,
        events: &mut Vec<OwnerEvent>,
    ) {
        self.retire_sessions(&[session_id.to_owned()]);
        if let Err(error) = self.commit_codex_restore(
            session_id,
            ClaudeRestore::Fail { binding_id, error },
            Some(run_id),
            events,
        ) {
            diagnostic(
                events,
                session_id,
                format!("persist Codex restore failure: {error:#}"),
            );
        }
    }

    pub(crate) fn waiting_for_provider_restore(&self, session_id: &str) -> bool {
        self.shells
            .get(session_id)
            .and_then(|shell| shell.hook.as_ref())
            .is_some_and(|hook| {
                hook.antigravity
                    .as_ref()
                    .is_some_and(|agy| agy.binding.is_some())
                    || ((hook
                        .resume
                        .as_ref()
                        .is_some_and(ResumeMonitor::tracks_restore)
                        || hook.codex_resume.is_some()
                        || hook.dsh.is_some()
                        || hook.antigravity.is_some()
                        || hook.fork.is_some())
                        && hook.deadline.is_some())
            })
    }

    pub(crate) fn provider_allows_derivation(&self, session_id: &str) -> bool {
        self.shells.get(session_id).is_some_and(|shell| {
            !shell.retiring
                && (shell.is_shell
                    || shell.hook.as_ref().is_some_and(|hook| {
                        hook.last_observation.is_some()
                            || hook
                                .antigravity
                                .as_ref()
                                .is_some_and(|agy| agy.run.conversation_id().is_some())
                    }))
        })
    }

    pub(crate) fn can_launch_provider(&self, session_id: &str) -> bool {
        self.shells
            .get(session_id)
            .is_none_or(|shell| shell.ended && !shell.retiring && shell.worker.is_finished())
    }

    pub(crate) fn can_replace_catalog_run(&self, session_id: &str) -> bool {
        self.shells
            .get(session_id)
            .is_some_and(|shell| !shell.ended || shell.retiring)
    }

    pub(crate) fn stop_for_provider_relaunch(
        &mut self,
        session_id: &str,
    ) -> Result<mpsc::Receiver<Result<()>>> {
        let shell = self
            .shells
            .get_mut(session_id)
            .context("Card has no worker to stop")?;
        ensure!(
            shell.stop_completion.is_none(),
            "Card is already being stopped"
        );
        let (send, receive) = mpsc::channel();
        shell.stop_completion = Some(send);
        self.retire_sessions(&[session_id.to_owned()]);
        Ok(receive)
    }

    pub(crate) fn stop_for_catalog_load(
        &mut self,
        session_id: &str,
    ) -> Result<mpsc::Receiver<Result<()>>> {
        let shell = self
            .shells
            .get_mut(session_id)
            .context("Card has no worker to stop")?;
        ensure!(
            !shell.retiring && shell.stop_completion.is_none(),
            "Card is already being stopped"
        );
        shell
            .worker
            .send(WorkerCommand::Shutdown { reply: None })
            .context("Could not request that the process stop")?;
        let (send, receive) = mpsc::channel();
        shell.stop_completion = Some(send);
        shell.catalog_stop = true;
        self.retire_sessions_inner(&[session_id.to_owned()], false);
        Ok(receive)
    }

    pub(crate) fn retry_catalog_exit(&mut self, session_id: &str) -> Result<()> {
        if let Some(exit) = self.catalog_exit_retries.get(session_id) {
            let commit = exit.persist(&mut self.connection)?;
            self.catalog_exit_retries.remove(session_id);
            self.pending.push(OwnerEvent::Domain(commit));
        }
        Ok(())
    }

    pub(crate) fn environment_worker_active(&self, session_id: &str) -> bool {
        self.shells
            .get(session_id)
            .is_some_and(|shell| !shell.ended && !shell.retiring && !shell.worker.is_finished())
    }

    pub(crate) fn environment_provider_binding(
        &self,
        session_id: &str,
        profile: &str,
    ) -> Result<Option<ProviderBinding>> {
        match profile {
            "claude-code" => self.claude_binding(session_id),
            "codex" => self.codex_binding(session_id),
            "antigravity" => self.antigravity_binding(session_id),
            "dsh" => self.dsh_binding(session_id),
            _ => Ok(None),
        }
    }

    pub(crate) fn reset_environment_resume(
        &mut self,
        session_id: &str,
        profile: &str,
        binding_id: &str,
    ) -> Result<()> {
        if self
            .environment_provider_binding(session_id, profile)?
            .is_some_and(|binding| binding.id == binding_id && binding.restore_state == "failed")
        {
            match profile {
                "claude-code" => self.change_claude_restore(session_id, ClaudeRestore::Retry)?,
                "codex" => self.change_codex_restore(session_id, ClaudeRestore::Retry)?,
                "antigravity" => {
                    self.change_antigravity_restore(session_id, ClaudeRestore::Retry)?
                }
                "dsh" => self.change_dsh_restore(session_id, ClaudeRestore::Retry)?,
                _ => false,
            };
        }
        Ok(())
    }

    pub(crate) fn environment_storage(&self) -> &Connection {
        &self.connection
    }

    pub(crate) fn environment_storage_mut(&mut self) -> &mut Connection {
        &mut self.connection
    }

    pub(crate) fn stop_for_environment_transition(
        &mut self,
        session_id: &str,
    ) -> Result<Option<mpsc::Receiver<Result<()>>>> {
        if !self.has_shell_worker(session_id) {
            return Ok(None);
        }
        let result = self.stop_for_provider_relaunch(session_id)?;
        self.shells.get_mut(session_id).unwrap().environment_stop = true;
        Ok(Some(result))
    }

    pub(crate) fn tracks_shell_input(&self, session_id: &str) -> bool {
        // In composer_v1 (UI-only agent mode), plain Shell cards pass all commands
        // straight through to the shell without intercepting or promoting agent CLIs.
        !self.composer_v1
            && self
                .shells
                .get(session_id)
                .is_some_and(|shell| shell.is_shell && !shell.ended && !shell.retiring)
    }

    pub(crate) fn restore_shell_input(&self, session_id: &str, before: ShellInput) {
        if let Some(shell) = self.shells.get(session_id) {
            shell.worker.restore_shell_input(before);
        }
    }

    pub(crate) fn promote_shell_to_agent(
        &mut self,
        session_id: &str,
        profile: LaunchProfile,
    ) -> Result<()> {
        let id = (self.next_id)();
        let commit = sessions::promote_shell_to_agent(
            &mut self.connection,
            &command(id.clone(), "session.shell-promote-agent", id),
            session_id,
            profile,
            now(),
        )?;
        self.pending.push(OwnerEvent::Domain(commit));
        Ok(())
    }

    pub(crate) fn open_standby_agent_launchpad(
        &mut self,
        root: &Path,
        session_id: &str,
    ) -> Result<()> {
        let mut record = ConversationModeRecord::load(root, session_id)?;
        record.conversation_mode = ConversationMode::Conversation;
        record.awaiting_agent_choice = true;
        record.initial_permission = None;
        record.save(root, session_id)?;
        self.conversation_modes.insert(session_id.to_owned());
        self.pending_conversation_starts.remove(session_id);
        Ok(())
    }

    pub(crate) fn open_promoted_agent_in_conversation(
        &mut self,
        root: &Path,
        session_id: &str,
        permission: &str,
    ) -> Result<()> {
        // The original shell has exited. Persist the view before the next graph
        // can schedule a terminal restart. Inspect will start the provider once.
        let mut record = ConversationModeRecord::load(root, session_id)?;
        record.conversation_mode = ConversationMode::Conversation;
        record.awaiting_agent_choice = false;
        let saved_default = if permission == "default" {
            self.session(session_id)?
                .and_then(|s| LaunchProfile::from_agent_kind(&s.kind))
                .and_then(|profile| profile.default_permission(root))
        } else {
            None
        };
        record.initial_permission = (permission != "default")
            .then(|| permission.to_owned())
            .or(saved_default);
        record.save(root, session_id)?;
        self.conversation_modes.insert(session_id.to_owned());
        self.pending_conversation_starts.insert(session_id.to_owned());
        Ok(())
    }

    pub(crate) fn return_promoted_agent_to_shell(
        &mut self,
        session_id: &str,
        profile: LaunchProfile,
    ) -> Result<()> {
        let id = (self.next_id)();
        let commit = sessions::return_promoted_agent_to_shell(
            &mut self.connection,
            &command(id.clone(), "session.shell-promote-rollback", id),
            session_id,
            profile,
            now(),
        )?;
        self.pending.push(OwnerEvent::Domain(commit));
        Ok(())
    }

    pub(crate) fn mark_shell_promotion_interrupted(&mut self, session_id: &str) -> Result<()> {
        let mut events = Vec::new();
        self.set_work_status(session_id, &mut events, |_| Some("interrupted"))
    }

    pub(crate) fn verify_claude_resume_file(&self, id: &str, session: &str) -> Result<()> {
        let shell = self.shells.get(id).context("Missing Claude process")?;
        let hook = shell.hook.as_ref().context("Missing Claude observer")?;
        let root = hook.claude_projects.as_deref().context("Unknown Claude profile")?;
        let path = provider_catalog::resume_transcript(root, Path::new(&shell.cwd), session)
            .context("找不到原会话记录，已保留当前会话")?;
        ensure!(path.metadata()?.len() > 0
            && hook.claude_transcript.as_deref().is_some_and(|reported| {
                reported == path || reported.canonicalize().ok().zip(path.canonicalize().ok())
                    .is_some_and(|(left, right)| left == right)
            }), "原会话记录无法核实，已取消切换");
        Ok(())
    }

    pub(crate) fn claude_permission_state(&mut self,id:&str,binding:&ClaudeBinding)->Result<ClaudePermissionState> {
        self.flush_claude_hooks(id);
        let shell=self.shells.get(id).context("Claude session ended")?;
        let hook=shell.hook.as_ref().context("Missing Claude observer")?;
        let session=&binding.provider_session_id;
        ensure!(hook.last_observation.as_ref().and_then(|o|o.identity.as_ref())==Some(session),"Claude session changed");
        let unwritten=hook.claude_startup && hook.claude_verified_start.as_ref()==Some(session)
            && hook.claude_empty_status && hook.claude_priced.is_none() && hook.last_submission.is_none()
            && !hook.context_session_ended && hook.last_observation.as_ref().is_some_and(|o|o.event=="SessionStart")
            && hook.claude_transcript.as_deref().is_some_and(|path| {
                let cwd=Path::new(&shell.cwd);
                claude_projects_for(cwd,&self.launch_environment()).is_some_and(|root|provider_catalog::unwritten_claude_session(&root,cwd,session,path))
            });
        let overrides=shell.gateway.as_ref().map(Gateway::permission_overrides).transpose()?.flatten();
        Ok(ClaudePermissionState{unwritten,overrides})
    }

    pub(crate) fn restore_claude_overrides(&self,id:&str,carry:crate::claude_request_gateway::PermissionOverrides)->Result<()> {
        self.shells.get(id).and_then(|s|s.gateway.as_ref()).context("Missing Claude gateway")?.restore_permission_overrides(carry);
        Ok(())
    }

    pub(crate) fn stop_for_permission_change(
        &mut self,
        session_id: &str,
    ) -> Result<Option<mpsc::Receiver<Result<()>>>> {
        self.flush_claude_hooks(session_id);
        self.shells
            .contains_key(session_id)
            .then(|| self.stop_for_provider_relaunch(session_id))
            .transpose()
    }

    fn flush_claude_hooks(&mut self, session_id: &str) {
        self.flush_handoff_source_hooks(session_id, "claude-code");
    }

    fn flush_handoff_source_hooks(&mut self, session_id: &str, provider: &str) {
        if !self
            .shells
            .get(session_id)
            .and_then(|shell| shell.hook.as_ref())
            .is_some_and(|hook| hook.profile.kind() == provider)
        {
            return;
        }
        let mut events = Vec::new();
        self.poll_provider_hook_messages(&mut events, HOOK_QUEUE_CAPACITY, |_, _, _| true);
        self.pending.extend(events);
    }

    pub(crate) fn permission_binding(&self, session_id: &str) -> Result<Option<ProviderBinding>> {
        let session = self
            .session(session_id)?
            .context(ACTIVE_PERMISSION_SESSION)?;
        ensure!(
            session.archived_at.is_none(),
            "archived Session permission mode cannot be modified"
        );
        let codex = session.kind == "codex";
        let antigravity = session.kind == "antigravity";
        ensure!(
            codex || antigravity || session.kind == "claude-code",
            "{ACTIVE_PERMISSION_SESSION}"
        );
        let shell = self.shells.get(session_id);
        ensure!(
            !shell.is_some_and(|shell| shell.retiring)
                && !self.waiting_for_provider_restore(session_id),
            "AI Session is already stopping or recovering"
        );
        let binding = if codex {
            self.codex_binding(session_id)?
        } else if antigravity {
            self.antigravity_binding(session_id)?
        } else {
            self.claude_binding(session_id)?
        };
        let Some(binding) = binding.filter(|binding| binding.resumable) else {
            if codex || antigravity {
                let shell = shell.context(ACTIVE_PERMISSION_SESSION)?;
                ensure!(
                    !shell.is_shell && !shell.ended && !shell.worker.is_finished(),
                    "{ACTIVE_PERMISSION_SESSION}"
                );
            } else {
                ensure!(
                    !shell.is_some_and(|shell| shell.is_shell),
                    "{ACTIVE_PERMISSION_SESSION}"
                );
            }
            let pending_fork = if codex {
                self.pending_codex_fork(session_id)?.is_some()
            } else if antigravity {
                self.pending_antigravity_fork(session_id)?.is_some()
            } else {
                self.pending_claude_fork(session_id)?.is_some()
            };
            ensure!(!pending_fork, "Card has an unconfirmed fork");
            return Ok(None);
        };
        let shell = shell.context(ACTIVE_PERMISSION_SESSION)?;
        ensure!(
            !shell.is_shell && !shell.ended && !shell.worker.is_finished(),
            "{ACTIVE_PERMISSION_SESSION}"
        );
        let identity = shell
            .hook
            .as_ref()
            .and_then(|hook| {
                if antigravity {
                    hook.antigravity.as_ref()?.run.conversation_id()
                } else {
                    hook.last_observation.as_ref()?.identity.as_deref()
                }
            })
            .context(ACTIVE_PERMISSION_SESSION)?;
        let same_identity = if codex {
            CodexResume::from_binding(&binding)
                .is_ok_and(|resume| Uuid::parse_str(identity) == Ok(resume.identity))
        } else {
            binding.provider_session_id == identity
        };
        ensure!(
            binding.restore_state == "none" && same_identity && binding.metadata.is_object(),
            "{ACTIVE_PERMISSION_SESSION}"
        );
        Ok(Some(binding))
    }

    pub(crate) fn write_provider_permission(
        &mut self,
        session_id: &str,
        binding_id: &str,
        permission: Option<&Value>,
    ) -> Result<()> {
        let id = (self.next_id)();
        let commit = sessions::write_provider_permission(
            &mut self.connection,
            &command(id.clone(), "session.set-permission-mode", id),
            session_id,
            binding_id,
            permission,
            now(),
        )?;
        self.pending.push(OwnerEvent::Domain(commit));
        Ok(())
    }

    pub(crate) fn launch_claude_permission(
        &mut self,
        session_id: &str,
        terminal: matou_native_terminal::TerminalOptions,
        plan: impl Into<PreparedClaudeLaunch>,
        binding: Option<&ClaudeBinding>,
        switching: bool,
    ) -> Result<String> {
        let plan = plan.into();
        let empty_switch = binding.is_some() && plan.launch.launch.argv.iter().any(|a| a == "--session-id");
        let mut resume = ResumeMonitor::for_permission_respawn(
            binding,
            plan.launch.permission_mode == "bypassPermissions",
        );
        if switching {
            ensure!(
                binding.is_some() && plan.launch.gateway.is_some(),
                "Missing Claude switch route"
            );
            resume.stop_trust();
        }
        self.launch_claude_with_monitor(
            session_id.to_owned(),
            terminal,
            plan,
            Some(resume),
            binding.and_then(|binding| binding.metadata.get("spawnRevision")),
            LaunchActivity::Record,
        )?;
        if switching && let Some(shell) = self.shells.get(session_id)
            && let Some(hook) = shell.hook.as_ref()
            && hook.launch_metadata["assignedRole"].is_null()
            && let Some(model) = hook.launch_metadata["model"].as_str()
            && let Some(gateway) = shell.gateway.as_ref()
        {
            // Some CLI builds keep the previous effort on resume, including
            // when thinking is explicitly disabled. Pin only this model's effort.
            gateway.set_direct_effort(model, hook.launch_metadata["effort"].as_str().map(str::to_owned));
        }
        if switching || empty_switch {
            let hook = self
                .shells
                .get_mut(session_id)
                .and_then(|s| s.hook.as_mut())
                .context("Missing Claude switch observer")?;
            hook.claude_switch = switching;
            hook.claude_empty_switch = empty_switch;
        }
        Ok(self.shells[session_id].run_id.clone())
    }

    pub(crate) fn finish_provider_startup(&mut self, session_id: &str, run_id: &str) -> Result<()> {
        self.check_provider_startup(session_id, run_id)?;
        self.replay_provider_startup(session_id, run_id);
        Ok(())
    }

    pub(crate) fn begin_promotion_process_check(&mut self, session_id: &str) -> Result<()> {
        let result = Arc::new(OnceLock::new());
        self.send(
            session_id,
            WorkerCommand::CheckProcess {
                result: Arc::clone(&result),
            },
        )?;
        self.shells
            .get_mut(session_id)
            .unwrap()
            .promotion_process_check = Some(result);
        Ok(())
    }

    pub(crate) fn finish_promotion_startup(
        &mut self,
        session_id: &str,
        run_id: &str,
    ) -> Result<bool> {
        let check = self
            .shells
            .get(session_id)
            .filter(|shell| shell.run_id == run_id && !shell.retiring)
            .and_then(RunningShell::promotion_process_result);
        match check {
            Some(Ok(())) => {
                #[cfg(debug_assertions)]
                if let Some(marker) = std::env::var_os("MATOU_TEST_HOLD_VERIFIED_PROMOTION") {
                    let marker = Path::new(&marker);
                    if !marker.exists() {
                        std::fs::write(marker, run_id)?;
                    }
                    return Ok(false);
                }
                self.replay_provider_startup(session_id, run_id);
                Ok(true)
            }
            Some(Err(error)) => anyhow::bail!("{error:#}"),
            None => {
                self.check_provider_startup(session_id, run_id)?;
                Ok(false)
            }
        }
    }

    pub(crate) fn keep_promotion_at_shutdown(&mut self, session_id: &str, run_id: &str) -> bool {
        let Some(shell) = self
            .shells
            .get_mut(session_id)
            .filter(|shell| shell.run_id == run_id)
        else {
            return false;
        };
        if shell.promotion_verified() {
            return true;
        }
        shell.promotion_process_check = None;
        false
    }

    fn replay_provider_startup(&mut self, session_id: &str, run_id: &str) {
        let mut events = Vec::new();
        self.apply_startup_observations(session_id, run_id, &mut events);
        self.pending.extend(events);
    }

    fn apply_startup_observations(
        &mut self,
        session_id: &str,
        run_id: &str,
        events: &mut Vec<OwnerEvent>,
    ) {
        let Some(shell) = self
            .shells
            .get_mut(session_id)
            .filter(|shell| shell.run_id == run_id && !shell.ended && !shell.retiring)
        else {
            return;
        };
        shell.provider_startup_pending = false;
        if let Some(hook) = &mut shell.hook {
            let observations = std::mem::take(&mut hook.pending_startup_observations);
            let dsh = std::mem::take(&mut hook.dsh_pending);
            let antigravity = hook
                .antigravity
                .as_mut()
                .map(|run| std::mem::take(&mut run.startup))
                .unwrap_or_default();
            for (scope, observation, received_at) in observations {
                self.apply_hook_at(scope, observation, received_at, events);
            }
            for (scope, payload) in dsh {
                self.apply_dsh_hook(scope, &payload, events);
            }
            for (scope, source, payload, received_at) in antigravity {
                self.apply_antigravity_hook(scope, source, payload, received_at, events);
            }
        }
    }

    pub(crate) fn check_provider_startup(&self, session_id: &str, run_id: &str) -> Result<bool> {
        let shell = self
            .shells
            .get(session_id)
            .filter(|shell| shell.run_id == run_id && !shell.retiring)
            .context("AI Session worker is no longer active")?;
        if shell.ended || shell.worker.is_finished() {
            if let Some(error) = &shell.exit_error {
                anyhow::bail!("{error}");
            }
            let exit_code: Option<i64> = self.connection.query_row(
                "SELECT exit_code FROM session_runs WHERE id = ?",
                [run_id],
                |row| row.get(0),
            )?;
            match exit_code {
                Some(code) => anyhow::bail!("process exited with code {code}"),
                None => anyhow::bail!("AI Session worker exited"),
            }
        }
        if let Some(error) = shell
            .hook
            .as_ref()
            .and_then(|hook| hook.permission_identity_error.as_ref())
        {
            anyhow::bail!("{error}");
        }
        Ok(shell.emitted_output)
    }

    pub(crate) fn agy_setup_prompt(&self, session_id: &str, run_id: &str) -> Option<crate::provider_resume::AgySetupPrompt> {
        self.shells
            .get(session_id)
            .filter(|s| s.run_id == run_id && !s.retiring && !s.ended)
            .and_then(|s| s.hook.as_ref())
            .filter(|h| h.last_submission.is_none() && h.last_observation.is_none())
            .and_then(|h| h.antigravity.as_ref())
            .filter(|a| a.initializing && a.run.untouched())
            .and_then(|a| a.setup_output.as_deref())
            .and_then(crate::provider_resume::agy_setup_prompt)
    }

    pub(crate) fn advance_authorized_agy_setup(&mut self,id:&str,run:&str,home:&Path)->Result<bool>{
        let Some(prompt)=self.agy_setup_prompt(id,run) else {return Ok(false)};
        let Some(agy)=self.shells.get_mut(id).and_then(|s|s.hook.as_mut()?.antigravity.as_mut()) else{return Ok(false)};
        let approval=agy.setup_approval.get_or_insert_with(||crate::provider_resume::AgySetupApproval::load(home));
        if !approval.consume(prompt,agy.setup_output.as_deref().unwrap_or_default()) {return Ok(false)}
        self.send_agy_setup_input(id,run,vec![b'\r'])?;
        Ok(true)
    }

    pub(crate) fn send_agy_setup_input(
        &mut self,
        session_id: &str,
        run_id: &str,
        bytes: Vec<u8>,
    ) -> Result<()> {
        use crate::provider_resume::AgySetupPrompt;
        let Some(prompt) = self.agy_setup_prompt(session_id, run_id) else {
            return Ok(());
        };
        let navigate = matches!(prompt, AgySetupPrompt::Theme | AgySetupPrompt::Workspace)
            && matches!(bytes.as_slice(), [0x1b, b'[' | b'O', b'A' | b'B']);
        let confirm = matches!(bytes.as_slice(), b"\r" | b"\n");
        if !navigate && !confirm && bytes.as_slice() != b"\x1b" {
            return Ok(());
        }
        let shell = self.shells.get_mut(session_id).unwrap();
        shell.worker.send(WorkerCommand::Write {
            bytes,
            origin: InputOrigin::StartupConfirmation,
            reply: mpsc::channel().0,
        })?;
        if !navigate {
            // The theme picker may be followed by a separate terms screen.
            // A new confirmation requires fresh output, never a queued Enter.
            let agy = shell.hook.as_mut().unwrap().antigravity.as_mut().unwrap();
            agy.setup_output = confirm.then(String::new);
        }
        Ok(())
    }

    pub(crate) fn waiting_for_permission_consent(&self, session_id: &str) -> bool {
        self.shells
            .get(session_id)
            .filter(|shell| !shell.provider_startup_pending && !shell.ended && !shell.retiring)
            .and_then(|shell| shell.hook.as_ref())
            .filter(|hook| hook.last_observation.is_none())
            .and_then(|hook| hook.resume.as_ref())
            .is_some_and(ResumeMonitor::waiting_for_bypass_consent)
    }

    pub(crate) fn send_permission_consent_input(
        &mut self,
        session_id: &str,
        bytes: Vec<u8>,
    ) -> Result<()> {
        let submitted = matches!(bytes.as_slice(), b"\r" | b"\n" | b"\x1b");
        let arrow = matches!(bytes.as_slice(), [0x1b, b'[' | b'O', b'A'..=b'D']);
        if !(submitted || arrow) || !self.waiting_for_permission_consent(session_id) {
            return Ok(());
        }
        let shell = self.shells.get_mut(session_id).expect("CLI consent run");
        let (reply, _) = mpsc::channel();
        shell.worker.send(WorkerCommand::Write {
            bytes,
            origin: InputOrigin::User,
            reply,
        })?;
        if submitted {
            let hook = shell.hook.as_mut().unwrap();
            hook.resume.as_mut().unwrap().submit_bypass_consent();
            hook.deadline = Some(Instant::now() + IDENTITY_TIMEOUT);
        }
        Ok(())
    }

    pub(crate) fn already_loaded_catalog_identity(
        &self,
        session_id: &str,
        provider_session_id: &str,
    ) -> Result<Option<Value>> {
        let Some(shell) = self.shells.get(session_id).filter(|shell| {
            !shell.ended
                && !shell.retiring
                && shell.hook.as_ref().is_some_and(|hook| {
                    hook.last_observation
                        .as_ref()
                        .and_then(|observation| observation.identity.as_deref())
                        == Some(provider_session_id)
                })
        }) else {
            return Ok(None);
        };
        Ok(self
            .claude_binding(session_id)?
            .filter(|binding| {
                binding.resumable && binding.provider_session_id == provider_session_id
            })
            .map(|binding| {
                json!({
                    "result": "confirmed",
                    "reason": "already-loaded",
                    "sessionId": session_id,
                    "runId": shell.run_id,
                    "provider": "claude-code",
                    "providerSessionId": provider_session_id,
                    "bindingId": binding.id,
                    "restoreState": binding.restore_state,
                    "restoreError": null,
                    "spawnRevision": binding.metadata["spawnRevision"],
                })
            }))
    }

    /// Resolve environment and geometry before calling. Startup handshaking stays
    /// on the runtime thread; subsequent session requests are forwarded without waiting.
    pub fn launch(
        &mut self,
        options: SessionOptions,
        restore_history: bool,
        divider: &str,
    ) -> Result<()> {
        self.launch_shell_with_activity(options, restore_history, divider, LaunchActivity::Record)
    }

    pub(crate) fn launch_shell_with_activity(
        &mut self,
        options: SessionOptions,
        restore_history: bool,
        divider: &str,
        activity: LaunchActivity,
    ) -> Result<()> {
        ensure!(
            options.launch.profile == LaunchProfile::Shell,
            "Provider launch requires a hook registration"
        );
        self.launch_run(
            options,
            restore_history,
            divider,
            None,
            None,
            None,
            activity,
        )
    }

    pub(crate) fn launch_claude(
        &mut self,
        session_id: String,
        terminal: matou_native_terminal::TerminalOptions,
        plan: impl Into<PreparedClaudeLaunch>,
        binding: Option<&ClaudeBinding>,
        activity: LaunchActivity,
    ) -> Result<()> {
        let resume = binding
            .filter(|binding| binding.resumable)
            .map(ResumeMonitor::new);
        self.launch_claude_with_monitor(
            session_id,
            terminal,
            plan.into(),
            resume,
            binding.and_then(|binding| binding.metadata.get("spawnRevision")),
            activity,
        )
    }

    pub(crate) fn launch_claude_catalog(
        &mut self,
        session_id: &str,
        terminal: matou_native_terminal::TerminalOptions,
        plan: PreparedClaudeLaunch,
        binding: &ClaudeBinding,
    ) -> Result<()> {
        self.launch_claude(
            session_id.to_owned(),
            terminal,
            plan,
            Some(binding),
            LaunchActivity::Record,
        )?;
        self.shells
            .get_mut(session_id)
            .and_then(|shell| shell.hook.as_mut())
            .expect("Claude catalog run has a registered hook")
            .claude_catalog_load = true;
        Ok(())
    }

    pub(crate) fn launch_claude_restore(
        &mut self,
        session_id: String,
        terminal: matou_native_terminal::TerminalOptions,
        mut plan: PreparedClaudeLaunch,
        binding: &ClaudeBinding,
        rebuild: Option<(String, String)>,
        continuation_transcript: Option<PathBuf>,
        activity: LaunchActivity,
    ) -> Result<()> {
        let mut monitor = ResumeMonitor::new(binding);
        monitor.claude_continuation_transcript = continuation_transcript;
        let fallback = if let Some((parent, child)) = rebuild {
            ensure!(
                child == binding.provider_session_id,
                "Fork rebuild binding changed"
            );
            ensure!(
                provider_resume::empty_fork_parent(
                    &self.connection,
                    &session_id,
                    binding,
                    SESSION_NOT_FOUND
                )?
                .as_deref()
                    == Some(parent.as_str()),
                "Fork rebuild no longer owns an empty child binding"
            );
            if let Some(error) = provider_resume::fork_rebuild_blocker(
                claude_projects(&plan.launch.launch).as_deref(),
                &parent,
                &child,
            ) {
                self.change_claude_restore(
                    &session_id,
                    ClaudeRestore::Fail {
                        binding_id: &binding.id,
                        error: &error,
                    },
                )?;
                anyhow::bail!("{error}");
            }
            monitor.rebuild_parent = Some(parent);
            None
        } else if let Some(parent) = self.empty_claude_fork_parent(&session_id, binding)? {
            let child = &binding.provider_session_id;
            let launch = plan.launch.for_fork_rebuild(&parent, child)?;
            if provider_resume::fork_rebuild_blocker(
                claude_projects(&plan.launch.launch).as_deref(),
                &parent,
                child,
            )
            .is_none()
            {
                self.change_claude_restore(&session_id, ClaudeRestore::Begin(&binding.id))?;
                plan.launch = launch;
                monitor.rebuild_parent = Some(parent);
                None
            } else {
                // A transcript may appear while the ordinary resume starts.
                let subscriptions = plan.subscriptions.as_ref().map(SessionSubscriptions::fork);
                Some(ClaudeForkRebuild {
                    parent,
                    child: child.clone(),
                    plan: PreparedClaudeLaunch {
                        launch,
                        subscriptions,
                    },
                    activity,
                })
            }
        } else {
            None
        };
        self.launch_claude_with_monitor(
            session_id.clone(),
            terminal,
            plan,
            Some(monitor),
            binding.metadata.get("spawnRevision"),
            activity,
        )?;
        self.shells
            .get_mut(&session_id)
            .unwrap()
            .hook
            .as_mut()
            .unwrap()
            .claude_fork_rebuild = fallback;
        Ok(())
    }

    pub(crate) fn launch_promoted_claude(
        &mut self,
        session_id: &str,
        terminal: matou_native_terminal::TerminalOptions,
        plan: impl Into<PreparedClaudeLaunch>,
    ) -> Result<String> {
        self.launch_claude(
            session_id.to_owned(),
            terminal,
            plan,
            None,
            LaunchActivity::Record,
        )?;
        let shell = self.shells.get_mut(session_id).unwrap();
        shell.provider_startup_pending = true;
        Ok(shell.run_id.clone())
    }

    pub(crate) fn subscription_access(
        &self,
    ) -> Option<crate::codex_launch::compaction::SubscriptionAccess> {
        Some(crate::codex_launch::compaction::SubscriptionAccess {
            service: self.subscriptions.clone()?,
            blocked: self.blocked_gateway_families.clone(),
        })
    }

    pub(crate) fn launch_codex(
        &mut self,
        session_id: &str,
        terminal: matou_native_terminal::TerminalOptions,
        plan: CodexLaunch,
        resume: Option<CodexResume>,
        promotion: bool,
        activity: LaunchActivity,
    ) -> Result<String> {
        let mut launch = plan.launch;
        launch.cols = terminal.cols;
        launch.rows = terminal.rows;
        let mut metadata = json!({
            "provider": "codex",
            "providerConfigId": plan.provider_config_id,
            "model": plan.model,
            "reasoningEffort": plan.reasoning_effort,
            "permissionMode": plan.permission_mode,
            "cwd": launch.cwd,
        });
        let key = if let Some(binding) = plan.agent_binding {
            metadata
                .as_object_mut()
                .unwrap()
                .extend(binding.as_object().unwrap().clone());
            "MATOU_CODEX_ROUTE_KEY"
        } else {
            "OPENAI_API_KEY"
        };
        let secrets = launch
            .env
            .get(std::ffi::OsStr::new(key))
            .and_then(|value| value.to_str())
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .into_iter()
            .chain(plan.search.as_ref().map(|s| s.token()))
            .collect();
        self.launch_run(
            SessionOptions {
                session_id: session_id.to_owned(),
                terminal,
                launch,
                journal: Default::default(),
                restored_history: Vec::new(),
                screen_recovery: None,
                collect_history: false,
            },
            false,
            "",
            Some((metadata, secrets, None, None, None, None)),
            resume,
            None,
            activity,
        )?;
        if let Some(warning) = plan.permission_warning {
            diagnostic(&mut self.pending, session_id, warning.into());
        }
        let shell = self.shells.get_mut(session_id).unwrap();
        shell.codex_router = plan.router;
        shell.search_router = plan.search;
        shell.provider_startup_pending = promotion;
        Ok(shell.run_id.clone())
    }

    pub(crate) fn launch_claude_fork(
        &mut self,
        session_id: String,
        terminal: matou_native_terminal::TerminalOptions,
        plan: impl Into<PreparedClaudeLaunch>,
        source_id: String,
        activity: LaunchActivity,
    ) -> Result<()> {
        let fork = self
            .pending_claude_fork(&session_id)?
            .filter(|fork| fork.source_id == source_id)
            .context("Fork launch no longer owns its pending operation")?;
        let handoff_source: Option<String> = self
            .connection
            .query_row(
                "SELECT source_session_id FROM session_fork_intents
             WHERE session_id = ? AND substr(submission_key, 1, length(?2)) = ?2",
                params![session_id, HANDOFF_FORK_KEY_PREFIX],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(source) = handoff_source {
            let binding = self
                .native_handoff_source_for_submission(&source, "claude-code")?
                .map_err(|reason| {
                    anyhow::anyhow!("Claude handoff cannot fork the source: {reason}")
                })?;
            ensure!(
                binding.provider_session_id == source_id,
                "Claude handoff source changed"
            );
        }
        self.verify_fork_source(&fork)?;
        let monitor = ResumeMonitor::for_id(source_id);
        self.launch_claude_with_monitor(
            session_id,
            terminal,
            plan.into(),
            Some(monitor),
            None,
            activity,
        )
    }

    fn launch_claude_with_monitor(
        &mut self,
        session_id: String,
        terminal: matou_native_terminal::TerminalOptions,
        prepared: PreparedClaudeLaunch,
        resume: Option<ResumeMonitor>,
        revision: Option<&Value>,
        activity: LaunchActivity,
    ) -> Result<()> {
        let PreparedClaudeLaunch {
            launch: plan,
            subscriptions,
        } = prepared;
        let bound_model = plan.model_for_binding().to_owned();
        let mut launch = plan.launch;
        launch.cols = terminal.cols;
        launch.rows = terminal.rows;
        if let Some(gateway) = &plan.gateway
            && gateway.requires_subscription_service()
        {
            ensure!(
                subscriptions.is_some(),
                LaunchIssue::ServiceNotStarted.localized(sessions::current_interface_locale(
                    sessions::read_locale_preference(&launch.data_root)
                ))
            );
        }
        if plan.exact_model && plan.effort.as_deref() == Some("none") {
            set_var(&mut launch.env, "MAX_THINKING_TOKENS".into(), "0".into());
        }
        let gateway = plan.gateway;
        let mut secrets = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"]
            .into_iter()
            .filter_map(|name| {
                launch
                    .env
                    .iter()
                    .find(|(key, _)| {
                        key.to_str()
                            .is_some_and(|key| key.eq_ignore_ascii_case(name))
                    })
                    .and_then(|(_, value)| value.to_str())
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
            })
            .collect::<Vec<_>>();
        if let Some(gateway) = &gateway {
            secrets.extend(
                gateway
                    .connections()
                    .filter(|connection| !connection.api_key.is_empty())
                    .map(|connection| connection.api_key.clone()),
            );
        }
        let safe = |value: &str| safe_hook_text(value, &secrets).unwrap_or("").to_owned();
        let mut metadata = json!({
            "providerConfigId": safe(&plan.provider_config_id), "model": safe(&bound_model),
            "permissionMode": safe(&plan.permission_mode), "cwd": safe(&launch.cwd.to_string_lossy()),
        });
        if plan.exact_model {
            metadata["modelSelection"] = json!("exact");
        }
        for (name, value) in [
            ("assignedRole", plan.assigned_role),
            (
                "effort",
                plan.effort
                    .as_deref()
                    .filter(|level| EFFORTS.contains(level)),
            ),
        ] {
            if let Some(value) = value.and_then(|value| safe_hook_text(value, &secrets)) {
                metadata[name] = json!(value);
            }
        }
        if let Some(revision) = revision {
            metadata["spawnRevision"] = revision.clone();
        }
        self.launch_run(
            SessionOptions {
                session_id,
                terminal,
                launch,
                journal: Default::default(),
                restored_history: Vec::new(),
                screen_recovery: None,
                collect_history: false,
            },
            false,
            "",
            Some((
                metadata,
                secrets,
                resume,
                gateway.map(|projection| (projection, plan.gateway_refresh)),
                subscriptions,
                plan.subscription_settings,
            )),
            None,
            None,
            activity,
        )
    }

    pub(crate) fn launch_dsh(
        &mut self,
        session_id: &str,
        terminal: matou_native_terminal::TerminalOptions,
        data_root: &Path,
        prepared: DshLaunch,
        promotion: bool,
        activity: LaunchActivity,
    ) -> Result<String> {
        let DshLaunch {
            bridges,
            search,
            switch,
            route,
            mut plan,
            config_dump,
            catalog_root,
            environment_handoff,
        } = prepared;
        let binding = if plan.mode.expected_session_id().is_some() {
            self.dsh_binding(session_id)?
        } else {
            None
        };
        let guard = if let Some(binding) = binding.as_ref().filter(|b| {
            self.launching_dsh.is_some() || b.metadata.get("restore_baseline").is_some()
        }) {
            ensure!(binding.resumable && binding.metadata["dshPermissionPending"].is_null(),
                "DSH permissions not confirmed");
            let saved: restore::Baseline = serde_json::from_value(binding.metadata["restore_baseline"].clone())?;
            let snapshot = self.launching_dsh.as_ref().unwrap_or(&saved);
            ensure!(saved.facts.id == binding.provider_session_id
                && saved.facts.dsh_created == snapshot.facts.dsh_created
                && saved.fingerprint == snapshot.fingerprint, "DSH binding changed");
            let checked = conversation::dsh::handoff::check_launch(&plan, snapshot)?;
            let store = dsh_history_root(Some(&plan.environment)).context("DSH store unavailable")?;
            Some(Box::new(conversation::dsh::handoff::Guard::new(checked, store)))
        } else {
            ensure!(self.launching_dsh.is_none(), "Missing original DSH session");
            None
        };
        let mut metadata = json!({
            "provider": "dsh", "cwd": plan.cwd,
            "dshProfile": plan.argv[0].to_str(),
            "dshProfileHash": dsh_launch::profile_hash(&config_dump),
            "spawnRevision": binding.as_ref().and_then(|binding| binding.metadata.get("spawnRevision")),
        });
        let mut secrets = Vec::new();
        let mut route_patch = None;
        let mut search_router = None;
        if let Some(route) = route {
            metadata
                .as_object_mut()
                .unwrap()
                .extend(route.binding().as_object().unwrap().clone());
            let choices = if dsh_launch::needs_adapter(&route) {
                Vec::new()
            } else {
                native_selection::dsh_choices(data_root, &route)?
            };
            let mut patch = bridges.apply(
                &route, &config_dump, &mut plan.environment, &mut metadata, &mut secrets, &choices,
            )?;
            if let Some((search, router)) = search {
                crate::agent_search::apply_dsh(&search, &router, &mut metadata, &mut patch, &mut plan.environment);
                secrets.push(router.token());
                search_router = Some(router);
            }
            route_patch = Some(patch);
        }
        self.launch_run(
            SessionOptions {
                session_id: session_id.to_owned(),
                terminal,
                journal: Default::default(),
                restored_history: Vec::new(),
                screen_recovery: None,
                collect_history: false,
                launch: matou_native_core::pty::ShellLaunch {
                    profile: LaunchProfile::Dsh,
                    executable: plan.executable,
                    argv: os_arguments(plan.argv)?,
                    cwd: plan.cwd,
                    data_root: data_root.to_owned(),
                    inherited_env: Default::default(),
                    env: plan.environment,
                    cols: terminal.cols,
                    rows: terminal.rows,
                },
            },
            false,
            "",
            Some((metadata, secrets, None, None, None, None)),
            None,
            Some(SpecialLaunch::Dsh {
                switch,
                route_patch,
                config_dump,
                catalog_root,
                binding,
                environment_handoff,
                guard,
            }),
            activity,
        )?;
        let shell = self.shells.get_mut(session_id).unwrap();
        shell.search_router = search_router;
        shell.dsh_adapter = bridges.active().then_some(bridges);
        shell.provider_startup_pending = promotion;
        Ok(shell.run_id.clone())
    }

    pub(crate) fn model_run(&self, session: &str) -> Option<&str> {
        self.shells.get(session).filter(|s| !s.retiring && !s.ended)
            .map(|s| s.run_id.as_str())
    }

    pub(crate) fn outside_codex_model(&self, session:&str)->Option<&(String,Option<String>)>{
        self.shells.get(session)?.hook.as_ref()?.codex_model.as_ref()?.outside.as_ref()
    }

    pub(crate) fn model_card_status(&self, session: &str) -> Result<(String, String)> {
        let shell = self
            .shells
            .get(session)
            .filter(|s| !s.retiring && !s.ended && !s.provider_startup_pending)
            .context("No active model session")?;
        let status = self.connection.query_row(
            "SELECT work_status FROM sessions WHERE id = ? AND archived_at IS NULL",
            [session],
            |row| row.get(0),
        )?;
        let status = if status == "idle" && self.claude_checking_input(session) {
            "checking-input".to_owned()
        } else { status };
        Ok((shell.run_id.clone(), status))
    }

    pub(crate) fn claude_live_role(
        &self,
        session: &str,
        run: &str,
        id: &str,
    ) -> Option<(String, String, String)> {
        let shell = self.shells.get(session)?;
        let hook = shell.hook.as_ref()?;
        if shell.run_id != run
            || shell.retiring
            || shell.ended
            || shell.provider_startup_pending
            || hook.context_session_ended
            || hook.claude_verified_start.as_deref() != Some(id)
            || hook.last_observation.as_ref()?.identity.as_deref()? != id
        {
            return None;
        }
        let selector = &hook.claude_model_statusline.as_ref()?.0;
        let (provider, model) = shell.gateway.as_ref()?.managed_role(selector)?;
        Some((
            selector.strip_prefix("matou-role/")?.into(),
            safe_hook_text(&provider, &hook.secrets)?.into(),
            safe_hook_text(&model, &hook.secrets)?.into(),
        ))
    }

    pub(crate) fn claude_picker_ready(&self, id: &str, run: &str) -> bool {
        self.shells.get(id).filter(|shell| shell.run_id == run)
            .and_then(|shell| shell.hook.as_ref())
            .is_some_and(|hook| hook.claude_picker_ready && hook.deadline.is_none())
    }

    pub(crate) fn official_tui_ready(&self, session: &str, run: &str) -> bool {
        self.shells
            .get(session)
            .filter(|shell| {
                !shell.ended && !shell.retiring && !shell.worker.is_finished() && shell.run_id == run
            })
            .and_then(|shell| shell.hook.as_ref())
            .is_some_and(|hook| hook.official_tui_ready && hook.deadline.is_none())
    }

    pub(crate) fn agy_observed_official_status(
        &self,
        session: &str,
        run: &str,
    ) -> Option<(String, u64, Instant)> {
        let shell = self.shells.get(session).filter(|s| {
            !s.ended && !s.retiring && !s.worker.is_finished() && s.run_id == run
        })?;
        shell
            .hook
            .as_ref()?
            .antigravity
            .as_ref()?
            .last_official_status
            .clone()
    }

    pub(crate) fn initial_claude_effort(&self, id: &str) -> Option<&str> {
        let hook = self.shells.get(id)?.hook.as_ref()?;
        hook.launch_metadata["effort"].is_null().then_some(hook.claude_initial_effort.as_deref())?
    }

    pub(crate) fn native_claude_effort(&self, id: &str) -> Option<&str> {
        self.shells.get(id)?.hook.as_ref()?.claude_native_effort.as_deref()
    }

    pub(crate) fn direct_claude_gateway(&self,session:&str,run:&str,id:&str)->Option<(&Gateway,&str,&str,Option<u64>)> {
        let shell=self.shells.get(session)?;
        let hook=shell.hook.as_ref()?;
        if shell.run_id!=run || shell.retiring || shell.ended || shell.provider_startup_pending || hook.context_session_ended
            || hook.claude_verified_start.as_deref()!=Some(id) || hook.last_observation.as_ref()?.identity.as_deref()!=Some(id) {return None;}
        let (selector,selection)=hook.claude_model_statusline.as_ref()?;
        let gateway=shell.gateway.as_ref()?;
        let projection=gateway.switch_projection()?;
        let source=projection.source.as_ref()?;
        if source.subscription.is_some() || source.official_oauth.is_some() || !projection.role_assignments().is_empty() || projection.request_role(selector).is_some() {return None;}
        Some((gateway,selector,selection.model(),hook.claude_priced))
    }

    pub(crate) fn confirm_claude_role_effort(
        &self, session: &str, run: &str, id: &str, role: &str, level: &str,
    ) -> bool {
        if self.native_claude_effort(session) != Some(level) {
            return false;
        }
        let Some(gateway) = self.effort_gateway(session, run, id, role) else { return false };
        // Re-selecting the CLI's current level after "none" emits no delta.
        // The verified picker completion is the user's explicit selection.
        gateway.effort_status(role).is_some_and(|(_, current)| current.as_deref() == Some(level))
            || Self::record_native_role_effort(
                &self.connection, session, gateway, &format!("matou-role/{role}"), level,
            ).is_ok()
    }

    pub(crate) fn effort_gateway(&self,session:&str,run:&str,id:&str,role:&str) -> Option<&Gateway> {
        if self.claude_live_role(session,run,id)?.0 != role {return None;}
        self.shells.get(session)?.gateway.as_ref()
    }

    pub(crate) fn claude_switch_snapshot(
        &self,
        session: &str,
        run: &str,
        id: &str,
        bound_permission: &str,
    ) -> Option<(
        u64,
        Arc<matou_native_core::provider_launch::ClaudeGatewayProjection>,
    )> {
        self.claude_live_role(session, run, id)?;
        let shell = self.shells.get(session)?;
        let hook = shell.hook.as_ref()?;
        // A restart may preserve an already active mode, never elevate it.
        if hook.deadline.is_some() || hook.launch_metadata["permissionMode"] != bound_permission {
            return None;
        }
        let gateway = shell.gateway.as_ref()?;
        let reported = hook
            .hud
            .context_metrics(gateway.context_usage())
            .1
            .unwrap_or(0);
        Some((
            match hook.claude_priced {
                Some(priced) => reported.max(priced),
                None if reported == 0
                    && hook.claude_startup
                    && hook.claude_empty_status
                    && hook.last_submission.is_none()
                    && hook.last_observation.as_ref()?.event == "SessionStart"
                    && crate::provider_catalog::unwritten_claude_session(
                        &claude_projects_for(Path::new(&shell.cwd), &self.launch_environment())?,
                        Path::new(&shell.cwd),
                        id,
                        hook.claude_transcript.as_deref()?,
                    ) =>
                {
                    0
                }
                None => return None,
            },
            gateway.switch_projection()?,
        ))
    }

    pub(crate) fn dsh_switch_usage(
        &self,
        session: &str,
        run: &str,
        binding: &ProviderBinding,
    ) -> Result<u64> {
        let id = &binding.provider_session_id;
        self.shells
            .get(session)
            .filter(|s| s.run_id == run && !s.retiring && !s.ended && !s.provider_startup_pending)
            .and_then(|s| s.hook.as_ref())
            .filter(|h| {
                h.deadline.is_none()
                    && h.standard_pending.is_none()
                    && (!binding.metadata["agentCompaction"].is_object() || h.dsh_standard)
                    && [
                        "model",
                        "providerSource",
                        "providerConfigId",
                        "agentEndpointHash",
                        "agentEffort",
                        "agentContextWindow",
                        "agentCompaction",
                        "agentViaChat", "agentCompactionViaChat", "agentCompactionHash",
                        "agentCompactionEffort",
                        "agentWebSearch",
                        "agentWebSearchHash",
                        "agentWebSearchEffort",
                    ]
                    .iter()
                    .all(|key| h.launch_metadata[*key] == binding.metadata[*key])
            })
            .and_then(|h| h.dsh_usage.as_ref())
            .filter(|(session_id, _, at)| session_id == id && at.elapsed() < Duration::from_secs(3))
            .map(|(_, used, _)| *used)
            .context("DSH selection or capacity unconfirmed")
    }

    pub(crate) fn empty_launch(&self, id: &str, run: &str) -> Option<Value> {
        let shell = self.shells.get(id)?;
        let h = shell.hook.as_ref()?;
        let (_, status) = self.model_card_status(id).ok()?;
        if shell.run_id != run
            || shell.worker.is_finished()
            || h.fork.is_some()
            || h.last_submission.is_some()
            || h.context_session_ended
            || !matches!(status.as_str(), "idle" | "starting")
        {
            return None;
        }
        let mut meta = h.launch_metadata.clone();
        match h.profile {
            LaunchProfile::Codex
                if h.codex_resume.is_none()
                    && h.last_observation.is_none()
                    && meta["providerSource"] == crate::codex_launch::NATIVE
                    && shell.emitted_output
                    && meta["model"].as_str().is_some_and(|m| {
                        !m.is_empty()
                            && h.codex_model
                                .as_ref()
                                .is_none_or(|live| live.title_matches_or_absent(m))
                    }) => {}
            LaunchProfile::Codex
                if h.codex_resume.is_none()
                    && h.last_observation.is_none()
                    && h.codex_model.as_ref()?.empty_model(
                        h.hot_override
                            .as_ref()
                            .map(|o| o.launch_model.as_str())
                            .or_else(|| meta["model"].as_str())?,
                    )
                    && crate::codex_launch::default_title(
                        Path::new(&shell.cwd),
                        &self.launch_environment(),
                    ) => {}
            LaunchProfile::Dsh
                if matches!(h.dsh, Some(DshObservation::Fresh(_)))
                    && h.standard_pending.is_none()
                    && h.dsh_empty?.elapsed() < Duration::from_secs(3) => {}
            LaunchProfile::Antigravity => {
                let agy = h.antigravity.as_ref()?;
                if !agy.run.untouched() || agy.fork_pending || agy.binding.is_some() {
                    return None;
                }
                let (model, hash, window) = agy.empty_route.as_ref()?;
                let (model, window) = if let Some(hot) = &h.hot_override {
                    (hot.model.as_str(), hot.window)
                } else {
                    (model.as_str(), *window)
                };
                meta["model"] = json!(model);
                if hash == &antigravity_launch::endpoint_hash(antigravity_launch::OFFICIAL) {
                    let digest = meta["agentOAuthIdentity"]
                        .as_str()
                        .or(agy.oauth_candidate.as_deref())?
                        .to_owned();
                    meta["agentOAuthIdentity"] = json!(digest);
                    let mut official = json!({"model":model,"contextWindow":window});
                    if let Some(label) = antigravity_launch::official_display_name(&meta) {
                        official["displayName"] = json!(label);
                    }
                    meta["agentOfficial"] = official;
                    meta["providerSource"] = json!(antigravity_launch::OAUTH);
                    meta["providerConfigId"] = json!("");
                    meta["agentEndpointHash"] = json!(hash);
                }
            }
            _ => return None,
        }
        Some(meta)
    }

    pub(crate) fn agy_oauth_identity(&self, session: &str) -> Option<String> {
        let hook = self.shells.get(session)?.hook.as_ref()?;
        let agy = hook.antigravity.as_ref()?;
        hook.launch_metadata["agentOAuthIdentity"]
            .as_str()
            .or(agy.oauth_candidate.as_deref())
            .map(str::to_owned)
    }

    pub(crate) fn agy_has_unconfirmed_official(&self, session: &str) -> bool {
        let Some(hook) = self.shells.get(session).and_then(|s| s.hook.as_ref()) else {
            return false;
        };
        let Some(agy) = hook.antigravity.as_ref() else {
            return false;
        };
        let has_id = hook.launch_metadata["agentOAuthIdentity"].is_string()
            || agy.oauth_candidate.is_some();
        if has_id {
            return false;
        }
        let official_hash = antigravity_launch::endpoint_hash(antigravity_launch::OFFICIAL);
        agy.observed_native
            .as_ref()
            .is_some_and(|(_, hash, _)| hash == &official_hash)
            || agy
                .live_route
                .as_ref()
                .is_some_and(|(_, hash, _)| hash == &official_hash)
    }

    pub(crate) fn confirm_agy_oauth(&mut self, session: &str, digest: &str) -> bool {
        let Some(hook) = self.shells.get_mut(session).and_then(|s| s.hook.as_mut()) else {
            return false;
        };
        let Some(agy) = hook.antigravity.as_mut() else {
            return false;
        };
        let had = hook.launch_metadata["agentOAuthIdentity"].as_str() == Some(digest)
            && agy.empty_route.is_some();
        agy.oauth_candidate = Some(digest.to_owned());
        hook.launch_metadata["agentOAuthIdentity"] = json!(digest);
        if agy.empty_route.is_none()
            && agy.run.untouched()
            && hook.last_submission.is_none()
            && hook.launch_metadata["providerSource"].is_null()
            && let Some(observed) = agy.observed_native.clone()
        {
            agy.empty_route = Some(observed);
        }
        !had
    }

    pub(crate) fn codex_native_status(
        &self,
        session: &str,
        run: &str,
    ) -> Option<CodexNativeStatus> {
        let shell = self
            .shells
            .get(session)
            .filter(|s| !s.ended && !s.retiring && !s.worker.is_finished() && s.run_id == run)?;
        let hook = shell.hook.as_ref()?;
        if hook.profile != LaunchProfile::Codex {
            return None;
        }
        let safe = |value: &str| safe_hook_text(value, &hook.secrets).is_some();
        let hud = hook.codex.as_ref().map(|c| c.hud_projection(safe));
        let model = hook
            .official_codex_override
            .as_ref()
            .map(|ov| ov.model.as_str())
            .or_else(|| hud.as_ref().and_then(|h| h["model"].as_str()))
            .or_else(|| hook.launch_metadata["model"].as_str())
            .filter(|m| !m.is_empty() && safe(m))
            .map(str::to_owned);
        let effort = hook
            .official_codex_override
            .as_ref()
            .and_then(|ov| ov.effort.as_deref())
            .or_else(|| hud.as_ref().and_then(|h| h["effort"].as_str()))
            .or_else(|| hook.launch_metadata["agentEffort"].as_str())
            .or_else(|| hook.launch_metadata["reasoningEffort"].as_str())
            .filter(|v| !v.is_empty())
            .map(str::to_owned);
        let used = hud
            .as_ref()
            .and_then(|h| h["contextUsedTokens"].as_u64());
        Some(CodexNativeStatus {
            is_fresh: hook.codex_resume.is_none()
                && hook.last_submission.is_none()
                && hook.last_observation.is_none(),
            emitted_output: shell.emitted_output,
            launch_metadata: hook.launch_metadata.clone(),
            model,
            effort,
            used,
            permission_mode: hook.launch_metadata["permissionMode"]
                .as_str()
                .map(str::to_owned),
        })
    }

    pub(crate) fn has_hot_proxy(&self, session: &str, run: &str, agent: &str) -> bool {
        let Some(shell) = self
            .shells
            .get(session)
            .filter(|s| !s.ended && !s.retiring && !s.worker.is_finished() && s.run_id == run)
        else {
            return false;
        };
        match agent {
            // Security red line: ONLY third-party API-key loopback proxies return true.
            // Official Google OAuth, OpenAI Official, and Anthropic subscriptions never do.
            "antigravity" => shell
                .search_router
                .as_ref()
                .is_some_and(crate::agent_search::Router::has_hot_chat),
            "codex" => shell
                .codex_router
                .as_ref()
                .is_some_and(crate::codex_launch::compaction::Router::has_hot_primary),
            "dsh" => shell.dsh_adapter.as_ref().and_then(crate::dsh_bridges::Bridges::hot).is_some(),
            "claude-code" => shell
                .gateway
                .as_ref()
                .and_then(Gateway::switch_projection)
                .is_some_and(|p| {
                    p.source
                        .as_ref()
                        .is_some_and(|s| s.subscription.is_none() && s.official_oauth.is_none())
                }),
            _ => false,
        }
    }

    pub(crate) fn hot_model_label(&self, session: &str) -> Option<&str> {
        let hook = self.shells.get(session)?.hook.as_ref()?;
        let model = hook.hot_override.as_ref()?.model.as_str();
        safe_hook_text(model, &hook.secrets)
    }

    pub(crate) fn apply_hot_third_party_switch(
        &mut self,
        session: &str,
        run: &str,
        agent: &str,
        binding: Option<&ProviderBinding>,
        route: &matou_native_core::provider_config::AgentRoute,
        effort: Option<String>,
    ) -> Result<()> {
        ensure!(
            self.has_hot_proxy(session, run, agent),
            "当前连接不支持免重启热切换"
        );
        let shell = self.shells.get_mut(session).context("Missing card")?;
        let updated = match agent {
            "antigravity" => shell.search_router.as_ref().is_some_and(|r| {
                r.update_chat_target(crate::chat_adapter::HotTarget {
                    model: route.target.model.clone(),
                    capacity: route.capacity,
                    effort: effort.clone(),
                    thinking_switch: route.thinking_switch,
                })
            }),
            "codex" => shell.codex_router.as_ref().is_some_and(|r| {
                r.update_primary(
                    route.target.model.clone(),
                    route.capacity,
                    effort.clone(),
                    route.thinking_switch,
                )
            }),
            "dsh" => {
                if let Some(adapter) = shell.dsh_adapter.as_ref().and_then(crate::dsh_bridges::Bridges::hot) {
                    adapter.update_target(crate::chat_adapter::HotTarget {
                        model: route.target.model.clone(),
                        capacity: route.capacity,
                        effort: effort.clone(),
                        thinking_switch: route.thinking_switch,
                    });
                    true
                } else {
                    false
                }
            }
            _ => false,
        };
        ensure!(updated, "本地代理未就绪，无法热切换");
        let hook = shell.hook.as_mut().context("Missing hook")?;
        let launch_model = hook
            .hot_override
            .as_ref()
            .map(|o| o.launch_model.clone())
            .or_else(|| hook.launch_metadata["expectedModel"].as_str().map(str::to_owned))
            .or_else(|| hook.launch_metadata["model"].as_str().map(str::to_owned))
            .unwrap_or_else(|| route.target.model.clone());
        hook.hot_override = Some(HotOverride {
            launch_model,
            model: route.target.model.clone(),
            window: route.capacity,
        });
        hook.launch_metadata["model"] = json!(route.target.model);
        hook.launch_metadata["agentEffort"] = json!(effort);
        if hook.launch_metadata["agentContextWindow"]
            .as_u64()
            .is_some_and(|existing| existing > route.capacity)
        {
            hook.launch_metadata["agentContextWindow"] = json!(route.capacity);
        }
        if agent == "antigravity" {
            if !hook.launch_metadata["agentWindows"].is_object() {
                hook.launch_metadata["agentWindows"] = json!({});
            }
            hook.launch_metadata["agentWindows"][&route.target.model] = json!(route.capacity);
        }
        if agent == "codex" {
            hook.launch_metadata["reasoningEffort"] = json!(effort);
        }
        if let Some(agy) = hook.antigravity.as_mut() {
            if let Some((_, hash, _)) = agy.empty_route.clone() {
                agy.empty_route = Some((route.target.model.clone(), hash, route.capacity));
            }
            if let Some((_, hash, _)) = agy.live_route.clone() {
                agy.live_route = Some((route.target.model.clone(), hash, route.capacity));
            }
        }
        hook.hud.ingest_provider(
            &json!({
                "model": {"id": route.target.model},
                "context_window": {"context_window_size": route.capacity}
            }),
            now() as f64,
        );
        hook.sync_gateway_context();
        if let Some(binding) = binding {
            let id = (self.next_id)();
            let commit = sessions::record_hot_card_selection(
                &mut self.connection,
                &command(id.clone(), "agent-switch.hot-selection", id),
                session,
                run,
                &self.generation,
                binding,
                &route.target.model,
                effort.as_deref(),
                Some(route.capacity),
                now(),
            )?;
            self.pending.push(OwnerEvent::Domain(commit));
        }
        self.context_cards_changed = true;
        Ok(())
    }

    pub(crate) fn apply_hot_claude_direct(
        &mut self,
        session: &str,
        run: &str,
        binding: &ProviderBinding,
        provider_id: &str,
        target_model: &str,
        target_window: u64,
        effort: Option<String>,
    ) -> Result<()> {
        ensure!(
            self.has_hot_proxy(session, run, "claude-code"),
            "当前连接不支持免重启热切换"
        );
        let (gateway, selector, _, _) = self
            .direct_claude_gateway(session, run, &binding.provider_session_id)
            .context("Claude gateway unavailable")?;
        let selector = selector.to_owned();
        let model_override = (target_model != selector).then(|| target_model.to_owned());
        gateway.set_direct_override(
            &selector,
            model_override,
            Some(target_window),
            effort.clone(),
        );
        let shell = self.shells.get_mut(session).context("Missing card")?;
        let hook = shell.hook.as_mut().context("Missing hook")?;
        hook.hot_override = Some(HotOverride {
            launch_model: selector.clone(),
            model: target_model.to_owned(),
            window: target_window,
        });
        hook.launch_metadata["model"] = json!(target_model);
        hook.launch_metadata["effort"] = json!(effort);
        hook.hud.ingest_provider(
            &json!({
                "model": {"id": target_model},
                "context_window": {"context_window_size": target_window}
            }),
            now() as f64,
        );
        hook.sync_gateway_context();
        if let Some(mut selected) = ClaudeModelSelection::new(provider_id, target_model, None, None) {
            if let Some(level) = effort.as_deref() {
                selected.set_direct_effort(level);
            }
            let id = (self.next_id)();
            if let Some(commit) = sessions::record_claude_model_selection(
                &mut self.connection,
                &command(id.clone(), "agent-switch.hot-claude-selection", id),
                &sessions::ClaudeModelUpdate {
                    session_id: session,
                    run_id: run,
                    generation: &self.generation,
                    provider_session_id: &binding.provider_session_id,
                    selected: &selected,
                },
                now(),
            )? {
                self.pending.push(OwnerEvent::Domain(commit));
            }
        }
        self.context_cards_changed = true;
        Ok(())
    }

    pub(crate) fn apply_official_agy_in_place(
        &mut self,
        session: &str,
        run: &str,
        binding: Option<&ProviderBinding>,
        slug: &str,
        display_name: &str,
        window: u64,
    ) -> Result<()> {
        let official_hash = antigravity_launch::endpoint_hash(antigravity_launch::OFFICIAL);
        let shell = self
            .shells
            .get_mut(session)
            .filter(|s| !s.ended && !s.retiring && !s.worker.is_finished() && s.run_id == run)
            .context("Official Antigravity card no longer running")?;
        let hook = shell.hook.as_mut().context("Missing Antigravity hook")?;
        let agy = hook.antigravity.as_mut().context("Missing Antigravity state")?;
        let official_root = antigravity_launch::endpoint_hash(&agy.catalog_root.to_string_lossy());
        let oauth_identity = hook.launch_metadata["agentOAuthIdentity"]
            .as_str()
            .or(agy.oauth_candidate.as_deref())
            .map(str::to_owned);

        hook.launch_metadata["providerSource"] = json!(antigravity_launch::OAUTH);
        hook.launch_metadata["providerConfigId"] = json!("");
        hook.launch_metadata["model"] = json!(slug);
        hook.launch_metadata["expectedModel"] = json!(slug);
        hook.launch_metadata["expectedModelDisplay"] = json!(display_name);
        hook.launch_metadata["agentEndpointHash"] = json!(official_hash);
        hook.launch_metadata["agentEffort"] = Value::Null;
        hook.launch_metadata["agentOfficialRoot"] = json!(official_root);
        hook.launch_metadata["agentOfficial"] = json!({
            "model": slug,
            "displayName": display_name,
            "contextWindow": window,
        });
        if let Some(digest) = &oauth_identity {
            hook.launch_metadata["agentOAuthIdentity"] = json!(digest);
        }
        agy.official_window = Some(window);
        if agy.run.untouched() && agy.binding.is_none() {
            agy.empty_route = Some((slug.to_owned(), official_hash.clone(), window));
        } else {
            agy.live_route = Some((slug.to_owned(), official_hash.clone(), window));
        }
        hook.hud.ingest_provider(
            &json!({
                "model": {"id": display_name},
                "context_window": {"context_window_size": window},
            }),
            now() as f64,
        );
        if let Some(binding) = binding {
            let mut patch = json!({
                "providerSource": antigravity_launch::OAUTH,
                "providerConfigId": "",
                "model": slug,
                "expectedModel": slug,
                "expectedModelDisplay": display_name,
                "agentEndpointHash": official_hash,
                "agentEffort": Value::Null,
                "agentOfficialRoot": official_root,
                "agentOfficial": {
                    "model": slug,
                    "displayName": display_name,
                    "contextWindow": window,
                },
            });
            if let Some(digest) = &oauth_identity {
                patch["agentOAuthIdentity"] = json!(digest);
            }
            let id = (self.next_id)();
            let commit = sessions::record_official_card_selection(
                &mut self.connection,
                &command(id.clone(), "agent-switch.official-agy-selection", id),
                session,
                run,
                &self.generation,
                binding,
                &patch,
                now(),
            )?;
            self.pending.push(OwnerEvent::Domain(commit));
        }
        self.context_cards_changed = true;
        Ok(())
    }

    pub(crate) fn apply_official_codex_in_place(
        &mut self,
        session: &str,
        run: &str,
        binding: Option<&ProviderBinding>,
        slug: &str,
        effort: Option<String>,
        window: u64,
    ) -> Result<()> {
        let shell = self
            .shells
            .get_mut(session)
            .filter(|s| !s.ended && !s.retiring && !s.worker.is_finished() && s.run_id == run)
            .context("Official Codex card no longer running")?;
        let hook = shell.hook.as_mut().context("Missing Codex hook")?;
        hook.official_codex_override = Some(OfficialCodexOverride {
            model: slug.to_owned(),
            effort: effort.clone(),
            window,
        });
        hook.launch_metadata["provider"] = json!("codex");
        hook.launch_metadata["providerSource"] = json!(crate::codex_launch::NATIVE);
        hook.launch_metadata["providerConfigId"] = json!("");
        hook.launch_metadata["model"] = json!(slug);
        hook.launch_metadata["agentEndpointHash"] =
            json!(crate::host::agent_switch::official_codex::OFFICIAL_HASH);
        hook.launch_metadata["agentViaChat"] = Value::Null;
        hook.launch_metadata["agentEffort"] = json!(effort);
        hook.launch_metadata["reasoningEffort"] = json!(effort);
        hook.launch_metadata["agentContextWindow"] = json!(window);
        hook.hud.ingest_provider(
            &json!({
                "model": {"id": slug},
                "context_window": {"context_window_size": window},
            }),
            now() as f64,
        );
        if let Some(binding) = binding {
            let patch = json!({
                "provider": "codex",
                "providerSource": crate::codex_launch::NATIVE,
                "providerConfigId": "",
                "model": slug,
                "agentEndpointHash": crate::host::agent_switch::official_codex::OFFICIAL_HASH,
                "agentViaChat": Value::Null,
                "agentEffort": effort,
                "reasoningEffort": effort,
                "agentContextWindow": window,
            });
            let id = (self.next_id)();
            let commit = sessions::record_official_card_selection(
                &mut self.connection,
                &command(id.clone(), "agent-switch.official-codex-selection", id),
                session,
                run,
                &self.generation,
                binding,
                &patch,
                now(),
            )?;
            self.pending.push(OwnerEvent::Domain(commit));
        }
        self.context_cards_changed = true;
        Ok(())
    }

    pub(crate) fn agy_live_official(&self, session: &str, run: &str) -> Option<(String, u64)> {
        let shell = self.shells.get(session)?;
        if shell.run_id != run || shell.retiring || shell.ended {
            return None;
        }
        let agy = shell.hook.as_ref()?.antigravity.as_ref()?;
        let official_hash = antigravity_launch::endpoint_hash(antigravity_launch::OFFICIAL);
        let (model, hash, window) = agy
            .live_route
            .as_ref()
            .or(agy.empty_route.as_ref())
            .or(agy.observed_native.as_ref())?;
        (hash == &official_hash && *window > 0).then(|| (model.clone(), *window))
    }

    pub(crate) fn agy_transport(
        &self,
        session: &str,
        run: &str,
        id: &str,
        model: &str,
        hash: &str,
    ) -> Option<u64> {
        let shell = self.shells.get(session)?;
        let hook = shell.hook.as_ref()?;
        let agy = hook.antigravity.as_ref()?;
        let (actual, endpoint, window) = agy.live_route.as_ref()?;
        let model_ok = actual == model
            || antigravity_launch::matches_official_model(&hook.launch_metadata, model, actual);
        (shell.run_id == run
            && agy.run.conversation_id() == Some(id)
            && model_ok
            && endpoint == hash)
            .then_some(*window)
    }

    pub(crate) fn antigravity_switch_usage(&self, session: &str, run: &str) -> Result<u64> {
        let shell = self
            .shells
            .get(session)
            .filter(|s| s.run_id == run && !s.retiring && !s.ended)
            .context("Stale session run")?;
        let hook = shell
            .hook
            .as_ref()
            .filter(|h| h.antigravity.is_some())
            .context("Not an Antigravity card")?;
        if let Some(used) = hook.hud.context_usage().0 {
            return Ok(used);
        }
        let agy = hook.antigravity.as_ref().context("Not an Antigravity card")?;
        let pct = hook.hud.snapshot(now() as f64).context_percent;
        // After a failed first turn (0% reported, no completed assistant turn yet),
        // usage is legitimately 0 tokens rather than unknown.
        if pct == Some(0.0)
            || (!agy.run.can_fork()
                && hook.hud.context_usage().1.is_some()
                && pct.is_none_or(|p| p == 0.0))
        {
            return Ok(0);
        }
        anyhow::bail!("Current context usage unknown")
    }

    pub(crate) fn launch_antigravity(
        &mut self,
        session_id: &str,
        terminal: matou_native_terminal::TerminalOptions,
        data_root: &Path,
        plan: antigravity_launch::LaunchPlan,
        permission: AntigravityPermission,
        promotion: bool,
        activity: LaunchActivity,
    ) -> Result<String> {
        let binding = match &plan.mode {
            AntigravityMode::Resume(expected) => {
                let binding = self
                    .antigravity_binding(session_id)?
                    .filter(|binding| binding.resumable && &binding.provider_session_id == expected)
                    .context("Antigravity restore binding changed")?;
                Some(binding)
            }
            AntigravityMode::Fork(parent) => {
                let fork = self
                    .pending_antigravity_fork(session_id)?
                    .filter(|fork| &fork.source_id == parent)
                    .context("Antigravity fork intent changed")?;
                self.verify_fork_source(&fork)?;
                None
            }
            AntigravityMode::Fresh => None,
        };
        let (plan, permission, guard) = if let Some(bound) = binding.as_ref().filter(|b| {
            self.launching_ag.is_some() || !b.metadata["restore_baseline"].is_null()
        }) {
            let saved: restore::Baseline = if let Some(transfer) = &self.launching_ag
                && transfer.first_from_terminal && bound.metadata["restore_baseline"].is_null() {
                // Rollback of the first attempt uses the original terminal's
                // live receipt. There is no prior conversation client.
                transfer.settings.clone()
            } else {
                serde_json::from_value(bound.metadata["restore_baseline"].clone())
                    .map_err(|_| anyhow::anyhow!(UNVERIFIED_RESTORE_MESSAGE))?
            };
            ensure!(saved.facts.id == bound.provider_session_id && saved.cwd == plan.cwd
                && bound.metadata["acpPermissionPending"].is_null(), UNVERIFIED_RESTORE_MESSAGE);
            let client = ag_handoff::Client::capture(&plan.executable).context(UNVERIFIED_RESTORE_MESSAGE)?;
            if let Some(transfer) = &self.launching_ag {
                ensure!(transfer.client == client && transfer.settings == saved, UNVERIFIED_RESTORE_MESSAGE);
            }
            let (checked, mode) = ag_handoff::verify_prepared_terminal(
                &saved,
                &client,
                plan,
                &bound.metadata,
            )?;
            let mut guard_env = checked.environment.clone();
            restore::normalize_antigravity_gateway_env(&mut guard_env, &bound.metadata);
            let guard = ag_handoff::Guard::new(client, saved).with_profile(&guard_env);
            (checked, mode, Some(guard))
        } else {
            ensure!(self.launching_ag.is_none(), UNVERIFIED_RESTORE_MESSAGE);
            let guard = (self.composer_v1 && self.restore_verification_v1 && !self.conversation_fixtures)
                .then(|| ag_handoff::Guard::watch(&plan, permission)).flatten();
            (plan, permission, guard)
        };
        let mut metadata = json!({
            "provider": "antigravity", "cwd": plan.cwd,
            "permissionMode": permission.as_str(),
            "spawnRevision": binding.as_ref().and_then(|binding| binding.metadata.get("spawnRevision")),
        });
        let mut secrets = Vec::new();
        if let Some((target, hash, effort)) = plan.route {
            metadata["agentEffort"] = json!(effort);
            metadata["providerConfigId"] = json!(target.provider_id);
            metadata["providerSource"] = json!(target.source);
            metadata["agentEndpointHash"] = json!(hash);
            metadata["expectedModel"] = json!(target.model);
            if let Some(key) =
                antigravity_launch::env_value(&plan.environment, "AGY_LLM_GATEWAY_API_KEY")
                    .and_then(|k| k.to_str())
            {
                secrets.push(key.to_owned());
            }
        }
        for key in [
            "agentContextWindow",
            "agentSharedWindow",
            "agentWindows",
            "agentOfficial",
            "expectedModelDisplay",
            "agentOAuthIdentity",
            "agentAutoCompaction",
            "agentSummaryCapacity",
            "agentCompaction",
            "agentCompactionEffort",
            "agentViaChat", "agentCompactionViaChat", "agentCompactionHash",
            "agentWebSearch",
            "agentWebSearchEffort",
            "agentWebSearchHash",
        ] {
            if let Some(v) = plan.preferences.get(key) {
                metadata[key] = v.clone();
            }
        }
        let account_changed = !plan.verify_source
            && binding.as_ref().is_some_and(|b| {
                matches!(
                    (
                        b.metadata["agentOAuthIdentity"].as_str(),
                        metadata["agentOAuthIdentity"].as_str(),
                    ),
                    (Some(old), Some(new)) if old != new
                )
            });
        let target_official_window = if account_changed {
            None
        } else {
            antigravity_launch::official_binding(&metadata)
                .map(|(_, window)| window)
                .or_else(|| {
                    binding
                        .as_ref()
                        .and_then(|b| antigravity_launch::official_binding(&b.metadata))
                        .map(|(_, window)| window)
                })
        };
        self.launch_run(
            SessionOptions {
                session_id: session_id.to_owned(),
                terminal,
                journal: Default::default(),
                restored_history: Vec::new(),
                screen_recovery: None,
                collect_history: false,
                launch: matou_native_core::pty::ShellLaunch {
                    profile: LaunchProfile::Antigravity,
                    executable: plan.executable,
                    argv: os_arguments(plan.argv)?,
                    cwd: plan.cwd,
                    data_root: data_root.to_owned(),
                    inherited_env: Default::default(),
                    env: plan.environment,
                    cols: terminal.cols,
                    rows: terminal.rows,
                },
            },
            false,
            "",
            Some((metadata, secrets, None, None, None, None)),
            None,
            Some(SpecialLaunch::Antigravity {
                mode: plan.mode,
                verify_source: plan.verify_source,
                oauth_candidate: plan.preferences["oauthCandidate"].as_str().map(str::to_owned),
                official_window: target_official_window,
                permission,
                binding: binding.map(|binding| binding.id),
            }),
            activity,
        )?;
        let shell = self.shells.get_mut(session_id).unwrap();
        shell.ag_guard = guard;
        shell.search_router = plan.search;
        shell.provider_startup_pending = promotion;
        Ok(shell.run_id.clone())
    }

    pub(crate) fn launch_antigravity_permission(
        &mut self,
        session_id: &str,
        terminal: matou_native_terminal::TerminalOptions,
        data_root: &Path,
        plan: antigravity_launch::LaunchPlan,
        permission: AntigravityPermission,
    ) -> Result<String> {
        let binding = self.antigravity_binding(session_id)?;
        let awaiting_resume = matches!(&plan.mode, AntigravityMode::Resume(_)) && binding.is_some();
        let run_id = match self.launch_antigravity(
            session_id,
            terminal,
            data_root,
            plan,
            permission,
            false,
            LaunchActivity::Record,
        ) {
            Ok(run_id) => run_id,
            Err(error) => {
                if let Some(binding) = binding {
                    self.change_antigravity_restore(
                        session_id,
                        ClaudeRestore::Fail {
                            binding_id: &binding.id,
                            error: "Antigravity permission restart could not start",
                        },
                    )?;
                }
                return Err(error);
            }
        };
        if awaiting_resume {
            self.shells
                .get_mut(session_id)
                .unwrap()
                .hook
                .as_mut()
                .unwrap()
                .deadline = Some(Instant::now() + IDENTITY_TIMEOUT);
        }
        Ok(run_id)
    }

    pub(crate) fn fresh_agy_label(&self, id:&str)->Option<&str> {
        let hook=self.shells.get(id)?.hook.as_ref()?;
        let agy=hook.antigravity.as_ref()?;
        let model=hook.hot_override.as_ref().map(|o|o.model.as_str())
            .or_else(||agy.empty_route.as_ref().map(|v|v.0.as_str()))
            .or_else(||hook.hud.raw_model_candidates().1)
            .or_else(||hook.launch_metadata["expectedModel"].as_str())?;
        safe_hook_text(model,&hook.secrets)
    }

    pub(crate) fn route_for_permission_change(&self,id:&str,mode:&str)->Result<Option<Value>> {
        let shell=self.shells.get(id).context("No active card")?;
        let hook=shell.hook.as_ref().context("Missing startup state")?;
        let managed=hook.launch_metadata["agentEndpointHash"].is_string() || hook.launch_metadata["agentOAuthIdentity"].is_string();
        let Some(mut meta)=self.empty_launch(id,&shell.run_id) else {
            ensure!(!managed,"正在确认当前模型，请稍后再切换权限");
            return Ok(None);
        };
        if !meta["agentEndpointHash"].is_string() {return Ok(None);}
        meta["permissionMode"]=json!(mode);
        meta["freshPermission"]=json!(mode);
        Ok(Some(meta))
    }

    pub(crate) fn fresh_provider_permission(&self, session_id: &str) -> Option<&str> {
        if !self.environment_worker_active(session_id) {
            return None;
        }
        let hook = self.shells.get(session_id)?.hook.as_ref()?;
        let fresh = match hook.profile {
            LaunchProfile::Codex => hook.codex_resume.is_none() && hook.fork.is_none(),
            LaunchProfile::Antigravity => hook
                .antigravity
                .as_ref()
                .is_some_and(|agy| agy.binding.is_none() && !agy.fork_pending),
            _ => false,
        };
        if fresh {
            hook.launch_metadata["permissionMode"].as_str()
        } else {
            None
        }
    }

    fn screen_recovery_options(&self, session_id: &str) -> Result<ScreenRecoveryOptions> {
        let initial_grid = self
            .connection
            .query_row(
                "SELECT cols, rows FROM session_runs WHERE session_id = ? ORDER BY ordinal LIMIT 1",
                [session_id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?
            .filter(|&(cols, rows)| cols >= 2 && rows > 0)
            .and_then(|(cols, rows)| Some((cols.try_into().ok()?, rows.try_into().ok()?)));
        let mut query = self.connection.prepare(
            "SELECT id, generation, terminal_sequence, domain_event_sequence,
                    screen_epoch, file_path, checksum
             FROM journal_checkpoints WHERE session_id = ? AND valid = 1
               AND min(generation, terminal_sequence, domain_event_sequence, screen_epoch) >= 0
             ORDER BY generation DESC",
        )?;
        let checkpoints = query
            .query_map([session_id], |row| {
                Ok(CheckpointCandidate {
                    id: row.get(0)?,
                    session_id: session_id.to_owned(),
                    generation: row.get::<_, i64>(1)? as u64,
                    terminal_sequence: row.get::<_, i64>(2)? as u64,
                    domain_event_sequence: row.get::<_, i64>(3)? as u64,
                    screen_epoch: row.get::<_, i64>(4)? as u64,
                    file_path: PathBuf::from(row.get::<_, String>(5)?),
                    checksum: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ScreenRecoveryOptions {
            initial_grid,
            checkpoints,
            transcript_path: None,
        })
    }

    fn launch_run(
        &mut self,
        mut options: SessionOptions,
        restore_history: bool,
        divider: &str,
        provider: Option<(
            Value,
            Vec<String>,
            Option<ResumeMonitor>,
            Option<(ClaudeGatewayProjection, Option<ClaudeGatewayRefresh>)>,
            Option<SessionSubscriptions>,
            Option<Value>,
        )>,
        codex_resume: Option<CodexResume>,
        special: Option<SpecialLaunch>,
        activity: LaunchActivity,
    ) -> Result<()> {
        ensure!(!self.closing, "Runtime is shutting down");
        let switch_authority = self
            .switch_terminal_authority
            .as_ref()
            .filter(|(id, _)| id == &options.session_id);
        let switch_launch = switch_authority.is_some();
        ensure!(
            switch_launch
                || !self.suppress_terminal_launch(&options.launch.data_root, &options.session_id),
            "This card is owned by the conversation handoff"
        );
        let profile = options.launch.profile;
        let fixture_shell = cfg!(all(feature = "conversation-fake", debug_assertions))
            && self.conversation_fixtures
            && switch_launch
            && profile == LaunchProfile::Shell
            && provider.is_none()
            && special.is_none();
        if fixture_shell && let Some((_, Some(identity))) = switch_authority {
            set_var(
                &mut options.launch.env,
                "MATOU_FAKE_SESSION_ID".into(),
                identity.into(),
            );
        }
        // Classify the upstream before a managed gateway replaces its endpoint
        // with our own loopback URL.
        let launch_environment = options
            .launch
            .inherited_env
            .iter()
            .chain(&options.launch.env)
            .filter_map(|(key, value)| Some((key.to_str()?.to_owned(), value.to_str()?.to_owned())))
            .collect();
        let source = provider.as_ref().and_then(|p| p.0["providerSource"].as_str());
        let egress_families = match source {
            Some("codex-subscription") => vec![Family::ChatgptSubscription],
            Some("antigravity-subscription") => vec![Family::Google],
            _ => launch_egress_families(
                profile,
                &launch_environment,
                provider
                    .as_ref()
                    .and_then(|p| p.3.as_ref().map(|(projection, _)| projection)),
            ),
        };
        for &family in &egress_families {
            self.egress
                .assert_target_allowed(Some(family))
                .map_err(anyhow::Error::msg)?;
        }
        if let Some(previous) = self.shells.get(&options.session_id) {
            ensure!(
                previous.ended && !previous.retiring,
                "Shell worker already exists or is retiring"
            );
        }
        if let Some(mut previous) = self.shells.remove(&options.session_id) {
            if let Some(control) = &self.run_control {
                control.revoke(&previous.run_id);
            }
            previous.gateway.take();
            previous.codex_router.take();
            previous.search_router.take();
            previous.dsh_adapter.take();
            previous.worker.shutdown()?;
        }
        let stored = self
            .session(&options.session_id)?
            .context("read the authoritative session")?;
        ensure!(
            stored.kind == profile.kind()
                || (fixture_shell
                    && conversation::provider::ProviderProfile::for_card_kind(&stored.kind)
                        .is_ok()),
            "launch profile differs from its stored session"
        );
        ensure!(
            stored.archived_at.is_none(),
            "archived Session cannot start a new run"
        );
        ensure!(
            Path::new(&stored.cwd) == options.launch.cwd,
            "{} launch cwd differs from its stored session",
            profile.kind()
        );
        let is_shell = profile == LaunchProfile::Shell;
        let restore_history = is_shell && restore_history;
        options.collect_history = restore_history;
        options.restored_history = if is_shell {
            let blocks = shell_history::list_for_launch(
                &self.connection,
                &options.session_id,
                restore_history,
            )?;
            shell_history::format_shell_history_for_terminal(&blocks, divider).into_bytes()
        } else {
            Vec::new()
        };
        if !is_shell {
            options.screen_recovery = Some(self.screen_recovery_options(&options.session_id)?);
            crate::checkpoint_sync::protect_existing(&self.connection, &mut options)?;
        }
        let session_id = options.session_id.clone();
        let cols = options.launch.cols.into();
        let rows = options.launch.rows.into();
        let run_id = match &special {
            Some(SpecialLaunch::CodexFork { authority, .. }) => authority.run_id.to_string(),
            _ => (self.next_id)(),
        };
        let mut memory = None;
        let mut permission_starting = false;
        let mut dsh_switch = false;
        let mut dsh_standard = false;
        let mut gateway = None;
        let mut conversation_backfill = self.switch_terminal_backfill.take();
        let switch_backfill = conversation_backfill.is_some();
        let mut agent_status_directory = None;
        let roles_path = options
            .launch
            .data_root
            .join(matou_native_core::dispatch_roles::ROLES_FILENAME);
        let hook = if let Some((
            launch_metadata,
            mut secrets,
            resume,
            gateway_plan,
            subscriptions,
            subscription_settings,
        )) = provider
        {
            let default_claude_login = profile == LaunchProfile::ClaudeCode
                && gateway_plan.is_none()
                && uses_default_claude_login(
                    launch_metadata["providerConfigId"].as_str(),
                    &options.launch,
                    self.provider_environment.as_ref().map_or_else(
                        || {
                            std::env::var_os("ANTHROPIC_BASE_URL")
                                .is_some_and(|url| !url.is_empty())
                        },
                        |env| get_var(env, "ANTHROPIC_BASE_URL").is_some_and(|url| !url.is_empty()),
                    ),
                );
            let resume = resume.or_else(|| {
                // A model switch authorizes only the restart. Do not schedule
                // terminal keystrokes for a trust prompt on either destination.
                if profile == LaunchProfile::Antigravity
                    && launch_metadata["expectedModel"].is_string()
                {
                    return None;
                }
                matches!(
                    profile,
                    LaunchProfile::ClaudeCode | LaunchProfile::Antigravity
                )
                .then(|| ResumeMonitor::for_fresh_trust(profile))
            });
            permission_starting = resume
                .as_ref()
                .is_some_and(|resume| resume.permission_respawn);
            let (mut expected_id, mut fork_source_id) = match &resume {
                Some(resume) if resume.binding_id.is_some() => (resume.expected_id.clone(), None),
                Some(resume) => (None, resume.expected_id.clone()),
                None => (None, None),
            };
            match &special {
                Some(SpecialLaunch::Antigravity {
                    mode: AntigravityMode::Resume(id),
                    ..
                }) => expected_id = Some(id.clone()),
                Some(SpecialLaunch::Antigravity {
                    mode: AntigravityMode::Fork(id),
                    ..
                }) => fork_source_id = Some(id.clone()),
                _ => {}
            }
            let identity_wait = if fork_source_id.is_some() {
                FORK_IDENTITY_WAIT
            } else {
                IDENTITY_TIMEOUT
            };
            let claude_projects = (profile == LaunchProfile::ClaudeCode)
                .then(|| claude_projects(&options.launch))
                .flatten();
            let continuation_transcript = resume
                .as_ref()
                .and_then(|resume| resume.claude_continuation_transcript.clone());
            let resume_transcript = continuation_transcript.clone().or_else(|| {
                provider_catalog::resume_transcript(
                    claude_projects.as_deref()?,
                    &options.launch.cwd,
                    expected_id.as_deref()?,
                )
            });
            if profile == LaunchProfile::ClaudeCode
                && let Some(recovery) = options.screen_recovery.as_mut()
            {
                recovery.transcript_path = resume_transcript.clone();
            }
            if profile == LaunchProfile::ClaudeCode
                && expected_id.is_some()
                && conversation_backfill.is_none()
            {
                conversation_backfill = prepare_conversation_backfill(
                    &options.launch.data_root,
                    &session_id,
                    expected_id.as_deref(),
                    resume_transcript.as_deref(),
                );
            }
            let hud_provider = match profile {
                LaunchProfile::ClaudeCode => HudProvider::ClaudeCode,
                LaunchProfile::Codex => HudProvider::Codex,
                LaunchProfile::Dsh => HudProvider::Dsh,
                LaunchProfile::Antigravity => HudProvider::Antigravity,
                LaunchProfile::Shell => unreachable!(),
            };
            let mut hud = AgentHudProjection::new(&session_id, hud_provider, now() as f64);
            hud.seed_settings(
                options.launch.cwd.to_str(),
                launch_metadata["permissionMode"].as_str(),
                None,
                launch_metadata["model"].as_str(),
                false,
            );
            let mut seeded_transcript = continuation_transcript;
            if let (Some(plan), Some(root), Some(identity), Some(path)) = (
                gateway_plan.as_ref().map(|(projection, _)| projection),
                claude_projects.as_deref(),
                expected_id.as_deref(),
                resume_transcript,
            ) && plan
                .connections()
                .any(|connection| connection.endpoint.host_str() == Some("api.deepseek.com"))
                && let Some(rows) = read_hud_transcript(root, &path)
            {
                hud.seed_transcript_context(
                    rows.iter()
                        .filter(|row| row["sessionId"].as_str().is_none_or(|id| id == identity)),
                );
                seeded_transcript = Some(path);
            }
            let mut gateway_context = None;
            // The listener belongs to this owner generation, this session_id
            // and this run_id. Publish the environment only after bind succeeds.
            let gateway_settings = if let Some((plan, refresh)) = gateway_plan {
                let plan = Arc::new(plan);
                let context = Arc::new(Mutex::new(hud.context_usage()));
                let read_context = Arc::clone(&context);
                let locale = sessions::current_interface_locale(sessions::read_locale_preference(
                    &options.launch.data_root,
                ));
                let listener = Gateway::start_with_context(
                    Arc::clone(&plan),
                    refresh.map(|context| (context, options.launch.data_root.clone())),
                    Some(Arc::new(move || {
                        read_context.lock().ok().map(|usage| *usage)
                    })),
                    subscriptions,
                    Arc::clone(&self.blocked_gateway_families),
                    locale,
                    ProxyEnvironment::capture(&options.launch.inherited_env, &options.launch.env),
                )?;
                for role in plan.role_assignments().keys() {
                    let Some(receiver) = plan.request_role(&format!("matou-role/{role}"))
                        .and_then(|index| plan.role_target(index)) else { continue };
                    let key = matou_native_core::provider_config::AgentTarget {
                        source: "claude-code".into(),
                        provider_id: receiver.provider_id().into(),
                        model: receiver.catalog_model().into(),
                    };
                    let mut scoped = key.clone();
                    scoped.source = format!("claude-role/{role}/claude-code");
                    let saved = self.card_effort(&options.session_id, "claude-code", &scoped)?
                        .or(self.card_effort(&options.session_id, "claude-code", &key)?);
                    let level = saved.filter(|level| level.as_deref().is_none_or(|v|
                        crate::claude_request_gateway::supports_effort(receiver, v)))
                        .unwrap_or_else(|| receiver.effort.clone().filter(|v| v != "follow"));
                    if level.as_deref().is_none_or(|v| crate::claude_request_gateway::supports_effort(receiver, v)) {
                        // Freeze the inherited value before a settings refresh can
                        // change it. The gateway also checks the live recipient.
                        self.remember_effort(&options.session_id, "claude-code", &scoped, level.as_deref())?;
                        // Restore the same level in the native /model picker
                        // and the gateway, without editing shared CLI settings.
                        if launch_metadata["assignedRole"] == *role
                            && let Some(value) = level.as_deref()
                            && matou_native_core::provider_config::CHAT_EFFORTS.contains(&value)
                        {
                            let args = &mut options.launch.argv;
                            if let Some(flag) = args.iter().position(|arg| arg == "--effort")
                                && let Some(arg) = args.get_mut(flag + 1)
                            {
                                *arg = value.to_owned();
                            } else {
                                args.splice(0..0, ["--effort".into(), value.to_owned()]);
                            }
                        }
                        listener.set_session_effort(role, level)?;
                    }
                }
                gateway_context = Some(context);
                let env = plan.project_environment(&mut options.launch, listener.base_url());
                secrets.push(listener.base_url().to_owned());
                gateway = Some(listener);
                Some((env, plan.model_picker(locale), subscription_settings))
            } else {
                None
            };
            // Configure hooks before the provider subcommand, as for Codex resume.
            let fork_argv = matches!(&special, Some(SpecialLaunch::CodexFork { .. })).then(|| {
                let end = options.launch.argv.len();
                options.launch.argv.split_off(end - 2)
            });
            let foreman_available = self.control_bin.is_some() && self.run_control.is_some();
            let roles_markdown = foreman_available.then(|| {
                let config = DispatchRolesStore::for_data_root(&options.launch.data_root)
                    .snapshot()
                    .map(|snapshot| snapshot.config)
                    .unwrap_or_default();
                format_roles_markdown(&config)
            });
            self.memory_hint = None;
            if let Some(grant) = self.prepared_memory.take()
                && foreman_available
                && expected_id.is_none()
                && fork_source_id.is_none()
                && !permission_starting
                && !self.has_agent_run(&session_id).unwrap_or(true)
                && !matches!(
                    &special,
                    Some(
                        SpecialLaunch::Dsh {
                            binding: Some(_),
                            ..
                        } | SpecialLaunch::CodexFork { .. }
                    )
                )
                && let Ok(Some(workspace)) = self.session_workspace(&session_id)
                && let Ok(root) = self.workspace_path_target(&workspace)
                && grant.current(profile.kind(), Path::new(&root), &options.launch.cwd)
            {
                memory = Some(grant);
            }
            let mut registration = self
                .register_hook(
                    &mut options,
                    &run_id,
                    expected_id,
                    fork_source_id,
                    foreman_available,
                    roles_markdown.as_deref(),
                )
                .context(HookSetup)?;
            if let Some(grant) = &memory {
                registration.memory(grant.clone());
            }
            if profile == LaunchProfile::ClaudeCode {
                set_var(
                    &mut options.launch.env,
                    "MATOU_MEMORY_STARTUP".into(),
                    if memory.is_some() { "1" } else { "0" }.into(),
                );
            }
            let mut dsh = None;
            let mut antigravity = None;
            let mut antigravity_config = Vec::new();
            let mut fork = None;
            match special {
                Some(SpecialLaunch::Antigravity {
                    verify_source,
                    official_window,
                    oauth_candidate,
                    mode,
                    permission,
                    binding,
                }) => {
                    let home = get_var(&options.launch.env, "HOME").filter(|home| !home.is_empty());
                    #[cfg(windows)]
                    let home = home.or_else(|| {
                        get_var(&options.launch.env, "USERPROFILE").filter(|home| !home.is_empty())
                    });
                    let home = home.context("Antigravity shell home is missing")?;
                    let catalog_root = crate::antigravity_catalog::catalog_root(
                        Path::new(home),
                        &options.launch.env,
                    );
                    let native_config = get_var(&options.launch.env, "ANTIGRAVITY_HOME")
                        .filter(|path| !path.is_empty())
                        .map(|path| options.launch.cwd.join(path));
                    antigravity_config.extend(native_config);
                    antigravity_config.extend([
                        Path::new(home).join(".gemini/antigravity"),
                        Path::new(home).join(".gemini/config"),
                        catalog_root.clone(),
                        options.launch.cwd.join(".gemini"),
                    ]);
                    let system_message_file = registration
                        .attach_antigravity_instructions(
                            foreman_available,
                            roles_markdown.as_deref(),
                        )
                        .context("Prepare Antigravity system instructions")?;
                    let run_environment =
                        registration.antigravity_environment(Some(&system_message_file));
                    secrets.extend(
                        run_environment
                            .iter()
                            .filter(|(key, _)| {
                                matches!(
                                    key.to_str(),
                                    Some("MATOU_PROVIDER_HOOK_URL" | "MATOU_PROVIDER_HOOK_TOKEN")
                                )
                            })
                            .filter_map(|(_, value)| value.to_str().map(str::to_owned)),
                    );
                    registration
                        .configure_antigravity_args(&mut options.launch.argv)
                        .context("Prepare Antigravity session settings")?;
                    options.launch.env.extend(run_environment);
                    antigravity = Some(AntigravityObservation {
                        auto: Default::default(),
                        verify_source,
                        live_route: None,
                        empty_route: None,
                        observed_native: None,
                        last_official_status: None,
                        setup_approval: None,
                        setup_output: (matches!(mode, AntigravityMode::Fresh)
                            && launch_metadata["expectedModel"].is_string()).then(String::new),
                        initializing: false,
                        official_window,
                        oauth_candidate,
                        run: antigravity_events::Run::new(&run_id, mode.clone(), permission),
                        binding,
                        catalog_root,
                        transcript: LiveTranscript::default(),
                        transcript_path: None,
                        transcript_poll: Instant::now(),
                        title_check: None,
                        fork_pending: matches!(mode, AntigravityMode::Fork(_)),
                        startup: Vec::new(),
                    });
                }
                Some(SpecialLaunch::Dsh {
                    switch,
                    route_patch,
                    config_dump,
                    catalog_root,
                    binding,
                    environment_handoff,
                    guard,
                }) => {
                    registration.dsh_guard = guard.map(|g| *g);
                    let patch = registration.attach_dsh(
                        &config_dump,
                        &run_id,
                        foreman_available,
                        roles_markdown.as_deref(),
                    )?;
                    if switch {
                        let id = &binding
                            .as_ref()
                            .context("Missing DSH binding")?
                            .provider_session_id;
                        let patch_text = std::fs::read_to_string(&patch)?;
                        let updated = dsh_launch::switch_patch(&patch_text, id, &launch_metadata)?;
                        std::fs::write(&patch, updated)?;
                        dsh_switch = true;
                    } else if binding.is_none() && route_patch.is_some()
                        && launch_metadata["dshEffortAdapter"]!=true && launch_metadata["agentEffort"].is_string() {
                        let text=std::fs::read_to_string(&patch)?;
                        let updated=dsh_launch::initial_selection_patch(&text,&launch_metadata)?;
                        std::fs::write(&patch,updated)?;
                    }
                    if let Some(document) = route_patch {
                        use std::io::Write;
                        if document.lines().any(|l| l == "- id: preset-standard") {
                            // A switch must satisfy both the model-selection and
                            // standard summary checks before identity is committed.
                            let observer = std::fs::read_to_string(&patch)?;
                            let checked =
                                dsh_launch::require_standard(&observer, &launch_metadata)?;
                            std::fs::write(&patch, checked)?;
                            dsh_standard = true;
                        }
                        std::fs::OpenOptions::new()
                            .append(true)
                            .open(&patch)?
                            .write_all(document.as_bytes())?;
                    }
                    let expected = binding
                        .as_ref()
                        .map(|binding| binding.provider_session_id.as_str());
                    if let Some(binding) = &binding {
                        let mut resume = DshResume::new(&binding.provider_session_id);
                        let outcome = if environment_handoff {
                            resume.start_for_environment(&run_id)
                        } else {
                            let mut catalog = DshSessionCatalog::new(
                                catalog_root.context("DSH history directory unavailable")?,
                            );
                            resume.start(&run_id, &mut catalog, &options.launch.cwd)
                        };
                        ensure!(
                            matches!(outcome, BeginOutcome::Launch(_)),
                            "DSH history could not be restored: {:?}",
                            resume.state()
                        );
                        dsh = Some(DshObservation::Resume(resume, binding.id.clone()));
                    } else {
                        dsh = Some(DshObservation::Fresh(DshEvents::new(&run_id, None)));
                    }
                    let plan = dsh_launch::prepare(DshLaunchInput {
                        cwd: &options.launch.cwd,
                        patch_path: Some(&patch),
                        resume_session_id: expected,
                        inherited_environment: std::mem::take(&mut options.launch.env),
                        run_environment: Default::default(),
                    })?.select_profile(launch_metadata["dshProfile"].as_str().context("Missing DSH profile")?)?;
                    options.launch.argv = os_arguments(plan.argv)?;
                    options.launch.env = plan.environment;
                }
                Some(SpecialLaunch::CodexFork { key, authority }) => fork = Some((key, authority)),
                None => {}
            }
            let context_window = get_var(&options.launch.env, "CLAUDE_CODE_MAX_CONTEXT_TOKENS")
                .and_then(|value| value.to_str())
                .and_then(|value| value.parse::<u64>().ok());
            if profile == LaunchProfile::ClaudeCode
                && (gateway_settings.is_some() || context_window.is_some())
            {
                let path = &registration.settings_path;
                let mut settings: Value = serde_json::from_slice(&std::fs::read(path)?)
                    .map_err(|_| anyhow::anyhow!("Read Claude launch settings"))?;
                if let Some((env, model_picker, subscription_settings)) = gateway_settings {
                    if let Some(subscription) =
                        subscription_settings.as_ref().and_then(Value::as_object)
                    {
                        settings
                            .as_object_mut()
                            .expect("Claude run settings object")
                            .extend(subscription.clone());
                    }
                    if let Some(fable_alias) = env["ANTHROPIC_DEFAULT_FABLE_MODEL"].as_str() {
                        settings["modelOverrides"] = json!({
                            "claude-fable-5": fable_alias,
                            "claude-fable-5-2": fable_alias,
                            "claude-fable-5-5": fable_alias,
                        });
                    }
                    let settings_env = settings["env"].as_object_mut();
                    if let (Some(settings_env), Some(env)) = (settings_env, env.as_object()) {
                        settings_env.extend(env.clone());
                    } else {
                        settings["env"] = env;
                    }
                    if let Some(model_picker) = model_picker {
                        settings["modelPicker"] = model_picker;
                    }
                }
                if let Some(window) = context_window {
                    if settings["autoCompactWindow"].is_null() {
                        settings["autoCompactWindow"] = json!(window);
                    }
                    if !settings["env"].is_object() {
                        settings["env"] = json!({});
                    }
                    let settings_env = settings["env"]
                        .as_object_mut()
                        .expect("Claude settings env");
                    for key in [
                        "CLAUDE_CODE_MAX_CONTEXT_TOKENS",
                        "CLAUDE_AUTOCOMPACT_PCT_OVERRIDE",
                        "CLAUDE_CODE_DISABLE_1M_CONTEXT",
                    ] {
                        if let Some(value) =
                            get_var(&options.launch.env, key).and_then(|value| value.to_str())
                        {
                            settings_env
                                .entry(key.to_owned())
                                .or_insert_with(|| json!(value));
                        }
                    }
                }
                std::fs::write(path, serde_json::to_vec(&settings)?)
                    .context("Write Claude launch settings")?;
            }
            let deadline = (profile == LaunchProfile::ClaudeCode
                || codex_resume.is_some()
                || matches!(dsh, Some(DshObservation::Resume(..)))
                || antigravity.as_ref().is_some_and(|agy| agy.fork_pending)
                || fork.is_some())
            .then(|| {
                Instant::now()
                    + if fork.is_some() || antigravity.as_ref().is_some_and(|agy| agy.fork_pending)
                    {
                        FORK_IDENTITY_WAIT
                    } else if matches!(dsh, Some(DshObservation::Resume(..)))
                        && self.unified_agent_view()
                    {
                        // The same CLI can be restored alongside several other
                        // canvases. Give it the live handoff's identity window.
                        SWITCH_TIMEOUT
                    } else {
                        identity_wait
                    }
            });
            if matches!(
                Path::new(&session_id)
                    .components()
                    .collect::<Vec<_>>()
                    .as_slice(),
                [std::path::Component::Normal(_)]
            ) {
                let directory = options
                    .launch
                    .data_root
                    .join("agent-status")
                    .join(&session_id);
                if std::fs::create_dir_all(&directory).is_ok()
                    && directory.parent().is_some_and(|parent| {
                        std::fs::symlink_metadata(parent).is_ok_and(|metadata| metadata.is_dir())
                    })
                    && std::fs::symlink_metadata(&directory).is_ok_and(|metadata| metadata.is_dir())
                {
                    agent_status_directory = Some(directory);
                }
            }
            if profile == LaunchProfile::Codex {
                let subcommand = fork_argv.or_else(|| {
                    codex_resume
                        .as_ref()
                        .map(|resume| vec!["resume".into(), resume.identity.to_string()])
                });
                crate::codex_launch::finish_argv(
                    &mut options.launch.argv,
                    agent_status_directory.as_deref(),
                    &roles_path,
                    subcommand,
                );
            }
            Some(RunHook {
                model_root: options.launch.data_root.clone(),
                codex_model: (profile == LaunchProfile::Codex && options.launch.argv.iter().any(|arg|arg == crate::codex_launch::MODEL_TITLE))
                    .then(codex_model::Live::default),
                hot_override: None,
                official_codex_override: None,
                official_tui_ready: false,
                official_tui_tail: String::new(),
                _registration: registration,
                profile,
                codex_resume,
                codex: (profile == LaunchProfile::Codex)
                    .then(|| codex_events::Run::new(&options.launch)),
                launch_metadata,
                claude_catalog_load: false,
                secrets,
                direct_footer_source: (profile == LaunchProfile::ClaudeCode && gateway.is_none())
                    .then(|| crate::subscription_footer::Source::direct(&options.launch))
                    .flatten(),
                default_claude_login,
                deadline,
                last_observation: None,
                claude_continuation_sources: HashSet::new(),
                claude_model_statusline: None,
                claude_has_model_switch_hook: false,
                claude_native_effort: None,
                claude_initial_effort: None,
                claude_picker_ready: false,
                claude_verified_start: None,
                claude_priced: None,
                claude_switch: false,
                claude_empty_switch: false,
                claude_startup: false,
                claude_empty_status: false,
                claude_pending_start: None,
                claude_pending_status: None,
                claude_early_status: None,
                pending_claude_model: None,
                idle_while_running_since: None,
                pending_claude_input: None,
                last_submission: None,
                claude_startup_processes: BTreeSet::new(),
                resume,
                claude_fork_rebuild: None,
                reported_missing: false,
                pending_startup_observations: Vec::new(),
                hud,
                context_guard: SessionHandoffState::new(hud_provider),
                rescue_ready: false,
                context_session_ended: false,
                dsh_compacted_percent: None,
                codex_context_tools: Vec::new(),
                codex_context_last_tool: None,
                codex_context_percent: None,
                gateway_context,
                external_agents: agent_status_directory
                    .clone()
                    .map(|path| (path, ExternalAgents::default())),
                antigravity_config,
                hud_config: None,
                git_status: None,
                claude_projects,
                claude_transcript_poll: seeded_transcript.as_ref().map(|_| Instant::now()),
                claude_transcript: seeded_transcript,
                claude_live: LiveTranscript::default(),
                claude_waiting_since_ms: None,
                claude_transcript_activity_at_ms: None,
                claude_observed_title: None,
                dsh,
                antigravity,
                dsh_pending: Vec::new(),
                dsh_empty: None,
                dsh_switch,
                dsh_usage: None,
                dsh_standard,
                standard_pending: dsh_standard.then(|| Instant::now() + identity_wait),
                codex_handoff: fork
                    .as_ref()
                    .filter(|(key, _)| key.starts_with(HANDOFF_FORK_KEY_PREFIX))
                    .map(|_| CodexHandoffStartup::default()),
                fork,
                codex_fork_ready: false,
                dsh_status: None,
                permission_identity_error: None,
            })
        } else {
            None
        };
        clear_control_environment(&mut options.launch);
        if hook.is_some() {
            set_var(
                &mut options.launch.env,
                "MATOU_DATA_ROOT".into(),
                options.launch.data_root.clone().into_os_string(),
            );
            set_var(
                &mut options.launch.env,
                "MATOU_SESSION_ID".into(),
                session_id.clone().into(),
            );
        }
        options.launch.env.insert(
            "MATOU_FOREMAN_ROLES_FILE".into(),
            roles_path.into_os_string(),
        );
        if let Some(directory) = agent_status_directory {
            options
                .launch
                .env
                .insert("MATOU_AGENT_STATUS_DIR".into(), directory.into_os_string());
        }
        if let Some(control) = &self.run_control {
            match control.inject(&mut options.launch, &session_id, &run_id) {
                Ok(()) => {
                    if let Some(mut grant) = memory {
                        self.memory_hint = Some(grant.counts);
                        grant.payload = String::new();
                        control.bind_memory(&run_id, grant);
                    }
                    if let Some(bin) = &self.control_bin {
                        let launch = &mut options.launch;
                        let path = get_var(&launch.env, "PATH")
                            .or_else(|| get_var(&launch.inherited_env, "PATH"));
                        let entries = path.into_iter().flat_map(std::env::split_paths);
                        match std::env::join_paths(std::iter::once(bin.clone()).chain(entries)) {
                            Ok(path) => {
                                set_var(&mut launch.env, "PATH".into(), path);
                            }
                            Err(error) => {
                                eprintln!("[host-control] could not prepend mt to PATH: {error}")
                            }
                        }
                    }
                }
                Err(error) => eprintln!("[host-control] {error:#}"),
            }
        }
        #[cfg(any(unix, windows))]
        let alias_input = (is_shell && !self.composer_v1)
            .then(|| ShellInput::with_shell_environment(&options.launch));
        #[cfg(windows)]
        if !is_shell {
            let batch = crate::codex_launch::is_batch(&options.launch.executable);
            if profile == LaunchProfile::Codex
                && let Some(length) = crate::codex_launch::codex_command_line_over_budget(
                    &options.launch.executable,
                    &options.launch.argv,
                    batch,
                )
            {
                let reason = if batch {
                    format!(
                        "Codex 启动参数过长（Windows 批处理命令行上限 8191 字符，实际 {length} UTF-16 单元）"
                    )
                } else {
                    format!(
                        "Codex 启动参数过长（Windows 原生命令行上限 32767 字符，实际 {length} UTF-16 单元）"
                    )
                };
                return Err(anyhow::anyhow!(
                    "{reason}"
                ));
            }
            if batch {
                let runtime = std::env::current_exe()?;
                let batch = options
                    .launch
                    .executable
                    .to_str()
                    .context("Agent command path is not UTF-8")?
                    .to_owned();
                options.launch.executable = runtime;
                options
                    .launch
                    .argv
                    .splice(0..0, ["--agent-batch".to_owned(), batch]);
            }
        }
        let backfill_root = conversation_backfill
            .as_ref()
            .map(|_| options.launch.data_root.clone());
        let started_worker = if let Some(backfill) = conversation_backfill {
            SessionWorker::spawn_with_backfill(
                options,
                self.send.clone(),
                run_id.clone(),
                Some(backfill),
            )
        } else {
            SessionWorker::spawn(options, self.send.clone(), run_id.clone())
        };
        let mut worker = match started_worker {
            Ok(worker) => worker,
            Err(error) => {
                if let Some(control) = &self.run_control {
                    control.revoke(&run_id);
                }
                return Err(error);
            }
        };
        #[cfg(any(unix, windows))]
        if let Some(input) = alias_input.clone() {
            worker.restore_shell_input(input);
        }
        let time = now();
        let commit = sessions::start_run_with_activity(
            &mut self.connection,
            &command(
                format!("runtime-start-{run_id}"),
                "session.run-start",
                format!("start:{run_id}:{session_id}:{}", profile.kind()),
            ),
            &StartRunInput {
                id: run_id.clone(),
                session_id: session_id.clone(),
                runtime_generation: self.generation.clone(),
                pid: Some(worker.process_id().into()),
                cols,
                rows,
                now: time,
            },
            time,
            activity.timestamp(time),
        );
        let commit = match commit {
            Ok(commit) => commit,
            Err(error) => {
                if let Some(control) = &self.run_control {
                    control.revoke(&run_id);
                }
                drop(gateway);
                let stopped = worker.shutdown();
                if switch_launch {
                    stopped.map_err(|_| SwitchOwnershipUnconfirmed)?;
                }
                return Err(error);
            }
        };
        if let Some(root) = backfill_root
            && !switch_backfill
            && worker.conversation_backfill_status != BackfillStatus::HistoryAvailable
            && let Err(error) = finish_conversation_backfill(&root, &session_id)
        {
            // The journal marker still makes a retry safe if the mode
            // record cannot be updated after the terminal has launched.
            eprintln!("[conversation] finish history backfill: {error:#}");
        }
        if !egress_families.is_empty() {
            self.egress
                .register_session(session_id.clone(), &egress_families, time as u64);
            self.egress_membership_changed = true;
        }
        if hook.is_some() {
            self.summaries.remove(&session_id);
        }
        self.shells.insert(
            session_id,
            RunningShell {
                ag_guard: None,
                handoff_settings: None,
                prepared_conversation: None,
                worker,
                run_id,
                cwd: stored.cwd,
                is_shell,
                #[cfg(any(unix, windows))]
                alias_preheat: alias_input,
                restore_history,
                cwd_tracker: CwdTracker::default(),
                work_tracker: WorkStatusTracker::default(),
                emitted_output: false,
                last_output: None,
                ended: false,
                exit_error: None,
                retiring: false,
                stop_completion: None,
                catalog_stop: false,
                environment_stop: false,
                provider_startup_pending: permission_starting,
                promoted_permission: None,
                terminal_edited: Default::default(),
                switch_submission_pending: Default::default(),
                promotion_process_check: None,
                cwd_capture: None,
                hook,
                gateway,
                codex_router: None,
                search_router: None,
                dsh_adapter: None,
            },
        );
        self.pending.push(OwnerEvent::Domain(commit));
        Ok(())
    }

    fn register_hook(
        &mut self,
        options: &mut SessionOptions,
        run_id: &str,
        expected_id: Option<String>,
        fork_source_id: Option<String>,
        foreman_available: bool,
        roles_markdown: Option<&str>,
    ) -> Result<Registration> {
        if self.hook_server.is_none() {
            self.hook_server = Some(ProviderHookServer::start()?);
        }
        let mut registration = self.hook_server.as_ref().unwrap().register(
            &options.launch.data_root,
            Scope {
                profile: options.launch.profile,
                session_id: options.session_id.clone(),
                run_id: run_id.to_owned(),
                generation: self.generation.clone(),
                expected_id,
                fork_source_id,
            },
        )?;
        if options.launch.profile == LaunchProfile::Codex {
            registration.attach_codex(&mut options.launch, foreman_available, roles_markdown)?;
        } else if options.launch.profile == LaunchProfile::ClaudeCode {
            attach_claude_settings(&mut options.launch, &registration.settings_path)?;
            for (key, value) in registration.hook_environment() {
                set_var(&mut options.launch.env, key, value);
            }
            let control_asset_root = std::env::var_os("MATOU_CONTROL_ASSET_ROOT");
            let executable = std::env::current_exe().ok();
            if let Some(plugin) = crate::provider_hook::bundled_claude_plugin(
                executable.as_deref(),
                control_asset_root.as_deref().map(Path::new),
            ) {
                let plugin = registration.claude_plugin(plugin)?;
                let path = plugin.to_str().context("Claude plugin path is not UTF-8")?;
                options
                    .launch
                    .argv
                    .splice(2..2, ["--plugin-dir".into(), path.to_owned()]);
            }
        }
        Ok(registration)
    }

    pub(crate) fn read_current_screen(
        &self,
        session_id: &str,
    ) -> Result<Option<mpsc::Receiver<Result<CurrentScreen>>>> {
        let Some(shell) = self
            .shells
            .get(session_id)
            .filter(|shell| !shell.retiring && !shell.ended && !shell.worker.is_finished())
        else {
            return Ok(None);
        };
        let (reply, result) = mpsc::channel();
        shell
            .worker
            .send(WorkerCommand::ReadCurrentScreen { reply })?;
        Ok(Some(result))
    }

    pub(crate) fn control_terminal(&self, session_id: &str) -> Option<(&str, Option<Instant>)> {
        if self.suppress_terminal_write(session_id) {
            return None;
        }
        self.shells
            .get(session_id)
            .filter(|shell| !shell.ended && !shell.retiring)
            .filter(|_| {
                self.connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ? AND archived_at IS NULL)",
                    [session_id], |row| row.get(0),
                ).unwrap_or(false)
            })
            .map(|shell| (shell.run_id.as_str(), shell.last_output))
    }

    pub(crate) fn control_storage(&mut self) -> &mut Connection {
        &mut self.connection
    }

    pub(crate) fn control_is_read_only(&self) -> Result<bool> {
        Ok(self.connection.is_readonly("main")?
            || self
                .connection
                .pragma_query_value(None, "query_only", |row| row.get(0))?)
    }

    pub fn send(&self, session_id: &str, command: WorkerCommand) -> Result<()> {
        ensure!(
            !(self.suppress_terminal_write(session_id) || self.control_switches.contains_key(session_id))
                || !matches!(
                    &command,
                    WorkerCommand::Write { .. }
                        | WorkerCommand::WriteShellInput { .. }
                        | WorkerCommand::WriteControlInput { .. }
                        | WorkerCommand::CopySelection {
                            interrupt_if_empty: true,
                            ..
                        }
                ),
            "Card is unavailable while changing modes"
        );
        if matches!(&command,WorkerCommand::Write{..}|WorkerCommand::WriteShellInput{..}|WorkerCommand::WriteControlInput{..}){
            if let Some(agy) = self.shells.get(session_id).and_then(|s| s.hook.as_ref())
                .and_then(|hook| hook.antigravity.as_ref())
            {
                agy.auto.input(&command);
            }
            ensure!(!self.shells.get(session_id).and_then(|s|s.hook.as_ref()).is_some_and(|h|h.standard_pending.is_some()),"DSH startup pending");
        }
        let shell = self
            .shells
            .get(session_id)
            .filter(|shell| !shell.retiring)
            .context("Shell worker does not exist")?;
        let submits = cfg!(feature = "conversation-fake")
            && shell.is_shell
            && match &command {
                WorkerCommand::Write { bytes, .. }
                | WorkerCommand::WriteShellInput { bytes, .. } => {
                    bytes.iter().any(|byte| matches!(byte, b'\r' | b'\n'))
                }
                WorkerCommand::WriteControlInput { check, .. } => {
                    matches!(check, crate::session::ControlInputCheck::Submit(_))
                }
                _ => false,
            };
        let managed_submit = self.codex_terminals.get(session_id).filter(|_| match &command {
            WorkerCommand::Write { bytes, .. } | WorkerCommand::WriteShellInput { bytes, .. }
            | WorkerCommand::WriteControlInput { bytes, .. } => bytes.iter().any(|b| matches!(b, b'\r' | b'\n')),
            _ => false,
        });
        let ag_action = shell.ag_guard.as_ref().filter(|_| match &command {
            WorkerCommand::Write { bytes, .. } | WorkerCommand::WriteShellInput { bytes, .. }
            | WorkerCommand::WriteControlInput { bytes, .. } => !ag_handoff::Guard::edits_prompt_only(bytes),
            WorkerCommand::CopySelection { interrupt_if_empty, .. } => *interrupt_if_empty,
            _ => false,
        });
        let edits_agent = !shell.is_shell
            && matches!(
                &command,
                WorkerCommand::Write { .. }
                    | WorkerCommand::WriteShellInput { .. }
                    | WorkerCommand::WriteControlInput { .. }
                    | WorkerCommand::CopySelection {
                        interrupt_if_empty: true,
                        ..
                    }
            );
        shell.worker.send(command)?;
        if edits_agent { shell.terminal_edited.store(true, std::sync::atomic::Ordering::Relaxed); }
        if let Some(guard) = ag_action { guard.queued_action(); }
        if let Some(terminal) = managed_submit { terminal.queued_write(); }
        if submits {
            shell
                .switch_submission_pending
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(())
    }

    pub(crate) fn recovery_history_gap(
        &self,
        session_id: &str,
    ) -> Option<crate::history::HistoryGapCode> {
        self.shells.get(session_id)?.worker.recovery_history_gap
    }

    fn sync_managed_work(&mut self, id: &str, events: &mut Vec<OwnerEvent>) -> Result<()> {
        let Some(terminal) = self.codex_terminals.get(id) else { return Ok(()); };
        if !self.environment_worker_active(id)
            || !terminal.owns(id, &self.shells[id].run_id, self.shells[id].worker.process_id()) {
            return Ok(());
        }
        if let Some(status) = terminal.changed_status() {
            self.set_work_status(id, events, |_| Some(status))?;
            self.codex_terminals.get_mut(id).expect("same terminal").persisted(status);
        }
        Ok(())
    }

    pub fn poll(&mut self, max_wait: Duration) -> Result<Vec<OwnerEvent>> {
        let mut events = std::mem::take(&mut self.pending);
        for id in self.codex_terminals.keys().cloned().collect::<Vec<_>>() {
            if let Err(error) = self.sync_managed_work(&id, &mut events) {
                diagnostic(&mut events, &id, format!("persist managed terminal work: {error:#}"));
            }
        }
        events.extend(self.poll_conversations());
        events.extend(self.conversation_replay.replies().into_iter().filter(|reply| {
            reply.bound_snapshot.as_deref().is_none_or(|snapshot| {
                self.active_resume_snapshot(&reply.card) == Some(snapshot)
            })
        }).map(|reply| {
            conversation_update(
                &reply.card,
                ConversationUpdate::HistoryResult {
                    request: reply.request,
                    result: reply.result,
                },
            )
        }));
        if let Some(control) = &self.run_control {
            for shell in self.shells.values() {
                if !shell.ended && shell.worker.is_finished() {
                    control.revoke(&shell.run_id);
                }
            }
        }
        let finished_before_poll: Vec<_> = self
            .shells
            .iter_mut()
            .filter_map(|(id, shell)| {
                if shell.ended
                    || !(shell.retiring || shell.gateway.is_some() || shell.codex_router.is_some() || shell.search_router.is_some() || shell.dsh_adapter.is_some())
                    || !shell.worker.is_finished()
                {
                    return None;
                }
                // A failed worker may finish without recording SavedExit.
                shell.gateway.take();
                shell.codex_router.take();
                shell.search_router.take();
                shell.dsh_adapter.take();
                shell.retiring.then(|| id.clone())
            })
            .collect();
        self.start_due_cwd_captures();
        let wait = if events.is_empty() && finished_before_poll.is_empty() {
            self.summaries
                .values()
                .filter_map(|s| s.deadline)
                .chain(
                    self.shells
                        .values()
                        .filter_map(|shell| shell.cwd_capture.map(|(deadline, _)| deadline)),
                )
                .map(|d| d.saturating_duration_since(Instant::now()))
                .fold(max_wait, Duration::min)
        } else {
            Duration::ZERO
        };
        match self.receive.recv_timeout(wait) {
            Ok(event) => self.apply(event, &mut events),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(anyhow::anyhow!("Shell event channel disconnected"));
            }
        }
        let mut drained = false;
        for _ in 0..127 {
            let Ok(event) = self.receive.try_recv() else {
                drained = true;
                break;
            };
            self.apply(event, &mut events);
        }
        self.shells.retain(|id, shell| {
            // For a worker without SavedExit, only an empty queue observed after
            // its thread stopped proves there is no final exit still to apply.
            let missing_exit = drained && finished_before_poll.contains(id);
            if !shell.retiring || !(shell.ended || missing_exit) || !shell.worker.is_finished() {
                return true;
            }
            let stopped = shell
                .worker
                .join_after_shutdown()
                .map_err(|error| anyhow::anyhow!("shut down closed Shell session: {error:#}"));
            if let Err(error) = &stopped {
                diagnostic(&mut events, id, error.to_string());
            } else if !shell.ended {
                diagnostic(
                    &mut events,
                    id,
                    "closed Shell stopped before recording its exit".into(),
                );
            }
            if let Some(reply) = shell.stop_completion.take() {
                let result = stopped.and_then(|()| {
                    ensure!(shell.ended, "Shell stopped before recording its exit");
                    if let Some(error) = &shell.exit_error {
                        if shell.catalog_stop {
                            anyhow::bail!("{error}");
                        }
                        anyhow::bail!("persist Shell exit: {error}");
                    }
                    Ok(())
                });
                let _ = reply.send(result);
            }
            false
        });
        self.poll_provider_hooks(&mut events);
        self.expire_claude_input(Instant::now());
        self.poll_context_reminders(&mut events);
        self.flush_due_summaries(&mut events);
        self.start_due_cwd_captures();
        Ok(events)
    }

    pub(crate) fn claude_checking_input(&self, id: &str) -> bool {
        self.shells.get(id).and_then(|s| s.hook.as_ref())
            .is_some_and(|h| h.pending_claude_input.is_some())
    }

    fn expire_claude_input(&mut self, tick: Instant) {
        if !self.next_input_expiry.is_some_and(|at| at <= tick) { return }
        self.next_input_expiry = None;
        for hook in self.shells.values_mut().filter_map(|s| s.hook.as_mut()) {
            let Some(until) = hook.pending_claude_input else {continue};
            if until <= tick {
                hook.pending_claude_input = None;
                self.context_cards_changed = true;
            } else {
                self.next_input_expiry = Some(self.next_input_expiry.map_or(until, |at| at.min(until)));
            }
        }
    }

    pub(crate) fn take_context_card_changes(&mut self) -> bool {
        std::mem::take(&mut self.context_cards_changed)
    }

    fn poll_context_reminders(&mut self, events: &mut Vec<OwnerEvent>) {
        let tick = Instant::now();
        if self.closing || tick < self.next_context_reminder_poll {
            return;
        }
        self.next_context_reminder_poll = tick + Duration::from_secs(1);
        let time = now();
        let mut idle_sessions = Vec::new();
        for (session_id, shell) in &mut self.shells {
            if shell.ended
                || shell.retiring
                || shell.provider_startup_pending
                || shell.worker.is_finished()
            {
                continue;
            }
            let Some(hook) = &mut shell.hook else {
                continue;
            };
            let work_status = self
                .connection
                .query_row(
                    "SELECT work_status FROM sessions WHERE id = ? AND archived_at IS NULL",
                    [session_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .unwrap_or(None);
            let snapshot = (work_status.as_deref() == Some("running")
                && hook.context_guard.provider_id() == "claude-code"
                && hook.last_observation.is_some())
            .then(|| hook.hud.snapshot(time as f64));
            if snapshot.as_ref().is_some_and(|snapshot| {
                snapshot.task_status == TaskStatus::Idle
                    && !RunHook::awaiting_user(hook.context_tools(snapshot))
            }) {
                let since = hook.idle_while_running_since.get_or_insert(tick);
                if let Some(submitted) = hook.last_submission {
                    // A new submission may still be waiting for its prompt hook.
                    *since = (*since).max(submitted);
                }
                if tick.duration_since(*since) >= PROVIDER_IDLE_RECOVERY {
                    idle_sessions.push(session_id.clone());
                    hook.idle_while_running_since = None;
                }
            } else {
                hook.idle_while_running_since = None;
            }
            let Some(work_status) = work_status else {
                continue;
            };
            let snapshot = snapshot.unwrap_or_else(|| hook.hud.snapshot(time as f64));
            hook.observe_context_and_tools(
                shell.gateway.as_ref(),
                &shell.cwd,
                &work_status,
                &snapshot,
            );
        }
        for session_id in idle_sessions {
            if let Err(error) = self.set_work_status(&session_id, events, |current| {
                (current == "running").then_some("idle")
            }) {
                eprintln!("[runtime] persist Claude idle status for {session_id}: {error:#}");
            }
        }
    }

    fn poll_provider_hook_messages(
        &mut self,
        events: &mut Vec<OwnerEvent>,
        limit: usize,
        accepts: impl Fn(&Self, &Scope, Instant) -> bool,
    ) -> bool {
        let Some(server) = &self.hook_server else {
            return true;
        };
        let hooks: Vec<_> = server.messages().take(limit).collect();
        let drained = hooks.len() < limit;
        for hook in hooks {
            match hook {
                HookMessage::Observed(scope, observation, received_at) => {
                    if !accepts(self, &scope, received_at) {
                        reject_identity(events, &scope, "retired-run");
                        continue;
                    }
                    let late_identity = self
                        .shells
                        .get(&scope.session_id)
                        .filter(|shell| shell.run_id == scope.run_id)
                        .and_then(|shell| shell.hook.as_ref())
                        .is_some_and(|hook| {
                            (scope.fork_source_id.is_some()
                                || hook
                                    .resume
                                    .as_ref()
                                    .is_some_and(ResumeMonitor::fresh_permission))
                                && hook
                                    .deadline
                                    .is_some_and(|deadline| received_at >= deadline)
                        });
                    if !late_identity {
                        self.apply_hook_at(scope, observation, received_at, events);
                    }
                }
                HookMessage::DshObserved(scope, payload, received_at) => {
                    if accepts(self, &scope, received_at) {
                        self.apply_dsh_hook(scope, &payload, events);
                    }
                }
                HookMessage::AntigravityObserved(scope, source, payload, received_at) => {
                    if accepts(self, &scope, received_at) {
                        self.apply_antigravity_hook(scope, source, payload, received_at, events);
                    } else {
                        reject_identity(events, &scope, "retired-run");
                    }
                }
                HookMessage::Retired(scope) => reject_identity(events, &scope, "retired-run"),
            }
        }
        drained
    }

    fn poll_provider_hooks(&mut self, events: &mut Vec<OwnerEvent>) {
        let hooks_drained = self.poll_provider_hook_messages(events, 64, |_, _, _| true);
        let antigravity_timeouts: Vec<_> = self
            .shells
            .iter_mut()
            .filter_map(|(id, shell)| {
                let hook = shell.hook.as_mut()?;
                if shell.ended
                    || shell.retiring
                    || !hook
                        .deadline
                        .is_some_and(|deadline| deadline <= Instant::now())
                {
                    return None;
                }
                let agy = hook.antigravity.as_mut()?;
                (agy.binding.is_some()
                    || matches!(agy.run.deadline_elapsed(), AntigravityRecovery::Failed(_)))
                .then(|| (id.clone(), shell.run_id.clone(), agy.binding.is_some()))
            })
            .collect();
        for (id, run_id, resume) in antigravity_timeouts {
            if resume {
                let scope = Scope {
                    profile: LaunchProfile::Antigravity,
                    session_id: id,
                    run_id,
                    generation: self.generation.clone(),
                    expected_id: None,
                    fork_source_id: None,
                };
                self.park_antigravity_restore(
                    &scope,
                    "Antigravity restore identity timed out",
                    events,
                );
            } else {
                self.park_fork_run(&id, &run_id, FORK_IDENTITY_TIMEOUT, events);
            }
        }
        let dsh_timeouts = self
            .shells
            .iter_mut()
            .filter_map(|(id, shell)| {
                let hook = shell.hook.as_mut()?;
                if !shell.retiring && hook.standard_pending.is_some_and(|at| at <= Instant::now()) {
                    return Some(id.clone());
                }
                if shell.ended
                    || shell.retiring
                    || !hook
                        .deadline
                        .is_some_and(|deadline| deadline <= Instant::now())
                {
                    return None;
                }
                if let Some(DshObservation::Resume(resume, _)) = &mut hook.dsh
                    && resume.timeout(&shell.run_id)
                {
                    return Some(id.clone());
                }
                None
            })
            .collect::<Vec<_>>();
        for id in dsh_timeouts {
            self.park_dsh_run(&id, "DSH restore identity timed out", events);
        }
        let mut codex_effects = Vec::new();
        if !self.closing {
            for (id, shell) in &mut self.shells {
                if !shell.ended
                    && !shell.retiring
                    && let Some(hook) = &mut shell.hook
                    && let Some(codex) = &mut hook.codex
                    && let Some(effect) = codex.poll_error(&shell.cwd, false)
                {
                    codex_effects.push((id.clone(), shell.run_id.clone(), effect));
                }
            }
        }
        for (id, run_id, effect) in codex_effects {
            self.apply_codex_effect(&id, &run_id, effect, None, events);
        }
        // Transcript reads can see output from hooks still queued in the next batch.
        self.poll_claude_transcripts(events, hooks_drained);
        self.poll_codex_titles(events);
        self.poll_codex_handoff_identities(events);
        self.poll_codex_switches(events);
        self.poll_antigravity_titles(events);
        self.poll_antigravity_transcripts();
        let expired_codex_forks = self
            .shells
            .iter()
            .filter_map(|(id, shell)| {
                let hook = shell.hook.as_ref()?;
                (!shell.ended
                    && !shell.retiring
                    && !hook.codex_handoff.as_ref().is_some_and(|startup| startup.waiting_for_trust)
                    && hook
                        .deadline
                        .is_some_and(|deadline| deadline <= Instant::now()))
                .then(|| {
                    hook.fork
                        .clone()
                        .map(|(key, authority)| (id.clone(), key, authority))
                })
                .flatten()
            })
            .collect::<Vec<_>>();
        for (id, key, authority) in expired_codex_forks {
            self.fail_codex_fork_run(&id, &key, &authority, FORK_IDENTITY_TIMEOUT, events);
        }
        let mut expired_forks = Vec::new();
        let mut expired_permission_restores = Vec::new();
        let mut expired_codex_restores = Vec::new();
        for (session_id, shell) in &mut self.shells {
            if !self.closing
                && !shell.ended
                && !shell.retiring
                && let Some(hook) = &mut shell.hook
                && !hook
                    .resume
                    .as_ref()
                    .is_some_and(ResumeMonitor::waiting_for_bypass_consent)
                && hook
                    .deadline
                    .is_some_and(|deadline| deadline <= Instant::now())
            {
                hook.deadline = None;
                if let Some(resume) = &hook.codex_resume {
                    if resume.permission_respawn {
                        expired_permission_restores.push((
                            session_id.clone(),
                            shell.run_id.clone(),
                            resume.binding_id.clone(),
                            true,
                        ));
                    } else {
                        let ready = !shell.worker.is_finished()
                            && (resume.has_visible_output()
                                || shell.emitted_output
                                    && hook.codex.as_ref().is_some_and(|codex| {
                                        codex.find_rollout(resume.identity).is_some()
                                    }));
                        expired_codex_restores.push((
                            session_id.clone(),
                            shell.run_id.clone(),
                            resume.binding_id.clone(),
                            ready,
                        ));
                    }
                    continue;
                }
                let restore = hook
                    .resume
                    .as_mut()
                    .filter(|resume| resume.tracks_restore());
                let mut restore_state = "none".to_owned();
                if let Some(resume) = restore {
                    if resume.fresh_permission() {
                        hook.permission_identity_error =
                            Some(FRESH_PERMISSION_IDENTITY_TIMEOUT.into());
                        continue;
                    }
                    if (resume.permission_respawn || resume.rebuild_parent.is_some())
                        && let Some(binding_id) = &resume.binding_id
                    {
                        expired_permission_restores.push((
                            session_id.clone(),
                            shell.run_id.clone(),
                            binding_id.clone(),
                            false,
                        ));
                        continue;
                    }
                    let Some(binding_id) = &resume.binding_id else {
                        expired_forks.push((session_id.clone(), shell.run_id.clone()));
                        continue;
                    };
                    match sessions::claude_binding(&self.connection, session_id) {
                        Ok(Some(binding)) if binding.id == *binding_id => {
                            restore_state = binding.restore_state;
                        }
                        Ok(_) => {}
                        Err(error) => diagnostic(
                            events,
                            session_id,
                            format!("Read Claude restore state: {error:#}"),
                        ),
                    }
                    resume.release_readiness();
                }
                events.push(OwnerEvent::ProviderIdentity(json!({
                    "result": "timed-out", "sessionId": session_id, "runId": shell.run_id,
                    "provider": hook.profile.kind(),
                    "providerSessionId": hook.resume.as_ref().and_then(|resume| resume.expected_id.as_deref()),
                    "restoreState": restore_state,
                    "restoreError": null, "spawnRevision": hook.launch_metadata.get("spawnRevision"),
                })));
            }
        }
        for (session_id, run_id) in expired_forks {
            self.park_fork_run(&session_id, &run_id, FORK_IDENTITY_TIMEOUT, events);
        }
        for (session_id, run_id, binding_id, ready) in expired_codex_restores {
            if ready {
                // Keep the identity and failure monitor armed for a late
                // SessionStart or an error after the CLI's interactive screen.
                let result = self.commit_codex_restore(
                    &session_id,
                    ClaudeRestore::Ready {
                        binding_id: &binding_id,
                        run_id: &run_id,
                    },
                    Some(&run_id),
                    events,
                );
                let result = result.and_then(|changed| {
                    // Automatic resumes already have no restore banner to clear.
                    if !changed
                        && let Some(binding) = self.codex_binding(&session_id)?
                        && binding.id == binding_id
                        && binding.restore_state == "none"
                    {
                        events.push(OwnerEvent::ProviderIdentity(json!({
                            "result": "timed-out", "sessionId": session_id, "runId": run_id,
                            "provider": "codex", "bindingId": binding.id,
                            "providerSessionId": binding.provider_session_id,
                            "restoreState": binding.restore_state, "restoreError": null,
                            "spawnRevision": binding.metadata["spawnRevision"],
                        })));
                    }
                    Ok(())
                });
                if let Err(error) = result {
                    diagnostic(
                        events,
                        &session_id,
                        format!("Clear Codex restore: {error:#}"),
                    );
                    if let Some(hook) = self
                        .shells
                        .get_mut(&session_id)
                        .and_then(|shell| shell.hook.as_mut())
                    {
                        hook.deadline = Some(Instant::now() + IDENTITY_TIMEOUT);
                    }
                }
            } else {
                self.park_codex_run(
                    &session_id,
                    &run_id,
                    &binding_id,
                    "provider resume identity confirmation timed out",
                    events,
                );
            }
        }
        for (session_id, run_id, binding_id, codex) in expired_permission_restores {
            let error = "provider resume identity confirmation timed out";
            if codex {
                self.park_codex_run(&session_id, &run_id, &binding_id, error, events);
            } else {
                self.park_provider_run(&session_id, &run_id, &binding_id, error, events);
            }
        }
        for (session_id, shell) in &mut self.shells {
            if !self.closing
                && !shell.ended
                && !shell.retiring
                && let Some(bytes) = shell
                    .hook
                    .as_mut()
                    .and_then(|hook| hook.resume.as_mut())
                    .and_then(ResumeMonitor::due_input)
            {
                write_resume_input(session_id, shell, bytes, events);
            }
        }
    }

    fn apply_antigravity_hook(
        &mut self,
        scope: Scope,
        source: antigravity_events::Source,
        payload: Value,
        received_at: Instant,
        events: &mut Vec<OwnerEvent>,
    ) {
        let Some(shell) = self.shells.get_mut(&scope.session_id).filter(|shell| {
            !self.closing
                && !shell.ended
                && !shell.retiring
                && shell.run_id == scope.run_id
                && scope.generation == self.generation
        }) else {
            reject_identity(events, &scope, "retired-run");
            return;
        };
        let Some(hook) = &mut shell.hook else {
            return;
        };
        let Some(agy) = &mut hook.antigravity else {
            return;
        };
        if shell.provider_startup_pending {
            if agy.startup.len() < HOOK_QUEUE_CAPACITY {
                agy.startup.push((scope, source, payload, received_at));
            }
            return;
        }
        if (agy.fork_pending || agy.binding.is_some())
            && hook
                .deadline
                .is_some_and(|deadline| received_at >= deadline)
        {
            return;
        }
        let time = now();
        let first = agy.run.conversation_id().is_none() || shell.ag_guard.as_ref().is_some_and(|g| !g.admitted);
        let data=payload.get("data").filter(|v|v.is_object()).unwrap_or(&payload);
        if source == antigravity_events::Source::Statusline {
            agy.initializing = matches!(data["agent_state"].as_str(), Some("initializing" | "authenticating"))
                && data["version"].as_str().is_some_and(antigravity_launch::verified_version) && data["product"] == "antigravity"
                && data["cwd"] == shell.cwd && first;
            if !agy.initializing {
                agy.setup_output = None;
            }
        }
        let empty = first && agy.run.untouched() && source==antigravity_events::Source::Statusline
            && data["agent_state"]=="idle" && ["session_id","conversation_id","sessionId","conversationId"].iter().all(|k|data[*k].is_null() || data[*k]=="");
        let live = (|| {
            let data = payload
                .get("data")
                .filter(|v| v.is_object())
                .unwrap_or(&payload);
            let model = data["model"]["id"].as_str()?;
            let digest = payload["matouAgyTransport"].as_str()?;
            let digest = match &shell.search_router {
                Some(router) => router.upstream_hash(digest)?,
                None => digest,
            };
            let window = data["context_window"]["context_window_size"].as_u64()?;
            (source == antigravity_events::Source::Statusline
                && data["version"].as_str().is_some_and(antigravity_launch::verified_version)
                && data["product"] == "antigravity"
                && (empty || (data["session_id"].is_string() && data["session_id"] == data["conversation_id"]))
                && data["cwd"] == shell.cwd
                && window > 0)
                .then(|| (model.to_owned(), digest.to_owned(), window))
        })();
        if source == antigravity_events::Source::Statusline
            && let Some((model, hash, window)) = &live
            && hash == &antigravity_launch::endpoint_hash(antigravity_launch::OFFICIAL)
        {
            agy.last_official_status = Some((model.clone(), *window, received_at));
        }
        if source == antigravity_events::Source::Statusline {
            agy.empty_route = None;
            if empty
                && hook.last_submission.is_none()
                && let Some((model, hash, window)) = &live
            {
                let official_hash = antigravity_launch::endpoint_hash(antigravity_launch::OFFICIAL);
                // A live model label is not permission to transfer history.
                // Keep both HUD and observed_native so on-demand OAuth verification can
                // heal a cold-boot probe timeout without ever restarting the card.
                let visible_native = hash == &official_hash
                    && hook.launch_metadata["providerSource"].is_null()
                    && safe_hook_text(model,&hook.secrets).is_some();
                let expected_official_match = hook.launch_metadata["providerSource"]
                    == antigravity_launch::OAUTH
                    && hook.launch_metadata["expectedModel"].as_str().is_some_and(|expected| {
                        antigravity_launch::matches_official_model(&hook.launch_metadata, expected, model)
                    })
                    && antigravity_launch::official_binding(&hook.launch_metadata)
                        .is_some_and(|(bound_model, bound_window)| {
                            antigravity_launch::matches_official_model(
                                &hook.launch_metadata,
                                bound_model,
                                model,
                            ) && bound_window == *window
                        });
                let official = (hook.launch_metadata["agentOAuthIdentity"].is_string()
                    || agy.oauth_candidate.is_some())
                    && (hook.launch_metadata["providerSource"].is_null() || expected_official_match)
                    && hash == &official_hash;
                let routed = hook.launch_metadata["expectedModel"] == *model
                    && hook.launch_metadata["agentEndpointHash"] == *hash
                    && hook.launch_metadata["agentSharedWindow"] == *window;
                if official || routed || visible_native {
                    if visible_native {
                        agy.observed_native = live.clone();
                    }
                    if official || routed {
                        let canonical_live = if let Some(hot) = &hook.hot_override {
                            Some((hot.model.clone(), hash.clone(), hot.window))
                        } else if expected_official_match
                            && let Some(expected) = hook.launch_metadata["expectedModel"].as_str()
                        {
                            Some((expected.to_owned(), hash.clone(), *window))
                        } else {
                            live.clone()
                        };
                        agy.empty_route = canonical_live;
                    }
                    hook.hud.ingest_provider(data, time as f64);
                    if let Err(err) = self.set_work_status(&scope.session_id, events, |s| {
                        (s == "starting").then_some("idle")
                    }) {
                        diagnostic(events, &scope.session_id, err.to_string());
                    }
                    return;
                }
            }
        }
        // A resume hook can echo the previous model. Wait for the live
        // status line before mutating the durable binding or publishing Ready.
        // Native /model changes a model name, never a gateway. Do not
        // persist a foreign model under the old gateway or accept more input.
        if !first
            && source == antigravity_events::Source::Statusline
            && hook.launch_metadata["agentSharedWindow"].is_number()
            && let Some(expected) = hook.launch_metadata["expectedModel"].as_str()
        {
            let data = payload
                .get("data")
                .filter(|v| v.is_object())
                .unwrap_or(&payload);
            if data["conversation_id"].as_str() == agy.run.conversation_id()
                && data["session_id"] == data["conversation_id"]
                && data["cwd"] == shell.cwd
                && data["product"] == "antigravity"
                && data["model"]["id"]
                    .as_str()
                    .is_some_and(|actual| actual != expected)
            {
                // A native /model choice cannot retarget the running gateway.
                // Reopen on the verified same connection to apply this card's
                // saved effort. A foreign provider still takes the rejection path.
                if agy.binding.is_none() && hook.deadline.is_none()
                    && hook.launch_metadata["agentViaChat"]!=true && shell.search_router.is_none()
                    && payload["matouAgyPinnedTransport"].is_string()
                    && payload["matouAgyPinnedTransport"]==hook.launch_metadata["agentEndpointHash"]
                    && data["context_window"]["context_window_size"]==hook.launch_metadata["agentSharedWindow"]
                    && data["version"].as_str().is_some_and(antigravity_launch::verified_version)
                    && let Some(model)=data["model"]["id"].as_str()
                    && let Some(thread)=agy.run.conversation_id()
                    && let Some((old,endpoint,_))=&agy.live_route
                    && old==expected && hook.launch_metadata["agentEndpointHash"]==*endpoint
                    && let Ok(Some(commit))=native_selection::save(&mut self.connection,&scope,
                        &hook.model_root,&mut hook.launch_metadata,"antigravity",thread,
                        antigravity_launch::status_model(model,data["version"].as_str().unwrap_or(""),Some("gemini-4-neon")),
                        None,(self.next_id)())
                {
                    events.push(OwnerEvent::Domain(commit));
                    self.retire_sessions(std::slice::from_ref(&scope.session_id));
                    events.push(OwnerEvent::ReopenProvider {
                        session_id: scope.session_id.clone(),
                        rebuild: None,
                    });
                    return;
                }
                let reason = "Antigravity gateway model changed outside Matou. Resume the card and use the model menu.";
                diagnostic(events, &scope.session_id, reason.into());
                self.park_antigravity_restore(&scope, reason, events);
                return;
            }
        }
        if first && let Some(expected) = hook.launch_metadata["expectedModel"].as_str() {
            let data = payload
                .get("data")
                .filter(|v| v.is_object())
                .unwrap_or(&payload);
            if source != antigravity_events::Source::Statusline {
                return;
            }
            let Some(reported) = data["model"]["id"]
                .as_str()
                .or_else(|| data["model"].as_str())
            else {
                return;
            };
            let mut ids = [
                "session_id",
                "sessionId",
                "conversationId",
                "conversation_id",
            ]
            .iter()
            .filter_map(|name| data[*name].as_str())
            .filter(|id| !id.is_empty());
            let Some(id) = ids.next() else {
                return;
            };
            if !antigravity_launch::matches_official_model(&hook.launch_metadata, expected, reported)
                || ids.any(|other| other != id)
                || (agy.verify_source
                    && !live.as_ref().is_some_and(|(_, hash, window)| {
                        hook.launch_metadata["agentEndpointHash"] == *hash
                            && hook.launch_metadata["agentSharedWindow"].as_u64().is_none_or(|n| n == *window)
                            && (hook.launch_metadata["providerSource"] != antigravity_launch::OAUTH
                                || agy.official_window == Some(*window))
                    }))
            {
                if agy.binding.is_none() && agy.verify_source {
                    diagnostic(events, &scope.session_id, "Antigravity model or window was not confirmed".into());
                    self.retire_sessions(std::slice::from_ref(&scope.session_id));
                } else if agy.binding.is_some() {
                    self.park_antigravity_restore(
                        &scope,
                        "Antigravity model was not confirmed",
                        events,
                    );
                }
                return;
            }
        }
        let update = match agy.run.ingest(&scope.run_id, source, &payload, time) {
            AntigravityOutcome::Ignored => return,
            AntigravityOutcome::SendForkCommand => {
                let (reply, _) = mpsc::channel();
                if shell
                    .worker
                    .send(WorkerCommand::Write {
                        bytes: antigravity_events::FORK_COMMAND.as_bytes().to_vec(),
                        origin: InputOrigin::System,
                        reply,
                    })
                    .is_err()
                {
                    self.park_fork_run(
                        &scope.session_id,
                        &scope.run_id,
                        "Could not send the Antigravity fork command",
                        events,
                    );
                }
                return;
            }
            AntigravityOutcome::IdentityMismatch { .. } => {
                self.park_antigravity_restore(&scope, IDENTITY_MISMATCH, events);
                return;
            }
            AntigravityOutcome::Observed(update) => update,
        };
        if source == antigravity_events::Source::Statusline {
            agy.live_route = live.map(|(reported, hash, window)| {
                if let Some(hot) = &hook.hot_override {
                    (hot.model.clone(), hash, hot.window)
                } else {
                    let normalized = if hook.launch_metadata["providerSource"] == antigravity_launch::OAUTH
                        && let Some(expected) = hook.launch_metadata["expectedModel"].as_str()
                        && antigravity_launch::matches_official_model(&hook.launch_metadata, expected, &reported)
                    {
                        expected.to_owned()
                    } else {
                        reported
                    };
                    (normalized, hash, window)
                }
            });
        }
        agy.auto.observe(
            &update,
            &agy.run,
            agy.live_route.is_some(),
            hook.launch_metadata["agentSummaryCapacity"].as_u64(),
            received_at,
        );
        let mut observed_settings = None;
        if let Some(guard) = &mut shell.ag_guard {
            if source == antigravity_events::Source::Statusline {
                guard.observe(update.payload, received_at);
                if !guard.observing() {
                    observed_settings = guard.observation().cloned();
                }
            } else if update.work_status.is_some_and(|s| s != antigravity_events::WorkStatus::Idle) {
                guard.busy();
            }
            if !guard.admitted && observed_settings.is_none() { return; }
        }
        let observation = observed_settings.as_ref().filter(|s| shell.handoff_settings.as_ref() != Some(*s));
        let identity = observation.map(|s| antigravity_events::Identity {
            conversation_id: s.facts.id.as_str(),
            cwd: s.cwd.to_str(),
            model: s.facts.model.as_deref(),
            permission: ag_handoff::permission(&s.facts),
        }).or_else(|| update.identity.filter(|_| shell.ag_guard.as_ref().is_none_or(|g| g.observing())));
        if let Some(identity) = identity {
            let mut observed = serde_json::Map::new();
            if let Some(settings) = observation {
                observed.insert("restore_baseline".into(), json!(settings));
            }
            // Pin the first verified pair. A later statusline cannot change
            // the return destination or enlarge the saved official window.
            if agy.official_window.is_none()
                && let Some(digest) = hook.launch_metadata["agentOAuthIdentity"].as_str().or(agy.oauth_candidate.as_deref())
                && source == antigravity_events::Source::Statusline
                && let Some((model, hash, window)) = &agy.live_route
                && identity.model == Some(model.as_str())
                && safe_hook_text(model, &hook.secrets) == Some(model.as_str())
                && hash == &antigravity_launch::endpoint_hash(antigravity_launch::OFFICIAL)
            {
                observed.insert("agentOAuthIdentity".into(), json!(digest));
                observed.insert("agentOfficialRoot".into(),json!(antigravity_launch::endpoint_hash(&agy.catalog_root.to_string_lossy())));
                observed.insert("agentOfficial".into(), json!({"model": model, "contextWindow": window}));
            }
            observed.insert("cwd".into(), json!(shell.cwd));
            if let Some(model) = identity
                .model
                .and_then(|model| safe_hook_text(model, &hook.secrets))
            {
                let stored_model = if let Some(hot) = &hook.hot_override {
                    hot.model.as_str()
                } else if hook.launch_metadata["providerSource"] == antigravity_launch::OAUTH
                    && let Some(expected) = hook.launch_metadata["expectedModel"].as_str()
                    && antigravity_launch::matches_official_model(&hook.launch_metadata, expected, model)
                {
                    expected
                } else {
                    model
                };
                observed.insert("model".into(), json!(stored_model));
            }
            if let Some(permission) = identity.permission {
                observed.insert("permissionMode".into(), json!(permission.as_str()));
            }
            if agy.run.can_fork() {
                observed.insert("canFork".into(), json!(true));
            }
            let id = (self.next_id)();
            for key in [
                "providerSource",
                "agentEndpointHash",
                "agentEffort",
                "agentContextWindow",
                "agentSharedWindow",
                "agentWindows",
                "agentOfficial",
                "agentOfficialRoot",
                "expectedModelDisplay",
                "agentOAuthIdentity",
                "agentAutoCompaction",
                "agentCompaction",
                "agentCompactionEffort",
                "agentViaChat", "agentCompactionViaChat", "agentCompactionHash",
                "agentWebSearch",
                "agentWebSearchEffort",
                "agentWebSearchHash",
            ] {
                if let Some(value) = hook.launch_metadata.get(key) {
                    observed.insert(key.into(), value.clone());
                }
            }
            let observed_window = observed
                .get("agentOfficial")
                .and_then(|v| v["contextWindow"].as_u64());
            let commit = sessions::record_antigravity_identity(
                &mut self.connection,
                &command(id.clone(), "provider-hook.identity", id.clone()),
                &sessions::ProviderIdentity {
                    binding_id: &id,
                    session_id: &scope.session_id,
                    run_id: &scope.run_id,
                    generation: &scope.generation,
                    provider_session_id: identity.conversation_id,
                    expected_id: scope.expected_id.as_deref().filter(|_| first),
                    launch_metadata: &hook.launch_metadata,
                    observed_metadata: &Value::Object(observed),
                    event_name: update.event_name.unwrap_or("statusline"),
                    first_for_run: first,
                },
                time,
            );
            match commit {
                Ok(commit) => {
                    hook.deadline = None;
                    if let Some(resume) = &mut hook.resume {
                        resume.stop_trust();
                    }
                    if let Some(guard) = &mut shell.ag_guard && !guard.observing() {
                        guard.admitted = true;
                        shell.handoff_settings = observed_settings;
                    }
                    agy.official_window = agy.official_window.or(observed_window);
                    agy.binding = None;
                    agy.fork_pending = false;
                    hook.hud.set_resumable(true);
                    if first {
                        let mut result = commit.result.clone();
                        result["result"] = json!("confirmed");
                        events.push(OwnerEvent::ProviderIdentity(result));
                    }
                    events.push(OwnerEvent::Domain(commit));
                }
                Err(_) => {
                    if agy.fork_pending {
                        self.park_fork_run(
                            &scope.session_id,
                            &scope.run_id,
                            "Could not save the Antigravity fork identity",
                            events,
                        );
                    } else if agy.binding.is_some() {
                        self.park_antigravity_restore(
                            &scope,
                            "Could not save the Antigravity identity",
                            events,
                        );
                    } else {
                        reject_identity(events, &scope, "binding-write-failed");
                    }
                    return;
                }
            }
        }
        if let Some(path) = update.transcript_path.map(Path::new)
            && let Some(identity) = agy.run.conversation_id()
            && let Some(relative) = crate::antigravity_catalog::transcript_path(identity)
            && let Some(conversation) = relative
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
            && path.is_absolute()
            && path.extension().is_some_and(|ext| ext == "jsonl")
            && agy.transcript_path.as_deref() != Some(path)
            && path
                .canonicalize()
                .ok()
                .zip(agy.catalog_root.canonicalize().ok())
                .is_some_and(|(path, root)| path.starts_with(root.join(conversation)))
        {
            agy.transcript_path = path.canonicalize().ok();
            agy.transcript = LiveTranscript::default();
            agy.transcript_poll = Instant::now();
        }
        let mut hud = Value::Object(update.payload.clone());
        if let Some(event) = update.event_name {
            hud["hookEventName"] = json!(event);
        }
        hook.rescue_ready |= agy.run.conversation_id().is_some()
            && !matches!(
                hud["agent_state"].as_str(),
                Some("initializing" | "authenticating")
            );
        let status = update
            .work_status
            .filter(|_| hook.last_submission.is_none_or(|sent| sent <= received_at));
        let notification = update.notification.map(|notification| {
            let mut payload = json!(notification);
            redact_hud(&mut payload, &hook.secrets);
            payload["operation"] = json!("upsert");
            payload
        });
        if update.title_candidate.is_some() {
            // The CLI can publish its title just after the Stop hook arrives.
            let start = Instant::now();
            agy.title_check = Some((
                start + Duration::from_millis(250),
                start + Duration::from_secs(4),
            ));
        }
        let title_root = update
            .title_candidate
            .as_ref()
            .map(|_| agy.catalog_root.clone());
        if let Some(event) = update.event_name {
            hook.observe_rescue_tool(event, &hud, &shell.cwd);
            hook.context_session_ended = event == "SessionEnd";
        }
        redact_hud(&mut hud, &hook.secrets);
        hook.hud.ingest_provider(&hud, time as f64);
        if let Some(status) = status {
            use antigravity_events::WorkStatus;
            let status = match status {
                WorkStatus::Starting => "starting",
                WorkStatus::Idle => "idle",
                WorkStatus::Running => "running",
                WorkStatus::NeedsInput => "needs-input",
                WorkStatus::Error => "error",
            };
            if let Err(error) = self.set_work_status(&scope.session_id, events, |_| Some(status)) {
                diagnostic(events, &scope.session_id, format!("{error:#}"));
            }
        }
        if let Some(payload) = notification {
            let id = (self.next_id)();
            match sessions::publish_provider_notification(
                &mut self.connection,
                &command(id.clone(), "agent.notification", id),
                &scope.session_id,
                &scope.run_id,
                &scope.generation,
                "antigravity",
                payload,
                time,
            ) {
                Ok(commit) => events.push(OwnerEvent::Domain(commit)),
                Err(error) => diagnostic(events, &scope.session_id, format!("{error:#}")),
            }
        }
        if let (Some(conversation), Some(data_root)) = (update.title_candidate, title_root) {
            self.observe_antigravity_title(&scope, &conversation, &data_root, events);
        }
    }

    fn poll_antigravity_transcripts(&mut self) {
        let at = Instant::now();
        for shell in self
            .shells
            .values_mut()
            .filter(|shell| !shell.ended && !shell.retiring)
        {
            let Some(hook) = &mut shell.hook else {
                continue;
            };
            let Some(agy) = &mut hook.antigravity else {
                continue;
            };
            if agy.transcript_poll > at {
                continue;
            }
            let Some(identity) = agy.run.conversation_id() else {
                continue;
            };
            let Some(path) = Self::antigravity_transcript_for_session(agy) else {
                continue;
            };
            let more = agy
                .transcript
                .poll(&agy.catalog_root, &path, identity, |row| {
                    hook.hud.ingest_antigravity_row(row)
                })
                .unwrap_or_default();
            agy.transcript_poll = at
                + if more {
                    Duration::from_millis(25)
                } else {
                    Duration::from_secs(1)
                };
        }
    }

    fn antigravity_transcript_for_session(agy: &AntigravityObservation) -> Option<PathBuf> {
        let identity = agy.run.conversation_id()?;
        antigravity_transcript_candidate(
            &agy.catalog_root,
            identity,
            agy.transcript_path.as_deref(),
        )
    }

    fn poll_antigravity_titles(&mut self, events: &mut Vec<OwnerEvent>) {
        let now = Instant::now();
        let due: Vec<_> = self
            .shells
            .iter_mut()
            .filter_map(|(session_id, shell)| {
                if self.closing || shell.ended || shell.retiring {
                    return None;
                }
                let agy = shell.hook.as_mut()?.antigravity.as_mut()?;
                let (next, until) = agy.title_check?;
                if next > now {
                    return None;
                }
                agy.title_check = (now < until).then(|| (now + Duration::from_secs(1), until));
                let conversation = agy.run.conversation_id()?.to_owned();
                Some((
                    session_id.clone(),
                    shell.run_id.clone(),
                    conversation,
                    agy.catalog_root.clone(),
                ))
            })
            .collect();
        for (session, run, conversation, root) in due {
            let scope = Scope {
                session_id: session,
                run_id: run,
                generation: self.generation.clone(),
                profile: LaunchProfile::Antigravity,
                expected_id: None,
                fork_source_id: None,
            };
            self.observe_antigravity_title(&scope, &conversation, &root, events);
        }
    }

    fn observe_antigravity_title(
        &mut self,
        scope: &Scope,
        conversation: &str,
        catalog_root: &Path,
        events: &mut Vec<OwnerEvent>,
    ) {
        let catalog = AntigravityCatalog::new(catalog_root);
        let Ok(Some(title)) = catalog.latest_auto_title(conversation) else {
            return;
        };
        let Some(title) = self
            .shells
            .get(&scope.session_id)
            .and_then(|shell| shell.hook.as_ref())
            .and_then(|hook| safe_hook_text(&title, &hook.secrets))
        else {
            return;
        };
        let id = (self.next_id)();
        match sessions::observe_provider_title(
            &mut self.connection,
            &command(id.clone(), "provider-hook.title", id),
            &scope.session_id,
            &scope.run_id,
            &scope.generation,
            "antigravity",
            conversation,
            title,
            now(),
        ) {
            Ok(Some(commit)) => {
                if let Some(agy) = self
                    .shells
                    .get_mut(&scope.session_id)
                    .and_then(|shell| shell.hook.as_mut())
                    .and_then(|hook| hook.antigravity.as_mut())
                {
                    agy.title_check = None;
                }
                events.push(OwnerEvent::Domain(commit));
            }
            Ok(None) => {}
            Err(error) => diagnostic(events, &scope.session_id, format!("{error:#}")),
        }
    }

    fn park_antigravity_restore(
        &mut self,
        scope: &Scope,
        reason: &str,
        events: &mut Vec<OwnerEvent>,
    ) {
        let binding = self
            .shells
            .get_mut(&scope.session_id)
            .and_then(|shell| shell.hook.as_mut())
            .and_then(|hook| hook.antigravity.as_mut())
            .and_then(|agy| agy.binding.take());
        self.retire_sessions(std::slice::from_ref(&scope.session_id));
        if let Some(binding_id) = binding
            && let Err(error) = self.commit_antigravity_restore(
                &scope.session_id,
                ClaudeRestore::Fail {
                    binding_id: &binding_id,
                    error: reason,
                },
                Some(&scope.run_id),
                events,
            )
        {
            diagnostic(events, &scope.session_id, format!("{error:#}"));
        }
    }

    fn apply_dsh_hook(&mut self, scope: Scope, payload: &Value, events: &mut Vec<OwnerEvent>) {
        let Some(shell) = self.shells.get_mut(&scope.session_id).filter(|shell| {
            !self.closing
                && !shell.ended
                && !shell.retiring
                && shell.run_id == scope.run_id
                && scope.generation == self.generation
        }) else {
            return;
        };
        let Some(hook) = &mut shell.hook else {
            return;
        };
        if shell.provider_startup_pending {
            if hook.dsh_pending.len() < HOOK_QUEUE_CAPACITY {
                hook.dsh_pending.push((scope, payload.clone()));
            }
            return;
        }
        let Some(observer) = &mut hook.dsh else {
            return;
        };
        if hook.standard_pending.is_some() && payload["event_type"] != "ready" {
            return;
        }
        let update = match observer.observe(&scope.run_id, payload) {
            DshEventOutcome::Observed(update) => update,
            DshEventOutcome::Ignored => return,
            DshEventOutcome::IdentityMismatch { .. } => {
                self.park_dsh_run(
                    &scope.session_id,
                    "DSH restore returned a different session identity",
                    events,
                );
                return;
            }
        };
        let event = payload["event_type"].as_str();
        let data = &payload["event_data"];
        if event == Some("ready") || event == Some("model/selection") {
            let hud = &payload["hud"];
            if event == Some("ready") && hook.deadline.is_none()
                && payload["ready"] == true && payload["persisted"] == true
                && payload["selectable"] == true && payload["agent_status"] == "idle"
                && payload["cwd"].as_str().is_some_and(|cwd|Path::new(cwd)==Path::new(&shell.cwd))
                && hook.launch_metadata["dshEffortAdapter"] != true
                && !dsh_launch::matches_selection(&hook.launch_metadata,hud)
                && let Some(hash)=hook.launch_metadata["agentEndpointHash"].as_str().and_then(|v|v.get(..16))
                && hud["provider"]==format!("matou-{hash}")
                && let Some(model)=hud["model"].as_str()
                && let Ok(Some(commit))=native_selection::save(&mut self.connection,&scope,
                    &hook.model_root,&mut hook.launch_metadata, "dsh",update.session_id,model,
                    hud["effort"].as_str(),(self.next_id)())
            {
                events.push(OwnerEvent::Domain(commit));
            }
            let dsh_match_meta = if let Some(hot) = &hook.hot_override {
                let mut m = hook.launch_metadata.clone();
                m["model"] = json!(hot.launch_model);
                m
            } else {
                hook.launch_metadata.clone()
            };
            let matches = event == Some("ready")
                && payload["ready"] == true
                && payload["selectable"] == true
                && payload["cwd"]
                    .as_str()
                    .is_some_and(|cwd| Path::new(cwd) == Path::new(&shell.cwd))
                && dsh_launch::matches_selection(&dsh_match_meta, hud);
            hook.dsh_empty = (matches
                && payload["persisted"] == false
                && payload["agent_status"] == "idle"
                && payload["pending_count"] == 0
                && payload["turn_error"] == false)
                .then(Instant::now);
            let matches = matches && payload["persisted"] == true;
            if hook.dsh_standard && event == Some("ready") {
                if payload["standardVerified"] != true
                    || payload["ready"] != true
                    || (hook.standard_pending.is_some()
                        && !dsh_launch::matches_selection(&dsh_match_meta, hud))
                {
                    diagnostic(
                        events,
                        &scope.session_id,
                        "DSH standard compaction could not be confirmed".into(),
                    );
                    self.park_dsh_run(
                        &scope.session_id,
                        "DSH standard compaction unavailable",
                        events,
                    );
                    return;
                }
                hook.standard_pending = None;
            }
            hook.dsh_usage = payload["switchTokens"]
                .as_u64()
                .filter(|n| {
                    matches
                        && *n > 0
                        && hud["contextWindowSize"].as_u64().is_some_and(|w| {
                            if let Some(hot) = &hook.hot_override {
                                w > 0 && *n < hot.window
                            } else {
                                *n < w
                                    && hook.launch_metadata["agentContextWindow"]
                                        .as_u64()
                                        .is_none_or(|size| size == w)
                            }
                        })
                })
                .map(|n| (update.session_id.to_owned(), n, Instant::now()));
            if hook.dsh_switch
                && hook.deadline.is_some()
                && event == Some("ready")
                && (!matches || hook.dsh_usage.is_none() || payload["switchApplied"] != true)
            {
                self.park_dsh_run(&scope.session_id, "DSH model recovery unconfirmed", events);
                return;
            }
        }
        let mut saved_settings = None;
        if let Some(guard) = &mut hook._registration.dsh_guard
            && let Some(snapshot) = guard.observe(&scope.run_id, payload) {
            if !self.mode_switches.contains_key(&scope.session_id)
                && shell.handoff_settings.as_ref().is_some_and(|old| old != &snapshot)
            {
                saved_settings = Some(json!({"restore_baseline":snapshot, "model":snapshot.facts.model}));
                shell.prepared_conversation = None;
            }
            shell.handoff_settings = Some(snapshot);
        }
        hook.rescue_ready |= event == Some("ready") && payload["ready"] == true;
        if event == Some("compaction/end")
            && data.get("completed").and_then(Value::as_bool) != Some(false)
            && (data["error"].is_null() || data["error"] == "" || data["error"] == false)
        {
            hook.dsh_compacted_percent = hook.hud.context_metrics(None).0;
            hook.context_guard.on_compaction();
        }
        // The terminal may be closed directly after changing a model or
        // permission. Save only a fresh, native, idle readback on this run.
        if let Some(identity) = update.identity.or_else(|| saved_settings.as_ref().map(|_| {
            crate::dsh_events::DshIdentity {
                session_id: update.session_id, persisted: true, cwd: payload["cwd"].as_str(),
            }
        }))
            && identity.persisted
        {
            let expected = match observer {
                DshObservation::Resume(resume, _) if hook.deadline.is_some() => {
                    Some(resume.original_binding().0)
                }
                _ if saved_settings.is_some() => Some(identity.session_id),
                _ => None,
            };
            if identity.cwd.is_some_and(|cwd| {
                Path::new(cwd).canonicalize().ok() != Path::new(&shell.cwd).canonicalize().ok()
            }) {
                self.park_dsh_run(
                    &scope.session_id,
                    "DSH restore returned a different working directory",
                    events,
                );
                return;
            }
            let id = (self.next_id)();
            match sessions::record_dsh_identity(
                &mut self.connection,
                &command(id.clone(), "provider-hook.dsh-identity", id.clone()),
                &sessions::ProviderIdentity {
                    binding_id: &id,
                    session_id: &scope.session_id,
                    run_id: &scope.run_id,
                    generation: &scope.generation,
                    provider_session_id: identity.session_id,
                    expected_id: expected,
                    launch_metadata: &hook.launch_metadata,
                    observed_metadata: if hook.dsh_switch && expected.is_some() {
                        &hook.launch_metadata
                    } else {
                        saved_settings.as_ref().unwrap_or(&Value::Null)
                    },
                    event_name: "ready",
                    first_for_run: hook.deadline.is_some(),
                },
                now(),
            ) {
                Ok(commit) => {
                    let mut confirmed = commit.result.clone();
                    confirmed["result"] = json!("confirmed");
                    events.push(OwnerEvent::ProviderIdentity(confirmed));
                    events.push(OwnerEvent::Domain(commit));
                    hook.deadline = None;
                    hook.hud.set_resumable(true);
                }
                Err(_) => {
                    self.park_dsh_run(&scope.session_id, "Could not save the DSH identity", events);
                    return;
                }
            }
        }
        hook.hud.ingest_provider(
            &json!({
                "dsh_session_id": update.session_id,
                "dsh_hud": update.hud,
                "dsh_work_status": update.work_status,
            }),
            now() as f64,
        );
        let title = update
            .title
            .filter(|title| safe_hook_text(title, &hook.secrets).is_some());
        if hook.dsh_status != Some(update.work_status) || title.is_some() {
            let status = match update.work_status {
                DshWorkStatus::Idle => "idle",
                DshWorkStatus::Running => "running",
                DshWorkStatus::NeedsInput => "needs-input",
                DshWorkStatus::Error => "error",
            };
            let id = (self.next_id)();
            match sessions::project_dsh_status(
                &mut self.connection,
                &command(id.clone(), "provider-hook.dsh-status", id),
                &scope.session_id,
                &scope.run_id,
                status,
                title,
                now(),
            ) {
                Ok(commit) => {
                    hook.dsh_status = Some(update.work_status);
                    events.push(OwnerEvent::Domain(commit));
                }
                Err(error) => diagnostic(events, &scope.session_id, format!("{error:#}")),
            }
        }
        if let Some(notification) = update.notification {
            let mut payload = json!(notification);
            redact_hud(&mut payload, &hook.secrets);
            payload["operation"] = json!("upsert");
            let id = (self.next_id)();
            match sessions::publish_provider_notification(
                &mut self.connection,
                &command(id.clone(), "agent.notification", id),
                &scope.session_id,
                &scope.run_id,
                &scope.generation,
                "dsh",
                payload,
                now(),
            ) {
                Ok(commit) => events.push(OwnerEvent::Domain(commit)),
                Err(error) => diagnostic(events, &scope.session_id, format!("{error:#}")),
            }
        }
    }

    fn park_dsh_run(&mut self, session_id: &str, error: &str, events: &mut Vec<OwnerEvent>) {
        let binding = self
            .shells
            .get_mut(session_id)
            .and_then(|shell| shell.hook.as_mut())
            .and_then(|hook| {
                hook.deadline = None;
                match hook.dsh.take() {
                    Some(DshObservation::Resume(_, binding)) => Some(binding),
                    _ => None,
                }
            });
        if let Some(binding_id) = binding
            && let Err(failure) = self.change_dsh_restore(
                session_id,
                ClaudeRestore::Fail {
                    binding_id: &binding_id,
                    error,
                },
            )
        {
            diagnostic(events, session_id, format!("{failure:#}"));
        }
        self.retire_sessions(&[session_id.to_owned()]);
    }

    fn poll_claude_transcripts(&mut self, events: &mut Vec<OwnerEvent>, hooks_drained: bool) {
        if self.closing {
            return;
        }
        let at = Instant::now();
        let ready: Vec<_> = self
            .shells
            .iter()
            .filter_map(|(id, shell)| {
                let hook = shell.hook.as_ref()?;
                let due = hook.claude_transcript_poll.is_some_and(|due| due <= at);
                let resumed = hooks_drained && hook.claude_transcript_resumed();
                (!shell.ended && !shell.retiring && (due || resumed)).then(|| (id.clone(), due))
            })
            .collect();
        for (id, due) in ready {
            if due {
                self.observe_claude_transcript(&id, events);
            }
            if hooks_drained
                && self.shells[&id]
                    .hook
                    .as_ref()
                    .is_some_and(RunHook::claude_transcript_resumed)
            {
                self.recover_claude_work(&id, events);
            }
        }
    }

    fn record_native_role_effort(
        db: &Connection, session: &str, gateway: &Gateway, selector: &str, level: &str,
    ) -> Result<()> {
        let Some(role) = selector.strip_prefix("matou-role/") else { return Ok(()) };
        let (provider_id, model) = gateway.managed_role(selector).context("Claude route changed")?;
        gateway.set_session_effort(role, Some(level.into()))?;
        let key = matou_native_core::provider_config::AgentTarget {
            source: format!("claude-role/{role}/claude-code"), provider_id, model,
        };
        Self::save_card_effort(db, session, "claude-code", &key, Some(level))
    }

    fn observe_claude_transcript(&mut self, session_id: &str, events: &mut Vec<OwnerEvent>) {
        let Some(shell) = self
            .shells
            .get_mut(session_id)
            .filter(|shell| !shell.ended && !shell.retiring)
        else {
            return;
        };
        let Some(hook) = &mut shell.hook else {
            return;
        };
        let Some((root, path, identity)) = hook
            .claude_projects
            .as_deref()
            .zip(hook.claude_transcript.as_deref())
            .zip(
                hook.last_observation
                    .as_ref()
                    .and_then(|last| last.identity.as_deref()),
            )
            .map(|((root, path), identity)| (root, path, identity.trim()))
        else {
            // A seeded resume transcript becomes readable to this run once its
            // authenticated identity arrives.
            hook.claude_transcript_poll = hook
                .claude_transcript
                .as_ref()
                .map(|_| Instant::now() + Duration::from_millis(250));
            return;
        };
        let submitted = hook.last_submission.map(|sent| {
            now() as f64 - sent.elapsed().as_secs_f64() * 1000.
        });
        let mut ended = false;
        let mut confirmed_effort = None;
        let backlog = hook.claude_live.poll(root, path, identity, |row| {
            if let Some(row) = row
                && let Some((selector, _)) = &hook.claude_model_statusline
                && let Some(native) = hook.claude_native_effort.as_deref()
                && let Some(level) = claude_effort_receipt(row, submitted, selector, native)
            {
                confirmed_effort = Some(level.to_owned());
            }
            if let Some(row) = row
                && matches!(row["type"].as_str(), Some("user" | "assistant"))
                && row["isSidechain"] != true && row["is_sidechain"] != true
            {
                ended = claude_turn_ended(row, submitted, hook.claude_waiting_since_ms);
            }
            if let Some(row) = row {
                let content = &row["message"]["content"];
                if row["type"] == "assistant"
                    && row["isSidechain"] != true
                    && row["is_sidechain"] != true
                    && row["isApiErrorMessage"] != true
                    && row["message"]["model"] != "<synthetic>"
                    && (content
                        .as_array()
                        .is_some_and(|content| !content.is_empty())
                        || crate::provider_hook::nonempty(content).is_some())
                    && let Some(at) = timestamp_ms(&row["timestamp"])
                    && hook
                        .claude_transcript_activity_at_ms
                        .is_none_or(|last| at > last)
                {
                    hook.claude_transcript_activity_at_ms = Some(at);
                }
            } else {
                hook.claude_transcript_activity_at_ms = None;
            }
            hook.hud.ingest_live_claude_history(row)
        });
        if let Some(level) = confirmed_effort
            && let Some((selector, _)) = &hook.claude_model_statusline
            && let Some(gateway) = &shell.gateway
            && let Some(role) = selector.strip_prefix("matou-role/")
            && gateway.effort_status(role).is_some_and(|(_, current)| current.as_deref() != Some(&level))
        {
            if let Err(error) = Self::record_native_role_effort(&self.connection, session_id, gateway, selector, &level) {
                diagnostic(events, session_id, format!("save Claude effort: {error:#}"));
            }
            self.context_cards_changed = true;
        }
        if matches!(backlog, Ok(false)) {
            hook.hud.publish_transcript_context();
            hook.sync_gateway_context();
        }
        let backlog = backlog.unwrap_or_default();
        hook.claude_transcript_poll = Some(
            Instant::now()
                + if hook.pending_claude_input.is_some() && !backlog {
                    Duration::from_millis(100)
                } else if backlog {
                    Duration::from_millis(25)
                } else {
                    Duration::from_secs(1)
                },
        );
        if ended && !backlog {
            hook.hud.finish_claude_turn();
            hook.claude_waiting_since_ms=None;
            if let Err(error)=self.set_work_status(session_id,events,|s|
                matches!(s,"needs-input"|"running").then_some("idle")) {
                diagnostic(events,session_id,format!("finish interrupted Claude turn: {error:#}"));
            }
            return;
        }
        let Some(title) = hook
            .claude_live
            .title()
            .and_then(|title| safe_hook_text(title, &hook.secrets))
        else {
            return;
        };
        if hook.claude_observed_title.as_deref() == Some(title) {
            return;
        }
        let id = (self.next_id)();
        match sessions::observe_provider_title(
            &mut self.connection,
            &command(id.clone(), "provider-hook.title", id),
            session_id,
            &shell.run_id,
            &self.generation,
            "claude-code",
            identity,
            title,
            now(),
        ) {
            Ok(commit) => {
                hook.claude_observed_title = Some(title.to_owned());
                if let Some(commit) = commit {
                    events.push(OwnerEvent::Domain(commit));
                }
            }
            Err(error) => diagnostic(events, session_id, format!("{error:#}")),
        }
    }

    #[cfg(all(test, target_os = "macos"))]
    fn apply_hook(&mut self, scope: Scope, observation: Observation, events: &mut Vec<OwnerEvent>) {
        self.apply_hook_at(scope, observation, Instant::now(), events);
    }

    fn apply_hook_at(
        &mut self,
        scope: Scope,
        mut observation: Observation,
        received_at: Instant,
        events: &mut Vec<OwnerEvent>,
    ) {
        let Some(shell) = self.shells.get_mut(&scope.session_id).filter(|shell| {
            (!self.closing || shell.promotion_verified())
                && !shell.ended
                && !shell.retiring
                && shell.run_id == scope.run_id
                && scope.generation == self.generation
        }) else {
            reject_identity(events, &scope, "retired-run");
            return;
        };
        let Some(hook) = &mut shell.hook else {
            reject_identity(events, &scope, "retired-run");
            return;
        };
        if hook.codex.is_some() {
            // A delayed startup hook cannot settle a pending model switch.
            if hook.codex_model.as_ref().is_some_and(|live|live.pending) {return}
            self.apply_codex_hook(scope, observation, received_at, events);
            return;
        }
        if hook.permission_identity_error.is_some() {
            return;
        }
        if hook.claude_switch && shell.gateway.is_none() {
            hook.permission_identity_error = Some("Claude gateway missing".into());
            return;
        }
        if hook.profile == LaunchProfile::ClaudeCode
            && let Some(gateway) = shell.gateway.as_ref()
        {
            if observation.event == "SessionStart" {
                let body = observation.hud_payload.as_ref().unwrap_or(&Value::Null);
                let matched = body["matouGatewayDigest"]
                    == antigravity_launch::endpoint_hash(gateway.base_url())
                    && matches!(body["source"].as_str(), Some("startup" | "resume"))
                    && body["cwd"]
                        .as_str()
                        .is_some_and(|cwd| Path::new(cwd) == Path::new(&shell.cwd));
                hook.claude_startup = matched
                    && body["source"] == "startup"
                    && hook.fork.is_none()
                    && (scope.expected_id.is_none() || hook.claude_empty_switch);
                hook.claude_verified_start = observation.identity.clone().filter(|_| matched);
                hook.claude_priced = None;
                hook.claude_empty_status = false;
            }
            // SessionStart has no effective model. Hold it until the matching
            // main status line arrives, in either order, before committing.
            if hook.claude_switch && hook.last_observation.is_none() {
                if observation.identity != scope.expected_id || scope.expected_id.is_none() {
                    hook.permission_identity_error = Some("Claude session changed".into());
                    return;
                }
                if observation.statusline {
                    hook.claude_pending_status = Some(observation);
                } else if observation.event == "SessionStart" {
                    hook.claude_pending_start = Some(observation);
                } else {
                    return;
                }
                let (Some(start), Some(status)) =
                    (&hook.claude_pending_start, &hook.claude_pending_status)
                else {
                    return;
                };
                let id = scope.expected_id.as_deref().unwrap();
                let body = status.hud_payload.as_ref().unwrap_or(&Value::Null);
                let model = status.model.as_deref().unwrap_or("");
                let valid = hook.claude_verified_start.as_deref() == Some(id)
                    && start.hud_payload.as_ref().is_some_and(|p| {
                        p["source"]
                            == (if hook.claude_empty_switch {
                                "startup"
                            } else {
                                "resume"
                            })
                            && p["transcript_path"] == body["transcript_path"]
                    })
                    && hook.main_claude_model_payload(id, body)
                    && (claude_status_usage(body).is_some()
                        || (claude_empty_status(body) && (
                            (hook.claude_empty_switch && hook.claude_startup)
                            // /model alone creates a resumable transcript without any token usage.
                            // The original and rollback both use --resume and report source=resume.
                            || (!hook.claude_empty_switch && hook.launch_metadata["assignedRole"].is_null()
                                && hook.claude_projects.as_deref().and_then(|root|
                                    provider_catalog::resume_transcript(root, Path::new(&shell.cwd), id)
                                ).is_some_and(|path| {
                                    body["transcript_path"].as_str().is_some_and(|reported| {
                                        Path::new(reported).canonicalize().ok().zip(path.canonicalize().ok())
                                            .is_some_and(|(left, right)| left == right)
                                    })
                                }))
                        )))
                    && if hook.launch_metadata["assignedRole"].is_null() {
                        let literal = model.strip_suffix("[1m]").or_else(||model.strip_suffix("[1M]")).unwrap_or(model);
                        hook.launch_metadata["model"] == literal
                            && gateway.switch_projection().is_some_and(|p|p.role_assignments().is_empty() && p.request_role(literal).is_none())
                    } else {
                        hook.launch_metadata["assignedRole"].as_str()
                        == model.strip_prefix("matou-role/")
                    && gateway
                        .managed_role(model)
                        .is_some_and(|(provider, actual)| {
                            hook.launch_metadata["providerConfigId"] == provider
                                && hook.launch_metadata["model"] == actual
                        })
                    };
                if !valid {
                    hook.permission_identity_error = Some("Claude route readback mismatch".into());
                    return;
                }
                observation = hook.claude_pending_start.take().unwrap();
            }
        }
        if (observation.event == "PostModelSwitch"
            || (observation.statusline && hook.profile == LaunchProfile::ClaudeCode))
            && shell.provider_startup_pending
        {
            if hook.pending_startup_observations.len() < HOOK_QUEUE_CAPACITY {
                hook.pending_startup_observations
                    .push((scope, observation, received_at));
            }
            return;
        }
        if observation.statusline || observation.event == "PostModelSwitch" {
            // Claude Code 2.1.x frequently emits its initial statusLine ~200ms
            // before SessionStart on normal startup/cold resume. Keep the latest
            // main-session statusLine so SessionStart can immediately replay it
            // instead of leaving the card stuck in "starting" without picker state.
            if observation.statusline
                && hook.profile == LaunchProfile::ClaudeCode
                && !shell.provider_startup_pending
                && hook.last_observation.is_none()
                && !hook.claude_switch
                && scope
                    .expected_id
                    .as_ref()
                    .is_none_or(|expected| observation.identity.as_ref() == Some(expected))
                && observation.hud_payload.as_ref().is_some_and(|payload| {
                    payload["isSidechain"] != true
                        && payload["is_sidechain"] != true
                        && !payload["agent_id"].is_string()
                        && !payload["agent_transcript_path"].is_string()
                })
            {
                hook.claude_early_status = Some((scope, observation, received_at));
                return;
            }
            if !shell.provider_startup_pending
                && hook
                    .last_observation
                    .as_ref()
                    .and_then(|last| last.identity.as_ref())
                    .is_some_and(|identity| observation.identity.as_ref() == Some(identity))
                && let Some(mut payload) = observation.hud_payload.take()
            {
                let identity = observation.identity.as_deref().unwrap_or_default().trim();
                if observation.statusline
                    && hook.profile == LaunchProfile::ClaudeCode
                    && hook.main_claude_model_payload(identity, &payload)
                {
                    hook.claude_empty_status = claude_empty_status(&payload);
                    hook.claude_priced = claude_status_usage(&payload);
                }
                let main_payload = hook.profile == LaunchProfile::ClaudeCode
                    && hook.main_claude_model_payload(identity, &payload);
                let previous_selector = hook
                    .claude_model_statusline
                    .as_ref()
                    .map(|(selector, _)| selector.clone());
                if main_payload && observation.event == "PostModelSwitch"
                    && hook.last_submission.is_none_or(|at| at <= received_at)
                    && hook.pending_claude_input.take().is_some()
                {
                    self.context_cards_changed = true;
                }
                let previous_level = hook.claude_native_effort.clone();
                let save_selection = main_payload
                    && hook.observe_claude_model(&observation, &payload, shell.gateway.as_ref());
                // A role and its effort can change in the same native picker.
                // Ignore stale status lines for the old role and the initial
                // CLI default, which can differ from the stored card choice.
                if main_payload && observation.statusline
                    && let (Some(old), Some(level)) = (&previous_level, &hook.claude_native_effort)
                    && old != level
                    && let Some((selector, _)) = hook.claude_model_statusline.as_ref()
                    && observation.model.as_deref() == Some(selector)
                    && let Some(gateway) = &shell.gateway
                    && let Err(e) = Self::record_native_role_effort(
                        &self.connection, &scope.session_id, gateway, selector, level)
                {
                    diagnostic(events, &scope.session_id, format!("save Claude effort: {e:#}"));
                }
                let ready = main_payload && observation.statusline && hook.claude_model_statusline.is_some()
                    && hook.last_submission.is_none() && hook.last_observation.as_ref().is_some_and(|o|o.event=="SessionStart");
                if main_payload && let Some(gateway)=&shell.gateway
                    && (observation.event=="PostModelSwitch" || (previous_selector.is_some() && previous_selector.as_ref()!=hook.claude_model_statusline.as_ref().map(|v|&v.0))) {
                    gateway.reset_direct();
                    hook.hot_override = None;
                    if let Some((selector, _)) = &hook.claude_model_statusline
                        && let Some(level) = &hook.claude_native_effort
                        && gateway.switch_projection().is_some_and(|p|p.role_assignments().is_empty()
                            && p.request_role(selector).is_none() && p.source.as_ref().is_some_and(|source|source.subscription.is_none() && source.official_oauth.is_none()))
                    {
                        gateway.set_direct_effort(selector, Some(level.clone()));
                        if let Some(selected) = &mut hook.pending_claude_model {
                            selected.set_direct_effort(level);
                        }
                    }
                }
                if observation.statusline {
                    if let Some(data) = payload.as_object_mut() {
                        data.remove("hook_event_name");
                        data.remove("hookEventName");
                    }
                    hook.remember_claude_transcript(&payload);
                    hook.hud.ingest_provider(&payload, now() as f64);
                    hook.sync_gateway_context();
                } else if main_payload
                    && previous_selector
                        != hook
                            .claude_model_statusline
                            .as_ref()
                            .map(|(selector, _)| selector.clone())
                {
                    // PostModelSwitch carries no status line. Apply its model
                    // to the HUD immediately instead of waiting for the next
                    // status line, which may not arrive while the card is idle.
                    if let Some(model) = observation.model.as_deref() {
                        hook.hud
                            .ingest_provider(&json!({"model":{"id":model}}), now() as f64);
                        hook.sync_gateway_context();
                    }
                }
                if save_selection && let Some(selected) = hook.pending_claude_model.as_ref() {
                    let id = (self.next_id)();
                    match sessions::record_claude_model_selection(
                        &mut self.connection,
                        &command(id.clone(), "provider-hook.model-selection", id),
                        &sessions::ClaudeModelUpdate {
                            session_id: &scope.session_id,
                            run_id: &scope.run_id,
                            generation: &scope.generation,
                            provider_session_id: identity,
                            selected,
                        },
                        now(),
                    ) {
                        Ok(commit) => {
                            hook.pending_claude_model = None;
                            if let Some(commit) = commit {
                                events.push(OwnerEvent::Domain(commit));
                            }
                        }
                        Err(error) => diagnostic(events, &scope.session_id, format!("{error:#}")),
                    }
                }
                if ready && let Err(error)=self.set_work_status(&scope.session_id,events,|status| (status=="starting").then_some("idle")) {
                    diagnostic(events,&scope.session_id,format!("Claude readiness: {error:#}"));
                }
            }
            return;
        }
        if observation.event == "SessionEnd" {
            if hook
                .last_observation
                .as_ref()
                .is_none_or(|last| last.identity == observation.identity)
            {
                hook.context_session_ended = true;
                hook.context_guard.set_active_tool(false);
            }
            return;
        }
        if observation.event == "unknown" {
            return;
        }
        let initial_confirm = hook.last_observation.is_none();
        if initial_confirm
            && let (Some(expected), Some(identity)) = (&scope.expected_id, &observation.identity)
            && expected != identity
            && let Some(binding_id) = hook
                .resume
                .as_ref()
                .and_then(|resume| resume.binding_id.clone())
        {
            self.park_provider_run(
                &scope.session_id,
                &scope.run_id,
                &binding_id,
                IDENTITY_MISMATCH,
                events,
            );
            return;
        }
        let safe = |value: Option<String>| {
            value.filter(|value| safe_hook_text(value, &hook.secrets).is_some())
        };
        if !initial_confirm
            && scope.expected_id.is_some()
            && observation
                .identity
                .as_deref()
                .is_some_and(|identity| safe_hook_text(identity, &hook.secrets).is_none())
        {
            reject_identity(events, &scope, "unexpected-child-identity");
            return;
        }
        observation.identity = safe(observation.identity);
        let Some(identity) = observation.identity.as_deref() else {
            if !hook.reported_missing {
                hook.reported_missing = true;
                reject_identity(events, &scope, "missing-identity");
            }
            return;
        };
        let first_fresh_identity = initial_confirm
            && hook
                .resume
                .as_ref()
                .is_some_and(ResumeMonitor::fresh_permission);
        if shell.provider_startup_pending
            && (first_fresh_identity
                || !hook
                    .resume
                    .as_ref()
                    .is_some_and(ResumeMonitor::tracks_restore))
        {
            // A newly launched child can send a hook and then immediately exit.
            hook.pending_startup_observations
                .push((scope, observation, received_at));
            return;
        }
        if first_fresh_identity {
            if shell.worker.is_finished() {
                return;
            }
            let known = self.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM provider_bindings
                 WHERE session_id = ? AND provider = 'claude-code' AND provider_session_id = ?)",
                params![scope.session_id, identity.trim()],
                |row| row.get::<_, bool>(0),
            );
            let error = match known {
                Ok(false) => None,
                Ok(true) => Some("Claude Code returned a previous conversation ID for the fresh permission session".into()),
                Err(error) => Some(format!("Could not verify the fresh permission session identity: {error}")),
            };
            if let Some(error) = error {
                hook.permission_identity_error = Some(error);
                hook.deadline = None;
                return;
            }
        }
        let is_fork_source = scope
            .fork_source_id
            .as_deref()
            .is_some_and(|source| source.trim() == identity.trim());
        if initial_confirm && is_fork_source {
            self.park_fork_run(
                &scope.session_id,
                &scope.run_id,
                FORK_SOURCE_IDENTITY,
                events,
            );
            return;
        }
        let current_id = hook
            .last_observation
            .as_ref()
            .and_then(|last| last.identity.as_deref());
        let mut continuation = None;
        if let Some(current_id) = current_id.filter(|current| {
            if scope.fork_source_id.is_some() {
                current.trim() != identity.trim()
            } else {
                *current != identity
            }
        }) {
            let retired = hook.claude_continuation_sources.contains(identity.trim());
            if !is_fork_source
                && !retired
                && let Some(root) = hook.claude_projects.as_deref()
                && let Some(verified) = provider_catalog::verify_claude_continuation(
                    root,
                    Path::new(&shell.cwd),
                    current_id.trim(),
                    identity,
                    hook.claude_transcript.as_deref(),
                )
                && claude_continuation_payload_matches(observation.hud_payload.as_ref(), &verified)
            {
                continuation = Some((current_id.trim(), verified));
            } else if scope.expected_id.is_some() {
                reject_identity(events, &scope, "unexpected-child-identity");
                return;
            } else if scope.fork_source_id.is_some() {
                reject_identity(events, &scope, "fork-identity-changed");
                return;
            } else if retired {
                reject_identity(events, &scope, "unexpected-child-identity");
                return;
            }
        }
        // Keep transient gateway selectors out of the restored model metadata.
        observation.model =
            safe(observation.model).filter(|model| !is_claude_gateway_selector(model));
        observation.permission_mode = if first_fresh_identity {
            hook.launch_metadata["permissionMode"]
                .as_str()
                .map(str::to_owned)
        } else {
            safe(observation.permission_mode).map(|mode| {
                if mode == "default" && hook.launch_metadata["permissionMode"] == "manual" {
                    "manual".into()
                } else {
                    mode
                }
            })
        };
        observation.cwd = safe(observation.cwd)
            .filter(|cwd| Path::new(cwd).is_absolute() && Path::new(cwd).is_dir());
        let hook_event = observation.event;
        let hud_payload = observation.hud_payload.take();
        // Hook status is independent of whether the identity metadata changed.
        let notification = observation.notification.take();
        let continued = continuation.is_some();
        // A fresh card can still confirm a new identity after /clear.
        let confirms = !continued && (initial_confirm || current_id != Some(identity));
        if hook.last_observation.as_ref() != Some(&observation) {
            let hot_model = hook.hot_override.as_ref().map(|o| o.model.clone());
            let mut observed: serde_json::Map<String, Value> = [
                ("model", hot_model.as_ref().or(observation.model.as_ref())),
                ("permissionMode", observation.permission_mode.as_ref()),
                ("cwd", observation.cwd.as_ref()),
            ]
            .into_iter()
            .filter_map(|(key, value)| value.map(|value| (key.to_owned(), json!(value))))
            .collect();
            if hook.hot_override.is_some() && hook.launch_metadata["effort"].is_string() {
                observed.insert("effort".into(), hook.launch_metadata["effort"].clone());
            }
            let id = (self.next_id)();
            let command = command(
                format!("provider-hook-{}-{id}", scope.run_id),
                "provider-hook.identity",
                id.clone(),
            );
            let commit = if let Some((source, _)) = &continuation {
                sessions::record_claude_continuation(
                    &mut self.connection,
                    &command,
                    &sessions::ClaudeContinuation {
                        session_id: &scope.session_id,
                        source_provider_session_id: source,
                        target_provider_session_id: identity,
                        new_binding_id: &id,
                    },
                    &sessions::ClaudeContinuationObservation {
                        run_id: &scope.run_id,
                        generation: &scope.generation,
                        event_name: observation.event,
                        metadata: &observed,
                    },
                    now(),
                )
            } else {
                let record_identity = if initial_confirm && hook.claude_catalog_load {
                    sessions::record_claude_catalog_identity
                } else {
                    sessions::record_claude_identity
                };
                record_identity(
                    &mut self.connection,
                    &command,
                    &sessions::ClaudeIdentity {
                        binding_id: &id,
                        session_id: &scope.session_id,
                        run_id: &scope.run_id,
                        generation: &scope.generation,
                        provider_session_id: identity,
                        expected_id: scope
                            .expected_id
                            .as_deref()
                            .map(|expected| current_id.unwrap_or(expected)),
                        launch_metadata: &hook.launch_metadata,
                        observed_metadata: &Value::Object(observed),
                        event_name: observation.event,
                        first_for_run: confirms,
                    },
                    now(),
                )
            };
            let commit = match commit {
                Ok(commit) => commit,
                Err(error) => {
                    if first_fresh_identity {
                        hook.permission_identity_error = Some(format!(
                            "Could not record the fresh permission session identity: {error:#}"
                        ));
                        hook.deadline = None;
                    } else if scope.fork_source_id.is_some() && hook.last_observation.is_none() {
                        self.park_fork_run(
                            &scope.session_id,
                            &scope.run_id,
                            &format!("Could not record the fork identity: {error:#}"),
                            events,
                        );
                    } else {
                        reject_identity(events, &scope, "binding-write-failed");
                    }
                    return;
                }
            };
            hook.deadline = None;
            if let Some(resume) = &mut hook.resume {
                resume.stop_trust();
            }
            if let Some((source, verified)) = continuation {
                hook.claude_continuation_sources.insert(source.to_owned());
                if let Some(resume) = &mut hook.resume {
                    resume.expected_id = Some(verified.target_id.clone());
                    if resume.binding_id.is_some() {
                        resume.binding_id = commit.result["bindingId"].as_str().map(str::to_owned);
                    }
                }
                if let Some(gateway) = &shell.gateway {
                    gateway.bind_usage_identity(&verified.target_id);
                }
                hook.claude_transcript = Some(verified.transcript_path);
                hook.claude_transcript_poll = None;
                hook.claude_observed_title = None;
                hook.claude_live = LiveTranscript::default();
                hook.claude_transcript_activity_at_ms = None;
                hook.claude_model_statusline = None;
                hook.context_session_ended = false;
                hook.hud.ingest_live_claude_history(None);
                hook.hud.publish_transcript_context();
                hook.sync_gateway_context();
            }
            hook.last_observation = Some(observation);
            hook.claude_fork_rebuild = None;
            if confirms {
                hook.claude_model_statusline = None;
                hook.claude_has_model_switch_hook = false;
                hook.claude_native_effort = None;
                hook.claude_initial_effort = None;
                hook.pending_claude_model = None;
                if let Some(status) = hook.claude_pending_status.take()
                    && let Some(body) = status.hud_payload.as_ref()
                {
                    hook.claude_empty_status = claude_empty_status(body);
                    hook.claude_priced = claude_status_usage(body);
                    hook.observe_claude_model(&status, body, shell.gateway.as_ref());
                }
                if let Some(gateway) = &shell.gateway
                    && let Some(identity) = hook
                        .last_observation
                        .as_ref()
                        .and_then(|last| last.identity.as_deref())
                {
                    gateway.bind_usage_identity(identity);
                }
                hook.claude_transcript = hook
                    .resume
                    .as_mut()
                    .and_then(|resume| resume.claude_continuation_transcript.take());
                hook.claude_transcript_poll = None;
                hook.claude_observed_title = None;
                hook.claude_live = LiveTranscript::default();
                hook.claude_waiting_since_ms = None;
                hook.claude_transcript_activity_at_ms = None;
                hook.hud.ingest_live_claude_history(None);
                hook.hud.publish_transcript_context();
                let mut payload = commit.result.clone();
                payload["result"] = json!("confirmed");
                events.push(OwnerEvent::ProviderIdentity(payload));
            }
            events.push(OwnerEvent::Domain(commit));
        }
        if let Some(payload) = hud_payload {
            hook.hud.set_resumable(true);
            if !continued {
                hook.remember_claude_transcript(&payload);
            }
            let time = now() as f64;
            if hook.hud.complete_claude_compaction(&payload, time) {
                hook.context_guard.on_compaction();
            }
            hook.observe_rescue_tool(hook_event, &payload, &shell.cwd);
            hook.rescue_ready |= hook_event == "SessionStart";
            if matches!(hook_event, "SessionStart" | "UserPromptSubmit") {
                hook.context_session_ended = false;
            }
            hook.hud.ingest_provider(&payload, time);
            hook.sync_gateway_context();
        }
        // A first-run API-key or folder prompt can consume Enter before the
        // CLI starts its conversation. Only settle that earlier keystroke.
        let local_setup_confirmed = confirms && hook_event == "SessionStart"
            && hook.claude_verified_start.is_some() && scope.expected_id.is_none()
            && scope.fork_source_id.is_none()
            && hook.last_submission.is_some_and(|sent|sent < received_at);
        if local_setup_confirmed && hook.claude_startup {
            // This Enter was consumed by the CLI before SessionStart. Do not
            // retain it as proof that the user already sent a conversation turn.
            hook.last_submission = None;
        }
        let permission_confirmed = confirms
            && hook
                .resume
                .as_ref()
                .is_some_and(|resume| resume.permission_respawn);
        // Worker events and HTTP hooks arrive on separate queues. A queued
        // hook must not overwrite a newer submission already applied above it.
        let after_submission = hook
            .last_submission
            .is_none_or(|submitted| submitted <= received_at);
        let idle_start = hook_event == "SessionStart"
            && confirms
            && hook.last_submission.is_none()
            && hook.claude_waiting_since_ms.is_none();
        let starts_work = matches!(hook_event, "UserPromptSubmit" | "PreToolUse");
        if after_submission && (starts_work || notification.is_some() || hook_event == "SessionStart")
            && hook.pending_claude_input.take().is_some()
        {
            self.context_cards_changed = true;
        }
        if let Some(notification) = notification {
            let update_work_status = !confirms && after_submission;
            if update_work_status {
                // Transcript polling can catch up on old rows after a wait starts.
                // Compare provider message timestamps to the notice's receipt time.
                hook.claude_waiting_since_ms = notification
                    .received_at
                    .duration_since(UNIX_EPOCH)
                    .ok()
                    .filter(|_| notification.kind != NotificationKind::Completed)
                    .map(|at| at.as_millis() as f64);
            }
            let time = now();
            let id = (self.next_id)();
            let commit = sessions::publish_claude_notification(
                &mut self.connection,
                &command(
                    format!("agent-notification-{id}"),
                    "agent.notification.publish",
                    id,
                ),
                &scope.session_id,
                &scope.run_id,
                &scope.generation,
                notification.payload(),
                time,
            );
            match commit {
                Ok(commit) if !commit.replayed && commit.first_event_sequence.is_some() => {
                    events.push(OwnerEvent::Domain(commit));
                }
                Ok(_) => {}
                Err(error) => diagnostic(
                    events,
                    &scope.session_id,
                    format!("persist provider hook notification: {error:#}"),
                ),
            }
            if update_work_status
                && let Err(error) = self.set_work_status(&scope.session_id, events, |current| {
                    Some(notification.kind.work_status(current))
                })
            {
                diagnostic(
                    events,
                    &scope.session_id,
                    format!("persist provider hook work status: {error:#}"),
                );
            }
        } else if after_submission
            && !permission_confirmed
            && matches!(
                hook_event,
                "UserPromptSubmit" | "PreToolUse" | "PostToolUse" | "PostToolUseFailure"
            )
        {
            if starts_work {
                if let Err(error) = self.set_work_status(&scope.session_id, events, |current| {
                    (matches!(current, "idle" | "needs-input" | "starting") ||
                        (current == "error" && hook_event == "UserPromptSubmit")).then_some("running")
                }) {
                    diagnostic(events, &scope.session_id, format!("record Claude turn: {error:#}"));
                }
            } else {
                self.recover_claude_work(&scope.session_id, events);
            }
        }
        if continued || confirms || matches!(hook_event, "UserPromptSubmit" | "Stop") {
            self.observe_claude_transcript(&scope.session_id, events);
        }
        if (permission_confirmed || local_setup_confirmed || idle_start)
            && let Err(error) = self.set_work_status(&scope.session_id, events, |current| {
                (permission_confirmed || matches!(current, "starting" | "running"))
                    .then_some("idle")
            })
        {
            diagnostic(
                events,
                &scope.session_id,
                format!("persist permission respawn work status: {error:#}"),
            );
        }
        if confirms && hook_event == "SessionStart" {
            let early = self
                .shells
                .get_mut(&scope.session_id)
                .and_then(|shell| shell.hook.as_mut())
                .and_then(|hook| {
                    let confirmed_id = hook.last_observation.as_ref()?.identity.as_deref()?;
                    let pending = hook.claude_early_status.take()?;
                    (pending.0.run_id == scope.run_id
                        && pending.1.identity.as_deref() == Some(confirmed_id))
                    .then_some(pending)
                });
            if let Some((status_scope, status_obs, status_at)) = early {
                self.apply_hook_at(status_scope, status_obs, status_at, events);
            }
        }
    }

    fn recover_claude_work(&mut self, session_id: &str, events: &mut Vec<OwnerEvent>) {
        match self.set_work_status(session_id, events, |current| {
            (current == "needs-input").then_some("running")
        }) {
            Ok(()) => {
                if let Some(hook) = self
                    .shells
                    .get_mut(session_id)
                    .and_then(|s| s.hook.as_mut())
                {
                    hook.claude_waiting_since_ms = None;
                }
            }
            Err(error) => diagnostic(
                events,
                session_id,
                format!("persist resumed provider work status: {error:#}"),
            ),
        }
    }

    fn fail_codex_fork_run(
        &mut self,
        id: &str,
        key: &str,
        authority: &CodexForkAuthority,
        error: &str,
        events: &mut Vec<OwnerEvent>,
    ) {
        if let Some(intent) = self.codex_forks.get_mut(key) {
            let _ = intent.fail(authority, &anyhow::anyhow!("{error}"), |_| Ok(()));
        }
        self.park_fork_run(id, &authority.run_id.to_string(), error, events);
    }

    fn apply_codex_hook(
        &mut self,
        scope: Scope,
        mut observation: Observation,
        received_at: Instant,
        events: &mut Vec<OwnerEvent>,
    ) {
        let shell = self
            .shells
            .get_mut(&scope.session_id)
            .expect("admitted run");
        let hook = shell.hook.as_mut().expect("admitted hook");
        if observation.event == "unknown" || observation.codex.is_none() {
            return;
        }
        if shell.provider_startup_pending {
            // Keep the same early-exit fence as a Shell-to-Claude promotion.
            if hook.pending_startup_observations.len() < HOOK_QUEUE_CAPACITY {
                hook.pending_startup_observations
                    .push((scope, observation, received_at));
            }
            return;
        }
        let Some(identity) = observation
            .identity
            .as_deref()
            .and_then(|identity| uuid::Uuid::parse_str(identity.trim()).ok())
        else {
            return;
        };
        let identity_text = identity.to_string();
        let codex = hook.codex.as_mut().expect("Codex run");
        let payload = observation.codex.take().expect("Codex payload");
        if let Some(confirmed) = &hook.last_observation {
            if confirmed.identity.as_deref() != Some(identity_text.as_str())
                || !codex.admits_hook(&payload, identity)
            {
                return;
            }
            let raw = observation.hud_payload.take();
            let Some(effect) = codex.apply_admitted(observation.event, payload, &shell.cwd) else {
                return;
            };
            if !hook.codex_fork_ready
                && effect.error.is_none()
                && matches!(observation.event, "UserPromptSubmit" | "Stop")
            {
                let id = (self.next_id)();
                match sessions::record_codex_fork_readiness(
                    &mut self.connection,
                    &command(id.clone(), "provider-hook.codex-fork-readiness", id.clone()),
                    &sessions::ProviderIdentity {
                        binding_id: &id,
                        session_id: &scope.session_id,
                        run_id: &scope.run_id,
                        generation: &scope.generation,
                        provider_session_id: &identity_text,
                        expected_id: Some(&identity_text),
                        launch_metadata: &Value::Null,
                        observed_metadata: &Value::Null,
                        event_name: observation.event,
                        first_for_run: false,
                    },
                    now(),
                ) {
                    Ok(commit) => {
                        hook.codex_fork_ready = commit.result["metadata"]["canFork"] == true;
                        events.push(OwnerEvent::Domain(commit));
                    }
                    Err(error) => diagnostic(
                        events,
                        &scope.session_id,
                        format!("Record Codex Fork readiness: {error:#}"),
                    ),
                }
            }
            hook.context_session_ended |= observation.event == "SessionEnd";
            if let Some(raw) = raw {
                let time = now() as f64;
                hook.observe_rescue_tool(observation.event, &raw, &shell.cwd);
                hook.hud.ingest_provider(&raw, time);
            }
            let notification = observation.notification.map(|notice| notice.payload());
            self.apply_codex_effect(
                &scope.session_id,
                &scope.run_id,
                effect,
                notification,
                events,
            );
            return;
        }
        if observation.event != "SessionStart" || shell.worker.is_finished() {
            return;
        }
        let Ok(rollout) = codex.start_rollout(&payload, identity, hook.codex_resume.is_some())
        else {
            return;
        };
        if let Some((key, authority)) = hook.fork.clone() {
            let Some(rollout) = rollout else {
                return;
            };
            let Some(intent) = self.codex_forks.get_mut(&key) else {
                return;
            };
            let cwd = observation
                .cwd
                .as_deref()
                .map(Path::new)
                .unwrap_or_else(|| Path::new(""));
            let header = codex_fork_header(&rollout.1);
            if let Some(header) = &header {
                if hook.codex_handoff.is_some()
                    && let Some(parent) = header["forked_from_id"].as_str()
                    && !canvas::native_codex_fork(&self.connection, &scope.session_id)
                        .ok()
                        .flatten()
                        .is_some_and(|fork| fork.source_provider_session_id.eq_ignore_ascii_case(parent))
                {
                    self.fail_codex_fork_run(
                        &scope.session_id,
                        &key,
                        &authority,
                        "Codex Fork rollout does not match the handoff source",
                        events,
                    );
                    return;
                }
                let candidate = CodexForkCandidate {
                    provider_session_id: header["id"].as_str().unwrap_or_default(),
                    forked_from_id: header["forked_from_id"].as_str().unwrap_or_default(),
                    cwd: Path::new(header["cwd"].as_str().unwrap_or_default()),
                    created_at_ms: header["created_at_ms"].as_u64().unwrap_or_default(),
                };
                intent.discover_candidate(&authority, &[candidate]);
            }
            let id = (self.next_id)();
            let mut commit = None;
            let result = intent.observe_hook(
                &authority,
                CodexForkHook {
                    event_name: observation.event,
                    provider_session_id: &identity_text,
                    cwd,
                },
                |binding, authority| {
                    let token = authority.lease.token.to_string();
                    let lease = native_fork_lease(&authority.lease, &token, &scope.generation)?;
                    let mut metadata = json!({
                        "providerConfigId": binding.provider_config_id, "model": binding.model,
                        "reasoningEffort": binding.reasoning_effort, "permissionMode": binding.permission_mode, "cwd": binding.cwd,
                    });
                    if hook.launch_metadata["providerSource"].is_string() {
                        metadata.as_object_mut().unwrap().extend(hook.launch_metadata.as_object().unwrap().clone());
                    }
                    commit = Some(sessions::record_codex_fork_identity(
                        &mut self.connection,
                        &command(id.clone(), "provider-hook.codex-fork", id.clone()),
                        &sessions::ProviderIdentity {
                            binding_id: &id,
                            session_id: &scope.session_id,
                            run_id: &scope.run_id,
                            generation: &scope.generation,
                            provider_session_id: &identity_text,
                            expected_id: None,
                            launch_metadata: &metadata,
                            observed_metadata: &Value::Null,
                            event_name: observation.event,
                            first_for_run: true,
                        },
                        &lease,
                        now(),
                    )?);
                    Ok(())
                },
                |_| Ok(()),
            );
            match result {
                Ok(Some(_)) => {
                    let commit = commit.expect("Codex Fork committed its identity");
                    let mut confirmed = commit.result.clone();
                    confirmed["result"] = json!("confirmed");
                    codex.confirm(Some(rollout), identity_text.clone());
                    hook.deadline = None;
                    hook.fork = None;
                    if let Some(startup) = &mut hook.codex_handoff {
                        *startup = CodexHandoffStartup { confirmed: true, ..Default::default() };
                        hook.rescue_ready = shell.emitted_output
                            && !shell.provider_startup_pending
                            && !shell.worker.is_finished();
                    }
                    observation.identity = Some(identity_text);
                    if let Some(raw) = observation.hud_payload.take() {
                        hook.hud.ingest_provider(&raw, now() as f64);
                    }
                    hook.hud.set_resumable(true);
                    hook.last_observation = Some(observation);
                    events.push(OwnerEvent::ProviderIdentity(confirmed));
                    events.push(OwnerEvent::Domain(commit));
                }
                Ok(None) => {}
                Err(error) => self.fail_codex_fork_run(
                    &scope.session_id,
                    &key,
                    &authority,
                    &format!("{error:#}"),
                    events,
                ),
            }
            return;
        }
        if let Some(resume) = &hook.codex_resume
            && resume.identity != identity
        {
            let binding_id = resume.binding_id.clone();
            reject_identity(events, &scope, "identity-mismatch");
            self.park_codex_run(
                &scope.session_id,
                &scope.run_id,
                &binding_id,
                codex_resume::identity_mismatch(),
                events,
            );
            return;
        }
        let expected = hook
            .codex_resume
            .as_ref()
            .map(|resume| resume.provider_session_id.as_str());
        let mut observed = if let Some(hot) = &hook.hot_override {
            json!({"model": hot.model})
        } else {
            observation
                .model
                .as_deref()
                .and_then(|model| safe_hook_text(model, &hook.secrets))
                .map_or_else(|| json!({}), |model| json!({"model": model}))
        };
        // Launch metadata only fills missing fields on resume. Once the title and
        // rollout confirm the switch, commit the new primary as an observation
        // so cold resume cannot combine a new model with the previous budget.
        if expected.is_some()
            && hook.launch_metadata["providerSource"] == crate::codex_launch::NATIVE
            && observed["model"].is_null()
            && hook.launch_metadata["model"].as_str().is_some_and(|m| !m.is_empty())
        {
            observed["model"] = hook.launch_metadata["model"].clone();
        }
        if expected.is_some()
            && hook.launch_metadata["providerSource"].is_string()
            && observed["model"].is_string()
            && observed["model"] == hook.launch_metadata["model"]
        {
            for key in [
                "providerSource",
                "providerConfigId",
                "agentEndpointHash",
                "agentViaChat",
                "agentEffort",
                "agentContextWindow",
                "reasoningEffort",
            ] {
                observed[key] = hook.launch_metadata[key].clone();
            }
        }
        let id = (self.next_id)();
        let commit = sessions::record_codex_identity(
            &mut self.connection,
            &command(
                format!("provider-hook-{}-{id}", scope.run_id),
                "provider-hook.identity",
                id.clone(),
            ),
            &sessions::ProviderIdentity {
                binding_id: &id,
                session_id: &scope.session_id,
                run_id: &scope.run_id,
                generation: &scope.generation,
                provider_session_id: expected.unwrap_or(&identity_text),
                expected_id: expected,
                launch_metadata: &hook.launch_metadata,
                observed_metadata: &observed,
                event_name: observation.event,
                first_for_run: true,
            },
            now(),
        );
        let Ok(commit) = commit else {
            events.push(OwnerEvent::ProviderIdentity(json!({
                "result": "rejected", "sessionId": scope.session_id, "runId": scope.run_id,
                "provider": "codex", "reason": "binding-write-failed",
            })));
            return;
        };
        if let Some(raw) = observation.hud_payload.take() {
            hook.hud.ingest_provider(&raw, now() as f64);
        }
        hook.hud.set_resumable(true);
        hook.codex_fork_ready = commit.result["metadata"]["canFork"] == true;
        codex.confirm(rollout, expected.unwrap_or(&identity_text).to_owned());
        hook.rescue_ready = true;
        hook.deadline = None;
        hook.codex_resume = None;
        observation.identity = Some(identity_text);
        hook.last_observation = Some(observation);
        let mut confirmed = commit.result.clone();
        confirmed["result"] = json!("confirmed");
        events.push(OwnerEvent::ProviderIdentity(confirmed));
        events.push(OwnerEvent::Domain(commit));
    }

    pub(crate) fn codex_hud(&self, session_id: &str) -> Option<Value> {
        let shell = self.shells.get(session_id)?;
        if shell.ended || shell.retiring || shell.worker.is_finished() {
            return None;
        }
        let hook = shell.hook.as_ref()?;
        hook.codex_footer()
    }

    pub(crate) fn poll_codex_hud(&mut self) -> bool {
        if self.closing {
            return false;
        }
        if let Some(reply) = self.codex_hud.poll() {
            if let Some(codex) = self
                .conversation_cards
                .get_mut(&reply.session)
                .filter(|card| card.conversation_run_id.as_ref() == Some(&reply.run))
                .and_then(|card| card.hud.as_mut()?.codex.as_mut())
            {
                codex.accept_hud(reply);
            } else if let Some(shell) = self.shells.get_mut(&reply.session).filter(|shell| {
                !shell.ended && !shell.retiring && shell.run_id == reply.run && !shell.worker.is_finished()
            })
                && let Some(hook) = shell.hook.as_mut()
                && let Some(codex) = hook.codex.as_mut()
            {
                let session = reply.session.clone();
                let interrupted = codex.take_interruption(&reply);
                if let Some((thread,model,level,at)) = reply.last_selection()
                    && let Some(live) = &mut hook.codex_model
                    && live.current(thread,at) && !shell.provider_startup_pending
                    && hook.codex_resume.is_none() && hook.fork.is_none()
                    && hook.launch_metadata["agentCodexStable"] == true
                    && hook.last_observation.as_ref().and_then(|o|o.identity.as_deref())==Some(thread)
                    && safe_hook_text(model,&hook.secrets)==Some(model)
                {
                    let scope=Scope {session_id:session.clone(),run_id:reply.run.clone(),generation:self.generation.clone(),
                        profile:LaunchProfile::Codex,expected_id:Some(thread.to_owned()),fork_source_id:None};
                    live.outside=None;
                    if shell.codex_router.is_none() {
                        match native_selection::save(&mut self.connection,&scope,&hook.model_root,
                            &mut hook.launch_metadata,"codex",thread,model,level,(self.next_id)()) {
                            Ok(Some(commit))=>self.pending.push(OwnerEvent::Domain(commit)),
                            Ok(None)=>{},
                            Err(_) => live.outside=Some((model.into(),level.map(str::to_owned))),
                        }
                    }
                }
                if let Some((_, model, level, _)) = reply.last_selection()
                    && let Some(ov) = &hook.official_codex_override
                    && ov.model == model
                    && ov.effort.as_deref() == level
                {
                    hook.official_codex_override = None;
                }
                codex.accept_hud(reply);
                if interrupted {
                    let mut events=vec![];
                    if let Err(e)=self.set_work_status(&session,&mut events,|s|
                        matches!(s,"needs-input"|"running"|"interrupted").then_some("idle")){
                        diagnostic(&mut events,&session,format!("finish cancelled approval: {e:#}"));
                    }
                    self.pending.extend(events);
                }
            }
        }
        let now = Instant::now();
        let mut changed = false;
        let mut next = None;
        for (session, shell) in &mut self.shells {
            if shell.ended || shell.retiring || shell.worker.is_finished() {
                continue;
            }
            if let Some(hook) = &mut shell.hook
                && let Some(codex) = &mut hook.codex
            {
                if codex.take_completed_compaction() {
                    hook.context_guard.on_compaction();
                }
                if codex.take_hud_change() {
                    let projection = codex.hud_projection(|_| true);
                    hook.codex_context_percent = projection["contextPercent"].as_f64();
                    let tool = |value: &Value| {
                        Some(RunningTool {
                            name: value["name"].as_str()?.to_owned(),
                            target: value["target"].as_str().map(str::to_owned),
                        })
                    };
                    hook.codex_context_tools = projection["runningTools"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(tool)
                        .collect();
                    let last = &projection["lastTool"];
                    hook.codex_context_last_tool = tool(last).and_then(|tool| {
                        let status = match last["status"].as_str()? {
                            "completed" => ToolStatus::Completed,
                            "error" => ToolStatus::Error,
                            "running" => ToolStatus::Running,
                            _ => return None,
                        };
                        Some(ToolActivity { tool, status })
                    });
                    changed = true;
                }
                if self.codex_hud.idle()
                    && let Some(due) = codex.hud_due().filter(|due| *due <= now)
                    && next
                        .as_ref()
                        .is_none_or(|(earliest, _, _, _)| due < *earliest)
                {
                    next = Some((due, session, &shell.run_id, codex));
                }
            }
        }
        if self.codex_hud.idle() {
            for (session, card) in &mut self.conversation_cards {
                if let Some(run) = card.conversation_run_id.as_ref()
                    && let Some(codex) = card.hud.as_mut().and_then(|hud| hud.codex.as_mut())
                    && let Some(due) = codex.hud_due().filter(|due| *due <= now)
                    && next.as_ref().is_none_or(|(earliest, _, _, _)| due < *earliest)
                {
                    next = Some((due, session, run, codex));
                }
            }
        }
        if let Some((_, session, run, codex)) = next
            && let Some(request) = codex.read_hud(session.clone(), run.clone())
            && let Some(reply) = self.codex_hud.submit(request)
        {
            codex.accept_hud(reply);
        }
        changed
    }

    fn poll_codex_titles(&mut self, events: &mut Vec<OwnerEvent>) {
        if self.closing {
            return;
        }
        if let Some(observation) = self.codex_titles.poll()
            && let Some(shell) = self.shells.get_mut(&observation.session).filter(|shell| {
                !shell.ended
                    && !shell.retiring
                    && shell.run_id == observation.run
                    && !shell.worker.is_finished()
            })
            && let Some(hook) = shell.hook.as_mut()
            && let Some(watch) = hook
                .codex
                .as_mut()
                .and_then(|codex| codex.title.as_mut())
                .filter(|watch| watch.identity == observation.identity)
            && let Some(title) = watch.accept(observation.read)
            && let Some(title) = safe_hook_text(&title, &hook.secrets)
        {
            let id = (self.next_id)();
            match sessions::observe_codex_title(
                &mut self.connection,
                &command(
                    format!("codex-title-{id}"),
                    "session.observe-provider-title",
                    id,
                ),
                &observation.session,
                &observation.run,
                &self.generation,
                &observation.identity,
                title,
                now(),
            ) {
                Ok(Some(commit)) => events.push(OwnerEvent::Domain(commit)),
                Ok(None) => {}
                Err(error) => {
                    watch.retry();
                    diagnostic(
                        events,
                        &observation.session,
                        format!("persist Codex title: {error:#}"),
                    );
                }
            }
        }
        if !self.codex_titles.idle() {
            return;
        }
        let now = Instant::now();
        let next = self
            .shells
            .iter_mut()
            .filter(|(_, shell)| !shell.ended && !shell.retiring && !shell.worker.is_finished())
            .filter_map(|(id, shell)| {
                let watch = shell.hook.as_mut()?.codex.as_mut()?.title.as_mut()?;
                watch.ready(now).then_some((id, &shell.run_id, watch))
            })
            .min_by_key(|(_, _, watch)| watch.due);
        if let Some((id, run, watch)) = next {
            self.codex_titles
                .submit(watch.request(id.clone(), run.clone(), now));
        }
    }

    fn poll_codex_handoff_identities(&mut self, events: &mut Vec<OwnerEvent>) {
        let tick = Instant::now();
        let mut ready = Vec::new();
        for (session_id, shell) in &mut self.shells {
            if shell.ended
                || shell.retiring
                || shell.provider_startup_pending
                || shell.worker.is_finished()
            {
                continue;
            }
            let Some(hook) = &mut shell.hook else {
                continue;
            };
            let Some((key, authority)) = &hook.fork else {
                continue;
            };
            let Some((prefix, next_poll)) = hook
                .codex_handoff
                .as_mut()
                .and_then(|startup| startup.rollout_hint.as_mut())
            else {
                continue;
            };
            if tick < *next_poll {
                continue;
            }
            *next_poll = tick + Duration::from_secs(1);
            let Some(home) = hook.codex.as_ref().and_then(|codex| codex.home()) else {
                continue;
            };
            let Some((identity, path)) = codex_rollout_for_title(home, prefix, false) else {
                continue;
            };
            let Some(header) = std::fs::File::open(&path)
                .ok()
                .and_then(|file| codex_fork_header(&file))
            else {
                continue;
            };
            let Some(cwd) = header["cwd"].as_str() else {
                continue;
            };
            let Some(created_at) = timestamp_ms(&header["timestamp"]) else {
                continue;
            };
            let candidate = CodexForkCandidate {
                provider_session_id: header["id"].as_str().unwrap_or_default(),
                forked_from_id: header["forked_from_id"].as_str().unwrap_or_default(),
                cwd: Path::new(cwd),
                created_at_ms: created_at as u64,
            };
            // The title belongs to this PTY. The active fork lease must also
            // corroborate the child UUID, parent, directory and creation time.
            if self
                .codex_forks
                .get_mut(key)
                .and_then(|intent| intent.discover_candidate(authority, &[candidate]))
                != Some(identity)
            {
                continue;
            }
            let scope = Scope {
                profile: LaunchProfile::Codex,
                session_id: session_id.clone(),
                run_id: shell.run_id.clone(),
                generation: self.generation.clone(),
                expected_id: None,
                fork_source_id: None,
            };
            let payload = json!({"transcript_path": path});
            // This is the same start confirmation the hook would provide.
            // Codex may defer that hook until the first prompt is submitted.
            let observation = Observation {
                event: "SessionStart",
                identity: Some(identity.to_string()),
                model: None,
                permission_mode: None,
                cwd: Some(cwd.to_owned()),
                notification: None,
                codex: Some(codex_events::Hook::parse(
                    payload.as_object().unwrap(),
                    "SessionStart",
                )),
                hud_payload: None,
                statusline: false,
            };
            ready.push((scope, observation));
        }
        for (scope, observation) in ready {
            self.apply_hook_at(scope, observation, tick, events);
        }
    }

    pub(crate) fn set_session_title(
        &mut self,
        session_id: &str,
        title: Option<&str>,
    ) -> Result<Option<DomainCommit>> {
        let id = (self.next_id)();
        let time = now();
        if let Some(title) = title {
            sessions::rename_session(
                &mut self.connection,
                &command(format!("rename-card-{id}"), "hierarchy.rename-session", id),
                session_id,
                title,
                time,
                time,
            )
            .map(Some)
        } else {
            sessions::restore_codex_title(
                &mut self.connection,
                &command(
                    format!("restore-card-title-{id}"),
                    "hierarchy.restore-session-auto-title",
                    id,
                ),
                session_id,
                time,
            )
        }
    }

    fn apply_codex_effect(
        &mut self,
        session_id: &str,
        run_id: &str,
        effect: codex_events::Effect,
        hook_notification: Option<Value>,
        events: &mut Vec<OwnerEvent>,
    ) {
        if let Err(error) = self.set_work_status(session_id, events, |_| Some(effect.status)) {
            diagnostic(
                events,
                session_id,
                format!("persist Codex work status: {error:#}"),
            );
            return;
        }
        let notification = effect
            .error
            .or_else(|| hook_notification.filter(|_| effect.notify));
        if let Some(mut notification) = notification {
            let secrets = &self.shells[session_id]
                .hook
                .as_ref()
                .expect("Codex hook")
                .secrets;
            for field in ["body", "subtitle", "replacementKey"] {
                if let Some(value) = notification[field].as_str()
                    && safe_hook_text(value, secrets).is_none()
                {
                    notification[field] = json!("[redacted]");
                }
            }
            let id = (self.next_id)();
            let commit = sessions::publish_provider_notification(
                &mut self.connection,
                &command(
                    format!("agent-notification-{id}"),
                    "agent.notification.publish",
                    id,
                ),
                session_id,
                run_id,
                &self.generation,
                "codex",
                notification,
                now(),
            );
            match commit {
                Ok(commit) if !commit.replayed && commit.first_event_sequence.is_some() => {
                    events.push(OwnerEvent::Domain(commit));
                }
                Ok(_) => {}
                Err(error) => diagnostic(
                    events,
                    session_id,
                    format!("persist Codex notification: {error:#}"),
                ),
            }
        }
    }

    fn park_provider_run(
        &mut self,
        session_id: &str,
        run_id: &str,
        binding_id: &str,
        error: &str,
        events: &mut Vec<OwnerEvent>,
    ) {
        let mut error = self
            .shells
            .get(session_id)
            .filter(|shell| shell.run_id == run_id)
            .and_then(|shell| shell.hook.as_ref())
            .and_then(|hook| hook.resume.as_ref())
            .map_or_else(|| error.to_owned(), |resume| resume.failure_message(error));
        if error == SESSION_NOT_FOUND {
            let rebuild = (|| {
                let Some(hook) = self
                    .shells
                    .get(session_id)
                    .filter(|shell| shell.run_id == run_id && !shell.retiring)
                    .and_then(|shell| shell.hook.as_ref())
                    .filter(|hook| hook.last_observation.is_none())
                else {
                    return Ok(None);
                };
                let Some(rebuild) = &hook.claude_fork_rebuild else {
                    return Ok(None);
                };
                let Some(binding) = self
                    .claude_binding(session_id)?
                    .filter(|binding| binding.id == binding_id && binding.resumable)
                else {
                    return Ok(None);
                };
                let parent = provider_resume::empty_fork_parent(
                    &self.connection,
                    session_id,
                    &binding,
                    &error,
                )?;
                if parent.as_deref() != Some(rebuild.parent.as_str())
                    || rebuild.child != binding.provider_session_id
                {
                    return Ok(None);
                }
                if let Some(blocker) = provider_resume::fork_rebuild_blocker(
                    hook.claude_projects.as_deref(),
                    &rebuild.parent,
                    &rebuild.child,
                ) {
                    error = blocker;
                    return Ok(None);
                }
                self.commit_claude_restore(
                    session_id,
                    ClaudeRestore::Begin(binding_id),
                    Some(run_id),
                    events,
                )?;
                Ok::<_, anyhow::Error>(
                    self.shells
                        .get_mut(session_id)
                        .and_then(|shell| shell.hook.as_mut())
                        .and_then(|hook| hook.claude_fork_rebuild.take()),
                )
            })();
            match rebuild {
                Ok(Some(rebuild)) => {
                    self.retire_sessions(&[session_id.to_owned()]);
                    events.push(OwnerEvent::ReopenProvider {
                        session_id: session_id.to_owned(),
                        rebuild: Some(Box::new(rebuild)),
                    });
                    return;
                }
                Ok(None) => {}
                Err(error) => diagnostic(
                    events,
                    session_id,
                    format!("Prepare Claude fork rebuild: {error:#}"),
                ),
            }
        }
        self.retire_sessions(&[session_id.to_owned()]);
        if let Err(error) = self.commit_claude_restore(
            session_id,
            ClaudeRestore::Fail {
                binding_id,
                error: &error,
            },
            Some(run_id),
            events,
        ) {
            diagnostic(
                events,
                session_id,
                format!("persist provider restore failure: {error:#}"),
            );
        }
    }

    fn park_fork_run(
        &mut self,
        session_id: &str,
        run_id: &str,
        error: &str,
        events: &mut Vec<OwnerEvent>,
    ) {
        self.retire_sessions(&[session_id.to_owned()]);
        if let Err(error) = self.commit_fork_failure(session_id, Some(run_id), error, events) {
            diagnostic(
                events,
                session_id,
                format!("persist fork failure: {error:#}"),
            );
        }
    }

    fn commit_fork_failure(
        &mut self,
        session_id: &str,
        run_id: Option<&str>,
        error: &str,
        events: &mut Vec<OwnerEvent>,
    ) -> Result<bool> {
        let id = (self.next_id)();
        let commit = sessions::fail_claude_fork(
            &mut self.connection,
            &command(id.clone(), "session.fork-failed", id),
            session_id,
            error,
            now(),
        )?;
        if commit.result.is_null() {
            return Ok(false);
        }
        let mut payload = commit.result.clone();
        if let Some(run_id) = run_id {
            payload["runId"] = json!(run_id);
        }
        events.push(OwnerEvent::ProviderIdentity(payload));
        events.push(OwnerEvent::Domain(commit));
        Ok(true)
    }

    fn apply(&mut self, event: WorkerEvent, events: &mut Vec<OwnerEvent>) {
        // A failed run-start transaction has already shut down its unregistered PTY.
        let Some(shell) = self
            .shells
            .get(&event.session_id)
            .filter(|shell| shell.run_id == event.run_id)
        else {
            return;
        };
        if shell.retiring {
            match &event.event {
                SessionEvent::SavedExit { .. } => {}
                SessionEvent::Diagnostic { message } => {
                    diagnostic(events, &event.session_id, message.clone());
                    return;
                }
                _ => return,
            }
        }
        let result = match &event.event {
            SessionEvent::InputSubmitted(submitted_at) => {
                if let Some(terminal) = self.codex_terminals.get(&event.session_id) {
                    if !shell.ended && terminal.owns(&event.session_id, &event.run_id, shell.worker.process_id()) {
                        terminal.submitted(*submitted_at);
                        if let Err(error) = self.sync_managed_work(&event.session_id, events) {
                            diagnostic(events, &event.session_id, format!("persist managed submission: {error:#}"));
                        }
                    }
                    return;
                }
                if shell.ended {
                    return;
                }
                if shell.hook.as_ref().is_some_and(|hook| hook.codex.is_some()) {
                    // Before the first Codex hook, Enter already rules out a pristine card.
                    if let Some(h) = self
                        .shells
                        .get_mut(&event.session_id)
                        .and_then(|s| s.hook.as_mut())
                    {
                        h.last_submission = Some(*submitted_at);
                    }
                    return;
                }
                // Enter also selects menu rows. Managed terminals report
                // actual work through native events. Only rely on this for
                // Antigravity once this terminal has reported its status.
                if shell.ag_guard.as_ref().is_some_and(|g| g.observation().is_some())
                    || shell.hook.as_ref().is_some_and(|hook| hook.dsh.is_some())
                {
                    return;
                }
                let shell = self
                    .shells
                    .get_mut(&event.session_id)
                    .expect("live session");
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                if shell.is_shell {
                    shell.cwd_capture = Some((Instant::now() + Duration::from_millis(180), true));
                }
                if let Some(hook) = &mut shell.hook {
                    if hook.profile == LaunchProfile::ClaudeCode && hook.last_submission.is_none() {
                        // Remember only processes already present when the
                        // first prompt was submitted, e.g. persistent MCP servers.
                        hook.claude_startup_processes =
                            Self::terminal_children(shell.worker.process_id()).unwrap_or_default();
                    }
                    hook.last_submission = Some(*submitted_at);
                    if hook.profile == LaunchProfile::ClaudeCode {
                        let until = *submitted_at + CLAUDE_SUBMISSION_GUARD;
                        hook.pending_claude_input = Some(until);
                        if hook.claude_transcript.is_some() {
                            hook.claude_transcript_poll = Some(Instant::now() + Duration::from_millis(100));
                        }
                        self.next_input_expiry = Some(self.next_input_expiry.map_or(until, |at| at.min(until)));
                        self.context_cards_changed = true;
                        return;
                    }
                    hook.claude_waiting_since_ms = None;
                }
                if let Err(error) =
                    self.set_work_status(&event.session_id, events, |_| Some("running"))
                {
                    diagnostic(
                        events,
                        &event.session_id,
                        format!("persist submitted terminal input: {error:#}"),
                    );
                }
                return;
            }
            SessionEvent::CwdCaptured { run_id, cwd } => {
                if !self.closing
                    && self
                        .shells
                        .get(&event.session_id)
                        .is_some_and(|shell| &shell.run_id == run_id && !shell.ended)
                {
                    if let Err(error) = self.persist_cwd(&event.session_id, cwd, events) {
                        diagnostic(
                            events,
                            &event.session_id,
                            format!("persist captured Shell cwd: {error:#}"),
                        );
                    }
                }
                return;
            }
            SessionEvent::SavedOutput {
                data,
                completed_blocks,
                ..
            } => {
                self.apply_output(&event.session_id, data, completed_blocks, events);
                return;
            }
            SessionEvent::SavedExit {
                status,
                disposed,
                observed_at,
                ..
            } => self.finish_run(
                &event.session_id,
                *status,
                *disposed,
                *observed_at,
                false,
                events,
            ),
            SessionEvent::StorageEndResult {
                result,
                observed_at,
            } => {
                let result = result.clone().and_then(|()| {
                    // The journal cannot accept an exit frame. Record the
                    // explicitly ended run through the normal domain exit path.
                    let status = matou_native_core::pty::ProcessExit {
                        exit_code: 1,
                        signal: None,
                    };
                    self.finish_run(&event.session_id, status, true, *observed_at, true, events)
                        .map_err(|error| format!("{error:#}"))
                });
                let observed_at = *observed_at;
                events.push(OwnerEvent::Terminal(WorkerEvent {
                    event: SessionEvent::StorageEndResult {
                        result,
                        observed_at,
                    },
                    ..event
                }));
                return;
            }
            _ => {
                events.push(OwnerEvent::Terminal(event));
                return;
            }
        };
        if let Err(error) = result {
            if let Some(shell) = self.shells.get_mut(&event.session_id) {
                shell.exit_error = Some(format!("{error:#}"));
            }
            diagnostic(
                events,
                &event.session_id,
                format!("persist Shell exit: {error:#}"),
            );
        }
    }

    fn apply_output(
        &mut self,
        id: &str,
        data: &str,
        blocks: &[matou_native_core::shell_history::CollectedShellBlock],
        events: &mut Vec<OwnerEvent>,
    ) {
        let shell = self.shells.get_mut(id).expect("registered session output");
        shell.emitted_output = true;
        shell.last_output = Some(Instant::now());
        if let Some(live) = shell.hook.as_mut().and_then(|h| h.codex_model.as_mut()) {
            live.ingest(data);
        }
        if let Some(hook) = &mut shell.hook
            && !hook.official_tui_ready
            && matches!(hook.profile, LaunchProfile::Antigravity | LaunchProfile::Codex)
        {
            hook.observe_official_tui(data);
        }
        if let Some(hook) = &mut shell.hook
            && let Some(startup) = &mut hook.codex_handoff
        {
            if startup.observe_output(data) {
                hook.deadline = Some(Instant::now() + FORK_IDENTITY_WAIT);
            }
            if startup.confirmed
                && !shell.provider_startup_pending
                && !shell.worker.is_finished()
            {
                hook.rescue_ready = true;
            }
        }
        #[cfg(any(unix, windows))]
        if !self.closing
            && let Some(input) = shell.alias_preheat.take()
        {
            // The PTY's own startup gets the first chance to run shell setup.
            input.preheat_cc();
        }
        if let Some(tail) = shell.hook.as_mut()
            .and_then(|h| h.antigravity.as_mut())
            .and_then(|a| a.setup_output.as_mut())
        {
            tail.push_str(data);
            tail.drain(..tail.ceil_char_boundary(tail.len().saturating_sub(16384)));
        }
        if !self.closing
            && let Some(resume) = shell
                .hook
                .as_mut()
                .and_then(|hook| hook.codex_resume.as_mut())
            && let Some(error) = resume.ingest(data)
        {
            let run_id = shell.run_id.clone();
            let binding_id = resume.binding_id.clone();
            self.park_codex_run(id, &run_id, &binding_id, error, events);
            return;
        }
        if !self.closing
            && let Some(hook) = &mut shell.hook
            && hook.last_observation.is_none()
            && let Some(resume) = &mut hook.resume
        {
            let (failure, input) = resume.ingest(data);
            if let Some(error) = failure {
                let run_id = shell.run_id.clone();
                let binding_id = resume.binding_id.clone();
                if let Some(binding_id) = binding_id {
                    self.park_provider_run(id, &run_id, &binding_id, error, events);
                } else {
                    self.park_fork_run(id, &run_id, error, events);
                }
                return;
            }
            if let Some(bytes) = input {
                write_resume_input(id, shell, bytes, events);
            }
        }
        if !shell.is_shell
            && shell
                .hook
                .as_ref()
                .is_none_or(|hook| hook.last_observation.is_none())
        {
            return;
        }
        let summary = self.summaries.entry(id.to_owned()).or_default();
        summary.raw.push_str(data);
        summary.raw = utf16_tail(&summary.raw, 32_768);
        summary
            .deadline
            .get_or_insert_with(|| Instant::now() + Duration::from_millis(180));
        if !shell.is_shell {
            if !self.closing
                && let Some(effect) = shell
                    .hook
                    .as_mut()
                    .and_then(|hook| hook.codex.as_mut())
                    .and_then(|codex| codex.output(data))
            {
                let run_id = shell.run_id.clone();
                self.apply_codex_effect(id, &run_id, effect, None, events);
            }
            return;
        }
        let mut completed = false;
        if shell.restore_history {
            for block in blocks {
                match shell_history::complete(
                    &mut self.connection,
                    &(self.next_id)(),
                    id,
                    &shell.cwd,
                    block.clone(),
                ) {
                    Ok(_) => completed = true,
                    Err(error) => diagnostic(
                        events,
                        id,
                        format!("save completed Shell history: {error:#}"),
                    ),
                }
            }
        }
        let cwd = shell.cwd_tracker.ingest(data);
        let statuses = shell.work_tracker.ingest(data);
        if statuses
            .last()
            .is_some_and(|status| matches!(status.as_str(), "idle" | "interrupted" | "error"))
        {
            shell
                .switch_submission_pending
                .store(false, std::sync::atomic::Ordering::Relaxed);
        }
        if completed {
            self.flush_summary(id, events);
        }
        if let Some(cwd) = cwd {
            if let Err(error) = self.persist_cwd(id, &cwd, events) {
                diagnostic(events, id, format!("persist Shell cwd: {error:#}"));
            }
        }
        for status in statuses {
            if status == "error" {
                self.flush_summary(id, events);
            }
            if let Err(error) = self.set_work_status(id, events, |_| Some(&status)) {
                diagnostic(events, id, format!("persist Shell work status: {error:#}"));
            }
        }
    }

    fn persist_cwd(&mut self, id: &str, cwd: &str, events: &mut Vec<OwnerEvent>) -> Result<()> {
        if !Path::new(cwd).is_dir() {
            return Ok(());
        }
        self.commit_cwd(id, cwd, events, LaunchActivity::Record)
    }

    fn commit_cwd(
        &mut self,
        id: &str,
        cwd: &str,
        events: &mut Vec<OwnerEvent>,
        activity: LaunchActivity,
    ) -> Result<()> {
        let Some(session) = self.session(id)? else {
            return Ok(());
        };
        if session.cwd == cwd {
            return Ok(());
        }
        let time = now();
        let token = (self.next_id)();
        let commit = sessions::update_cwd_with_activity(
            &mut self.connection,
            &command(
                format!("runtime-cwd-{id}-{time}-{token}"),
                "session.cwd-update",
                format!("cwd:{id}:{cwd}:{time}"),
            ),
            id,
            cwd,
            time,
            time,
            activity.timestamp(time),
        )?;
        events.push(OwnerEvent::Domain(commit));
        Ok(())
    }

    fn set_work_status<'a>(
        &mut self,
        id: &str,
        events: &mut Vec<OwnerEvent>,
        next_status: impl FnOnce(&str) -> Option<&'a str>,
    ) -> Result<()> {
        let Some(current): Option<String> = self
            .connection
            .query_row(
                "SELECT work_status FROM sessions WHERE id=? AND archived_at IS NULL",
                [id],
                |row| row.get(0),
            )
            .optional()?
        else {
            return Ok(());
        };
        let Some(status) = next_status(&current) else {
            return Ok(());
        };
        if current == status {
            return Ok(());
        }
        let time = now();
        let token = (self.next_id)();
        let commit = session_graph::set_work_status(
            &mut self.connection,
            &command(
                format!("runtime-work-status-{id}-{status}-{time}-{token}"),
                "session.work-status",
                format!("{id}:{status}:{time}"),
            ),
            id,
            status,
            time,
            time,
        )?;
        events.push(OwnerEvent::Domain(commit));
        Ok(())
    }

    fn finish_run(
        &mut self,
        id: &str,
        status: matou_native_core::pty::ProcessExit,
        disposed: bool,
        observed_at: Instant,
        storage_ended: bool,
        events: &mut Vec<OwnerEvent>,
    ) -> Result<()> {
        if let Some(control) = &self.run_control {
            control.revoke(&self.shells[id].run_id);
        }
        let retiring = self.shells[id].retiring;
        let promotion_verified = self.shells[id].promotion_verified();
        if !storage_ended && !self.closing && promotion_verified {
            // The worker publishes the check result before emitting its exit.
            // Drain accepted hooks while this run still owns its binding.
            let run_id = self.shells[id].run_id.clone();
            self.poll_provider_hook_messages(
                events,
                HOOK_QUEUE_CAPACITY,
                |_, scope, received_at| scope.run_id != run_id || received_at <= observed_at,
            );
            self.apply_startup_observations(id, &run_id, events);
        }
        if !retiring {
            self.flush_summary(id, events);
        }
        let shell = self.shells.get_mut(id).expect("registered Shell exit");
        if shell.ended {
            return Ok(());
        }
        // If writing the domain exit also fails, a repeated storage-end
        // request can finish recording it after storage is available again.
        shell.ended = !storage_ended;
        #[cfg(any(unix, windows))]
        {
            shell.alias_preheat = None;
        }
        self.egress.unregister_session(id, now() as u64);
        shell.gateway.take();
        shell.codex_router.take();
        shell.search_router.take();
        shell.dsh_adapter.take();
        let mut hook = shell.hook.take();
        self.egress_membership_changed |= hook
            .as_ref()
            .is_some_and(|hook| tracks_egress(hook.profile));
        let pending_dsh = hook.as_mut().and_then(|hook| {
            if let Some(DshObservation::Resume(resume, binding)) = &mut hook.dsh
                && resume.fail_start(&shell.run_id, ResumeFailure::ProcessExited)
            {
                return Some(binding.clone());
            }
            None
        });
        let pending_antigravity = hook
            .as_mut()
            .and_then(|hook| hook.antigravity.as_mut())
            .map(|agy| (agy.binding.take(), agy.fork_pending));
        let pending_codex_fork = hook.as_mut().and_then(|hook| hook.fork.take());
        let pending_codex = hook.as_mut().and_then(|hook| hook.codex_resume.take());
        let had_identity = hook
            .as_ref()
            .is_some_and(|hook| hook.last_observation.is_some());
        let pending_restore = hook
            .and_then(|hook| hook.resume)
            .filter(|resume| !had_identity && resume.tracks_restore());
        shell.cwd_capture = None;
        let shutdown = disposed && self.closing && !retiring && !storage_ended;
        let run = shell.run_id.clone();
        let pid = shell.worker.process_id();
        if shell.environment_stop {
            let time = now();
            let commit = sessions::interrupt_run_for_environment(
                &mut self.connection,
                &command(
                    format!("runtime-environment-transition-{run}"),
                    "session.environment-run-interrupted",
                    format!("{run}:{pid}"),
                ),
                &run,
                time,
            )?;
            events.push(OwnerEvent::Domain(commit));
            return Ok(());
        }
        let startup_failed = !shell.emitted_output
            && !shutdown
            && !retiring
            && !promotion_verified
            && (shell.is_shell || had_identity);
        let provider_startup_pending = shell.provider_startup_pending;
        if shutdown && shell.is_shell {
            let work: String = self.connection.query_row(
                "SELECT work_status FROM sessions WHERE id=?",
                [id],
                |row| row.get(0),
            )?;
            if matches!(work.as_str(), "starting" | "running" | "needs-input") {
                return Ok(());
            }
        }
        let time = now();
        let (prefix, hash) = if storage_ended {
            ("runtime-storage-end", "storage-end")
        } else if shutdown {
            ("runtime-shutdown", "shutdown")
        } else {
            ("runtime-exit", "exit")
        };
        if shell.catalog_stop {
            let exit = CatalogExit {
                run,
                pid,
                status,
                time,
            };
            match exit.persist(&mut self.connection) {
                Ok(commit) => events.push(OwnerEvent::Domain(commit)),
                Err(error) => {
                    self.catalog_exit_retries.insert(id.to_owned(), exit);
                    return Err(error);
                }
            }
            return Ok(());
        }
        let command = command(
            format!("{prefix}-{run}"),
            "session.run-exit",
            format!("{hash}:{run}:{pid}"),
        );
        let exit_code = i64::from(status.exit_code);
        let signal = status.signal.map(i64::from);
        let commit = if shutdown {
            sessions::finish_run_on_shutdown(
                &mut self.connection,
                &command,
                &run,
                exit_code,
                signal,
                time,
            )?
        } else {
            sessions::finish_run(
                &mut self.connection,
                &command,
                &run,
                exit_code,
                signal,
                time,
                time,
            )?
        };
        events.push(OwnerEvent::Domain(commit));
        if storage_ended {
            self.set_work_status(id, events, |_| Some("exited"))?;
            self.shells
                .get_mut(id)
                .expect("registered Shell exit")
                .ended = true;
            return Ok(());
        }
        if let Some((binding, fork)) = pending_antigravity
            && !retiring
            && !disposed
            && !self.closing
        {
            let error = "Antigravity exited before confirming the conversation";
            if fork {
                self.retire_sessions(&[id.to_owned()]);
                self.commit_fork_failure(id, Some(&run), error, events)?;
                return Ok(());
            }
            if let Some(binding_id) = binding {
                self.retire_sessions(&[id.to_owned()]);
                self.commit_antigravity_restore(
                    id,
                    ClaudeRestore::Fail {
                        binding_id: &binding_id,
                        error,
                    },
                    Some(&run),
                    events,
                )?;
                return Ok(());
            }
        }
        if let Some((key, authority)) = pending_codex_fork {
            let reason = "Codex Fork exited before confirming its child identity";
            if let Some(intent) = self.codex_forks.get_mut(&key) {
                intent.fail(&authority, &anyhow::anyhow!("{reason}"), |_| Ok(()))?;
            }
            self.commit_fork_failure(id, Some(&run), reason, events)?;
            return Ok(());
        }
        if let Some(binding_id) = pending_dsh
            && !retiring
            && !disposed
            && !self.closing
            && !self.mode_switches.get(id).is_some_and(|switch| switch.dsh_source().is_some()
                && switch.record.conversation_mode == ConversationMode::Conversation)
        {
            self.change_dsh_restore(
                id,
                ClaudeRestore::Fail {
                    binding_id: &binding_id,
                    error: DSH_EXIT_BEFORE_READY,
                },
            )?;
            return Ok(());
        }
        if let Some(resume) = pending_codex
            && !retiring
            && !disposed
            && !self.closing
        {
            self.park_codex_run(
                id,
                &run,
                &resume.binding_id,
                &format!("provider resume exited with code {}", status.exit_code),
                events,
            );
            return Ok(());
        }
        if provider_startup_pending
            || pending_restore
                .as_ref()
                .is_some_and(|resume| resume.permission_respawn)
        {
            // The permission transaction owns startup failures. Parking the
            // binding here would turn a rollback into a failed restore.
            return Ok(());
        }
        if let Some(resume) = pending_restore.filter(|_| !retiring) {
            if let Some(binding_id) = &resume.binding_id {
                if !disposed && !self.closing {
                    self.park_provider_run(
                        id,
                        &run,
                        binding_id,
                        &resume.failure_message(&format!(
                            "provider resume exited with code {}",
                            status.exit_code
                        )),
                        events,
                    );
                }
            } else {
                self.park_fork_run(
                    id,
                    &run,
                    &format!(
                        "CLI exited with code {} before confirming the fork identity",
                        status.exit_code
                    ),
                    events,
                );
            }
        } else if startup_failed {
            self.set_work_status(id, events, |_| Some("error"))?;
        }
        Ok(())
    }

    fn start_due_cwd_captures(&mut self) {
        if self.closing {
            return;
        }
        for (id, shell) in &mut self.shells {
            let Some((deadline, first)) = shell.cwd_capture else {
                continue;
            };
            if deadline > Instant::now() || shell.ended {
                continue;
            }
            shell.cwd_capture =
                first.then(|| (Instant::now() + Duration::from_millis(1_050), false));
            let pid = shell.worker.process_id();
            let id = id.clone();
            let run_id = shell.run_id.clone();
            let send = self.send.clone();
            // Match the existing asynchronous OS query; it must not block unrelated shells.
            std::thread::spawn(move || {
                if let Some(cwd) = process_working_directory(pid) {
                    let _ = send.send(WorkerEvent {
                        session_id: id,
                        run_id: run_id.clone(),
                        event: SessionEvent::CwdCaptured { run_id, cwd },
                    });
                }
            });
        }
    }

    fn flush_summary(&mut self, id: &str, events: &mut Vec<OwnerEvent>) {
        let Some(summary) = self.summaries.get(id) else {
            return;
        };
        let lines = terminal_summary_lines(&summary.raw);
        if lines.is_empty() {
            return;
        }
        let result = (|| {
            self.connection.execute("INSERT INTO session_graph_summaries(session_id,latest_lines_json,updated_at) VALUES (?,?,?) ON CONFLICT(session_id) DO UPDATE SET latest_lines_json=excluded.latest_lines_json,updated_at=excluded.updated_at",params![id,serde_json::to_string(&lines)?,now()])?;
            Ok::<_, anyhow::Error>(())
        })();
        if let Err(error) = result {
            diagnostic(events, id, format!("save Shell graph summary: {error:#}"));
        }
    }

    fn flush_due_summaries(&mut self, events: &mut Vec<OwnerEvent>) {
        let due: Vec<_> = self
            .summaries
            .iter_mut()
            .filter_map(|(id, summary)| {
                if summary
                    .deadline
                    .is_some_and(|deadline| deadline <= Instant::now())
                {
                    summary.deadline = None;
                    Some(id.clone())
                } else {
                    None
                }
            })
            .collect();
        for id in due {
            self.flush_summary(&id, events);
        }
    }

    pub fn shutdown(&mut self) -> Result<Vec<OwnerEvent>> {
        #[cfg(all(unix, debug_assertions, feature = "conversation-fake"))]
        self.seed_fourcard_control()?;
        let mut events = std::mem::take(&mut self.pending);
        if !self.closing && self.shells.values().any(RunningShell::promotion_verified) {
            // Apply an already queued exit first so its hook cutoff still holds.
            let queued: Vec<_> = self.receive.try_iter().collect();
            for event in queued {
                self.apply(event, &mut events);
            }
        }
        self.closing = true;
        for shell in self.shells.values_mut() {
            if let Some(control) = &self.run_control {
                control.revoke(&shell.run_id);
            }
            shell.gateway.take();
            shell.codex_router.take();
            shell.search_router.take();
            shell.dsh_adapter.take();
            if !shell.promotion_verified() {
                shell.hook = None;
            }
        }
        // Request every active Shell to stop before waiting for any worker.
        let shutdowns: Vec<_> = self
            .shells
            .values_mut()
            .filter(|shell| !shell.retiring)
            .filter_map(|shell| shell.worker.begin_shutdown())
            .collect();
        let retiring = self
            .shells
            .values_mut()
            .filter(|shell| shell.retiring)
            .map(|shell| shell.worker.join_after_shutdown());
        let mut first_error = None;
        for result in shutdowns
            .into_iter()
            .map(|shutdown| shutdown.wait())
            .chain(retiring)
        {
            if let Err(error) = result {
                #[cfg(unix)]
                if error.is::<crate::session::PtyShutdownIncomplete>() {
                    first_error = Some(error);
                    continue;
                }
                first_error.get_or_insert(error);
            }
        }
        if let Some(server) = &mut self.hook_server {
            server.finish_requests();
        }
        let queued: Vec<_> = self.receive.try_iter().collect();
        let exit_times: HashMap<_, _> = queued
            .iter()
            .filter_map(|event| match &event.event {
                SessionEvent::SavedExit { observed_at, .. } => Some((&event.run_id, *observed_at)),
                _ => None,
            })
            .collect();
        // Finish admitted hooks while their runs still own the bindings.
        // Each worker's observed exit is the cutoff for that run's messages.
        self.poll_provider_hook_messages(
            &mut events,
            HOOK_QUEUE_CAPACITY,
            |owner, scope, received_at| {
                owner.shells.get(&scope.session_id).is_some_and(|shell| {
                    shell.run_id == scope.run_id
                        && shell.promotion_verified()
                        && exit_times
                            .get(&scope.run_id)
                            .is_none_or(|cutoff| received_at <= *cutoff)
                })
            },
        );
        let verified: Vec<_> = self
            .shells
            .iter()
            .filter(|(_, shell)| shell.provider_startup_pending && shell.promotion_verified())
            .map(|(id, shell)| (id.clone(), shell.run_id.clone()))
            .collect();
        for (id, run_id) in verified {
            self.apply_startup_observations(&id, &run_id, &mut events);
        }
        for event in queued {
            self.apply(event, &mut events);
        }
        let ids: Vec<_> = self.summaries.keys().cloned().collect();
        for id in ids {
            self.flush_summary(&id, &mut events);
        }
        self.shells.clear();
        self.hook_server = None;
        if let Some(error) = first_error {
            return Err(error);
        }
        Ok(events)
    }

    pub(crate) fn backup_for_clean_exit(&self, data_root: &Path) -> Result<()> {
        BackupService::new(data_root)
            .and_then(|mut backups| {
                backups.backup_for_clean_exit(&self.connection, now(), CLEAN_EXIT_BACKUP_TIMEOUT)
            })
            .map(|_| ())
            .with_context(|| format!("clean exit backup failed for {}", data_root.display()))
    }
}

impl Drop for ShellOwner {
    fn drop(&mut self) {
        // After explicit shutdown the snapshot already contains the final summary.
        if !self.closing || !self.shells.is_empty() {
            let _ = self.shutdown();
        }
    }
}

fn claude_continuation_payload_matches(
    payload: Option<&Value>,
    verified: &VerifiedClaudeContinuation,
) -> bool {
    let Some(payload) = payload else {
        return true;
    };
    if ["isSidechain", "is_sidechain"]
        .iter()
        .any(|key| payload[key] == true)
        || [
            "agent_id",
            "agentId",
            "agent_transcript_path",
            "agentTranscriptPath",
        ]
        .iter()
        .any(|key| payload[key].is_string())
    {
        return false;
    }
    ["transcript_path", "transcriptPath"]
        .iter()
        .filter_map(|key| payload[key].as_str())
        .all(|path| {
            let path = Path::new(path);
            path.is_absolute()
                && !path
                    .components()
                    .any(|part| part.as_os_str() == "subagents")
                && path.file_name() == verified.transcript_path.file_name()
                && (path == verified.transcript_path
                    || path
                        .canonicalize()
                        .is_ok_and(|path| path == verified.transcript_path))
        })
}

fn safe_hook_text<'a>(value: &'a str, secrets: &[String]) -> Option<&'a str> {
    (value.len() <= 4096
        && !value.chars().any(char::is_control)
        && !secrets.iter().any(|secret| value.contains(secret)))
    .then_some(value)
}

fn uses_default_claude_login(
    provider: Option<&str>,
    launch: &ShellLaunch,
    inherited_endpoint_override: bool,
) -> bool {
    let env = |key| get_var(&launch.env, key).or_else(|| get_var(&launch.inherited_env, key));
    matches!(provider, None | Some("" | "anthropic-official"))
        && !inherited_endpoint_override
        // Native launch supplies this endpoint even for the built-in account.
        && env("ANTHROPIC_BASE_URL")
            .is_none_or(|url| url.is_empty() || url == "https://api.anthropic.com")
        && ![
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "CLAUDE_CODE_USE_FOUNDRY",
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_SECURESTORAGE_CONFIG_DIR",
        ]
        .into_iter()
        .any(|key| env(key).is_some_and(|value| !value.is_empty()))
}

#[test]
fn default_claude_login_requires_builtin_provider_and_no_auth_override() {
    let mut launch = ShellLaunch {
        profile: LaunchProfile::ClaudeCode,
        executable: PathBuf::new(),
        argv: Vec::new(),
        cwd: PathBuf::new(),
        data_root: PathBuf::new(),
        inherited_env: Default::default(),
        env: [(
            "ANTHROPIC_BASE_URL".into(),
            "https://api.anthropic.com".into(),
        )]
        .into(),
        cols: 80,
        rows: 24,
    };
    assert!(uses_default_claude_login(None, &launch, false));
    let official = Some("anthropic-official");
    assert!(uses_default_claude_login(official, &launch, false));
    assert!(!uses_default_claude_login(official, &launch, true));
    assert!(!uses_default_claude_login(Some("custom"), &launch, false));
    for key in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
        "CLAUDE_CONFIG_DIR",
        "CLAUDE_SECURESTORAGE_CONFIG_DIR",
    ] {
        launch.inherited_env.insert(key.into(), "fixture".into());
        assert!(
            !uses_default_claude_login(official, &launch, false),
            "{key}"
        );
        launch.env.insert(key.into(), "".into());
        assert!(uses_default_claude_login(official, &launch, false), "{key}");
        launch.env.remove(std::ffi::OsStr::new(key));
        launch.inherited_env.remove(std::ffi::OsStr::new(key));
    }
    launch.env.insert(
        "ANTHROPIC_BASE_URL".into(),
        "https://example.invalid".into(),
    );
    assert!(!uses_default_claude_login(official, &launch, false));
}

fn reject_identity(events: &mut Vec<OwnerEvent>, scope: &Scope, reason: &str) {
    events.push(OwnerEvent::ProviderIdentity(json!({
        "result": "rejected", "sessionId": scope.session_id, "runId": scope.run_id,
        "provider": scope.profile.kind(), "reason": reason,
    })));
}

fn tracks_egress(profile: LaunchProfile) -> bool {
    matches!(
        profile,
        LaunchProfile::ClaudeCode | LaunchProfile::Codex | LaunchProfile::Antigravity
    )
}

fn claude_projects(launch: &ShellLaunch) -> Option<PathBuf> {
    claude_projects_for(&launch.cwd, &launch.env)
}

pub(crate) fn claude_projects_for(
    cwd: &Path,
    environment: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
) -> Option<PathBuf> {
    claude_config_dir_for(cwd, environment).map(|config| config.join("projects"))
}

pub(crate) fn claude_config_dir_for(
    cwd: &Path,
    environment: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
) -> Option<PathBuf> {
    get_var(environment, "CLAUDE_CONFIG_DIR")
        .filter(|path| !path.is_empty())
        .map(|path| cwd.join(path))
        .or_else(|| {
            let home = get_var(environment, "HOME").filter(|path| !path.is_empty());
            #[cfg(windows)]
            let home = home
                .or_else(|| get_var(environment, "USERPROFILE").filter(|path| !path.is_empty()));
            home.map(|home| cwd.join(home).join(".claude"))
        })
        .or_else(|| {
            crate::provider_catalog::projects_root()?
                .parent()
                .map(Path::to_owned)
        })
}

fn launch_egress_families(
    profile: LaunchProfile,
    environment: &std::collections::BTreeMap<String, String>,
    gateway: Option<&ClaudeGatewayProjection>,
) -> Vec<Family> {
    let subscription = gateway
        .and_then(|gateway| {
            gateway
                .source
                .as_ref()
                .and_then(|source| source.subscription.as_ref())
                .or_else(|| {
                    // A role snapshot with no source uses only its explicit connections.
                    gateway
                        .source
                        .is_none()
                        .then(|| {
                            gateway
                                .connections()
                                .find_map(|target| target.subscription.as_ref())
                        })
                        .flatten()
                })
        })
        .map(|target| target.provider);
    let mut families: Vec<_> = egress_probe::launch_plan(profile.kind(), environment, subscription)
        .family
        .into_iter()
        .collect();
    // The effective gateway can route one Claude run to several upstreams.
    // Classify the configured targets before the CLI sees a loopback URL.
    for connection in gateway
        .into_iter()
        .flat_map(ClaudeGatewayProjection::connections)
    {
        if connection.subscription.is_some() {
            continue;
        }
        let family = match connection.endpoint.host_str() {
            Some("api.anthropic.com") => Family::Anthropic,
            Some("api.openai.com") => Family::OpenAi,
            Some("chatgpt.com") => Family::ChatgptSubscription,
            Some(
                "generativelanguage.googleapis.com"
                | "aiplatform.googleapis.com"
                | "cloudcode-pa.googleapis.com",
            ) => Family::Google,
            _ => continue,
        };
        if !families.contains(&family) {
            families.push(family);
        }
    }
    for provider in gateway
        .into_iter()
        .flat_map(ClaudeGatewayProjection::subscription_providers)
    {
        if let Some(family) =
            egress_probe::launch_plan(profile.kind(), environment, Some(provider)).family
            && !families.contains(&family)
        {
            families.push(family);
        }
    }
    families
}

fn write_resume_input(
    session_id: &str,
    shell: &RunningShell,
    bytes: &[u8],
    events: &mut Vec<OwnerEvent>,
) {
    let (reply, _) = mpsc::channel();
    if let Err(error) = shell.worker.send(WorkerCommand::Write {
        bytes: bytes.to_vec(),
        origin: InputOrigin::StartupConfirmation,
        reply,
    }) {
        diagnostic(
            events,
            session_id,
            format!("answer provider startup prompt: {error:#}"),
        );
    }
}

fn command(command_id: String, kind: &str, request_hash: String) -> CommandMetadata {
    CommandMetadata {
        command_id,
        command_type: kind.into(),
        request_hash,
        causation_id: None,
        correlation_id: None,
    }
}
fn native_fork_lease<'a>(
    lease: &'a ForkLease,
    token: &'a str,
    owner: &'a str,
) -> Result<canvas::NativeForkLease<'a>> {
    Ok(canvas::NativeForkLease {
        operation_id: &lease.operation_id,
        token,
        fence: lease.fence.try_into()?,
        owner,
    })
}

fn core_worktree(binding: &WorktreeBinding) -> Result<canvas::NativeForkWorktree> {
    Ok(canvas::NativeForkWorktree {
        id: binding.worktree_id.clone(),
        execution_context_id: binding.execution_context_id.clone(),
        repository_root: binding
            .repository_root
            .to_str()
            .context("Worktree repository is not UTF-8")?
            .to_owned(),
        cwd: binding
            .cwd
            .to_str()
            .context("Worktree path is not UTF-8")?
            .to_owned(),
        session_cwd: None,
        branch: binding.branch.clone(),
        base_revision: binding.base_revision.clone(),
    })
}

fn codex_fork_header(file: &std::fs::File) -> Option<Value> {
    use std::io::{BufRead, Read};
    let mut line = String::new();
    std::io::BufReader::new(file.try_clone().ok()?.take(64 * 1024))
        .read_line(&mut line)
        .ok()?;
    let row: Value = serde_json::from_str(&line).ok()?;
    (row["type"] == "session_meta").then(|| row["payload"].clone())
}

fn codex_rollout_for_title(home: &Path, prefix: &str, strict: bool) -> Option<(Uuid, PathBuf)> {
    let home = home.canonicalize().ok()?;
    let sessions = home.join("sessions").canonicalize().ok()?;
    if !sessions.starts_with(home) {
        return None;
    }
    let mut directories = vec![sessions];
    let mut matched = None;
    while let Some(directory) = directories.pop() {
        let Ok(entries) = std::fs::read_dir(directory) else {
            if strict { return None; }
            continue;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                if strict { return None; }
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                if strict { return None; }
                continue;
            };
            if strict && kind.is_symlink() { return None; }
            let path = entry.path();
            if kind.is_dir() {
                directories.push(path);
            } else if kind.is_file()
                && path.extension().is_some_and(|ext| ext == "jsonl")
                && let Some(stem) = path.file_stem().and_then(|stem| stem.to_str())
                && stem.starts_with("rollout-")
                && let Some(suffix) = stem.get(stem.len().saturating_sub(36)..)
                && suffix.starts_with(prefix)
                && let Ok(identity) = Uuid::parse_str(suffix)
            {
                if matched.is_some() {
                    return None;
                }
                matched = Some((identity, path));
            }
        }
    }
    matched
}

fn os_arguments(argv: Vec<std::ffi::OsString>) -> Result<Vec<String>> {
    argv.into_iter()
        .map(|arg| {
            arg.into_string()
                .map_err(|_| anyhow::anyhow!("DSH argument is not UTF-8"))
        })
        .collect()
}

fn project_hud_git(hud: &mut Value, git_cwd: Option<PathBuf>, cache: &mut Option<(PathBuf, Instant, bool)>) {
    let head = git_cwd.as_deref().and_then(git_repo::current_head);
    let mut dirty = false;
    if let Some(cwd) = git_cwd.as_ref().filter(|_| head.is_some()) {
        let previous = cache.as_ref().filter(|(path, _, _)| path == cwd);
        if let Some((_, _, cached)) =
            previous.filter(|(_, at, _)| at.elapsed() < Duration::from_secs(2))
        {
            dirty = *cached;
        } else {
            dirty =
                git_repo::is_dirty(cwd).unwrap_or(previous.is_some_and(|(_, _, dirty)| *dirty));
            *cache = Some((cwd.clone(), Instant::now(), dirty));
        }
    } else {
        *cache = None;
    }
    let (branch, detached_head) = match head {
        Some(Head::Branch(branch)) => (Some(branch), None),
        Some(Head::Detached(revision)) => (None, Some(revision)),
        None => (None, None),
    };
    hud["gitCwd"] = json!(git_cwd);
    hud["gitBranch"] = json!(branch);
    hud["gitDetachedHead"] = json!(detached_head);
    hud["gitDirty"] = json!(dirty);
}

fn project_hud_config(hud: &mut Value, cache: &Option<(PathBuf, Instant, Value)>) {
    if let Some((_, _, config)) = cache && let Some(config) = config.as_object() {
        hud["hookNames"] = config.get("hookNames").cloned().unwrap_or_default();
        hud["configCounts"] = json!(config);
    }
}

fn refresh_hud_config(
    projection: &mut AgentHudProjection,
    cache: &mut Option<(PathBuf, Instant, Value)>,
    profile: LaunchProfile,
    cwd: PathBuf,
    claude_projects: Option<&Path>,
    codex_home: Option<&Path>,
    antigravity_config: &[PathBuf],
    include_terminal_hooks: bool,
) {
    if cache
        .as_ref()
        .is_none_or(|(path, at, _)| path != &cwd || at.elapsed() >= Duration::from_secs(2))
    {
        let legacy = match profile {
            LaunchProfile::ClaudeCode => {
                let config = claude_projects
                    .and_then(Path::parent)
                    .map(|config| crate::provider_hook::claude_config_counts(&cwd, config));
                if let Some(config) = &config {
                    let count = |key: &str| config[key].as_u64().unwrap_or_default() as usize;
                    let hook_names = config["hookNames"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                    let mcp_names = config["mcpServerNames"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .map(str::to_owned)
                        .collect();
                    projection.set_config(
                        ConfigCounts {
                            mcps: count("mcps"),
                            hooks: count("hooks"),
                            claude_md: count("claudeMd"),
                            rules: count("rules"),
                        },
                        hook_names,
                        mcp_names,
                    );
                }
                config.unwrap_or_default()
            }
            LaunchProfile::Codex => {
                let (counts, events, mcp_names) = agent_hud_sources::codex_config(
                    codex_home, include_terminal_hooks,
                );
                projection.set_config(counts, events, mcp_names);
                Value::Null
            }
            LaunchProfile::Antigravity => {
                let (counts, events, mcp_names) =
                    agent_hud_sources::antigravity_config(antigravity_config);
                projection.set_config(counts, events, mcp_names);
                Value::Null
            }
            _ => Value::Null,
        };
        *cache = Some((cwd, Instant::now(), legacy));
    }
}

fn read_hud_transcript(root: &Path, transcript: &Path) -> Option<Vec<Value>> {
    use std::io::{BufRead, Read, Seek, SeekFrom};
    const TAIL_BYTES: u64 = 256 * 1024;
    let root = root.canonicalize().ok()?;
    let path = transcript.canonicalize().ok()?;
    if !path.starts_with(&root) || path.file_name() != transcript.file_name() || !path.is_file() {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(&path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let offset = metadata.len().saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(offset.saturating_sub(1))).ok()?;
    let mut reader = std::io::BufReader::new(file.take(TAIL_BYTES + 1));
    if offset > 0 {
        reader.read_until(b'\n', &mut Vec::new()).ok()?;
    }
    Some(
        reader
            .split(b'\n')
            .filter_map(|row| serde_json::from_slice(&row.ok()?).ok())
            .collect(),
    )
}

fn redact_hud(value: &mut Value, secrets: &[String]) {
    match value {
        Value::String(text) if safe_hook_text(text, secrets).is_none() => {
            *text = "[redacted]".into()
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|value| redact_hud(value, secrets)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|value| redact_hud(value, secrets)),
        _ => {}
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
fn diagnostic(events: &mut Vec<OwnerEvent>, id: &str, message: String) {
    events.push(OwnerEvent::Diagnostic {
        session_id: id.into(),
        message,
    });
}

fn process_working_directory(pid: u32) -> Option<String> {
    #[cfg(target_os = "macos")]
    let cwd = {
        // lsof escapes non-ASCII path bytes under the C locale.
        let output = std::process::Command::new("/usr/sbin/lsof")
            .env("LC_ALL", "en_US.UTF-8")
            .args(["-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| line.strip_prefix('n').map(str::to_owned))?
    };
    #[cfg(target_os = "linux")]
    let cwd = std::fs::read_link(format!("/proc/{pid}/cwd"))
        .ok()?
        .to_string_lossy()
        .into_owned();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = pid;
        return None;
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    Path::new(&cwd).is_dir().then_some(cwd)
}

#[cfg(test)]
#[test]
fn owner_backfill_keeps_the_saved_tail_and_rejects_a_different_provider_identity() -> Result<()> {
    use crate::conversation::history::{ConversationHistory, HistoryGapKind};
    use std::io::Write as _;

    let root = tempfile::tempdir()?;
    let transcript = root.path().join("fixture.jsonl");
    let mut log = std::fs::File::create(&transcript)?;
    writeln!(
        log,
        r#"{{"type":"user","message":{{"content":"before conversation"}}}}"#
    )?;
    let history = ClaudeHistory::new(&transcript);
    let start = history.tail_offset()?;
    writeln!(
        log,
        r#"{{"type":"assistant","message":{{"content":"during conversation"}}}}"#
    )?;
    let end = history.tail_offset()?;
    writeln!(
        log,
        r#"{{"type":"assistant","message":{{"content":"after conversation"}}}}"#
    )?;

    ConversationModeRecord {
        conversation_mode: ConversationMode::Terminal,
        backfill: Some(ConversationHistoryWindow {
            id: Uuid::new_v4().to_string(),
            provider_session_id: "bound-provider".into(),
            start: Some(start),
            end: Some(end),
            applied: false,
        }),
        ..Default::default()
    }
    .save(root.path(), "recipient")?;
    let recovered = prepare_conversation_backfill(
        root.path(),
        "recipient",
        Some("bound-provider"),
        Some(&transcript),
    )
    .context("owner did not prepare the staged recovery")?;
    let text = String::from_utf8(recovered.buffer)?;
    assert!(text.contains("during conversation"));
    assert!(!text.contains("before conversation"));
    assert!(!text.contains("after conversation"));
    let wrong = prepare_conversation_backfill(
        root.path(),
        "recipient",
        Some("other-provider"),
        Some(&transcript),
    )
    .context("an incompatible window must be reported")?;
    assert!(wrong.buffer.is_empty());
    assert_eq!(wrong.gap, Some(HistoryGapKind::InvalidCursor));
    assert!(
        prepare_conversation_backfill(
            root.path(),
            "ordinary-terminal",
            Some("bound-provider"),
            Some(&transcript),
        )
        .is_none()
    );
    finish_conversation_backfill(root.path(), "recipient")?;
    let repeated = prepare_conversation_backfill(
        root.path(),
        "recipient",
        Some("bound-provider"),
        Some(&transcript),
    )
    .context("restoration must keep the same history strategy")?;
    assert!(repeated.buffer.is_empty());
    assert!(repeated.gap.is_none());
    Ok(())
}

#[cfg(test)]
#[test]
fn conversation_switching_has_a_distinct_cross_card_error() {
    assert_eq!(
        ConversationFault::state(EngineState::Switching).unwrap().0,
        "CONVERSATION_SWITCHING"
    );
}

#[cfg(test)]
mod interrupted_switch_recovery_tests {
    use super::*;
    use matou_native_core::{
        hierarchy::{BootstrapWindowInput, bootstrap_window},
        startup::{self, BootstrapResult},
        storage::CommandMetadata,
    };

    pub(super) fn open_owner_with_card(root: &Path, card_id: &str) -> Result<ShellOwner> {
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace)?;
        let BootstrapResult::Writable {
            mut connection,
            ownership,
            ..
        } = startup::open(root, &Uuid::new_v4().to_string())?
        else {
            anyhow::bail!("expected writable test store");
        };
        bootstrap_window(
            &mut connection,
            &CommandMetadata {
                command_id: "bootstrap-interrupted-switch".into(),
                command_type: "window.bootstrap".into(),
                request_hash: "bootstrap-interrupted-switch".into(),
                causation_id: None,
                correlation_id: None,
            },
            &BootstrapWindowInput {
                window_id: "window".into(),
                default_root_directory: workspace.to_string_lossy().into_owned(),
                default_name: "Workspace".into(),
                now: 1,
            },
            &HierarchyIds {
                workspace_id: "workspace".into(),
                execution_context_id: "context".into(),
                task_id: "task".into(),
                scene_id: "scene".into(),
                root_node_id: "node".into(),
                session_id: card_id.into(),
                mount_id: "mount".into(),
            },
            "Interrupted",
            1,
        )?;
        ShellOwner::new(connection, ownership, || Uuid::new_v4().to_string())
    }

    #[test]
    fn read_only_storage_can_page_the_saved_dsh_identity_without_starting_a_worker() -> Result<()> {
        use crate::conversation::history::ReplayPosition;

        let root = tempfile::tempdir()?;
        let card = "dsh-read-only";
        let owner = open_owner_with_card(root.path(), card)?;
        owner
            .connection
            .execute("UPDATE sessions SET kind = 'dsh' WHERE id = ?", [card])?;
        ConversationModeRecord {
            identity: Some("saved".into()),
            ..Default::default()
        }
        .save(root.path(), card)?;
        let cwd = owner.session(card)?.unwrap().cwd;
        let session_root = root.path().join("dsh-history");
        let path = session_root
            .join(dsh_catalog::encode_project_path(&cwd))
            .join("saved");
        std::fs::create_dir_all(&path)?;
        let header = json!({"type":"session","version":4,"id":"saved","createdAt":0,"cwd":cwd});
        let message = json!({"type":"user/message","seq":1,"surfaceOp":"append","data":{"content":"old message"}});
        std::fs::write(
            path.join("session.v4.jsonl"),
            format!("{header}\n{message}\n"),
        )?;
        let connection = Connection::open_with_flags(
            root.path().join("matou.sqlite"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let mut reads = ReplayReads::default();
        let request = ReplayRequest {
            id: 1,
            scope: ReplayScope::Panel,
            position: ReplayPosition::Latest,
        };
        assert_eq!(
            read_only_replay(
                &connection,
                root.path(),
                Some(&session_root),
                &mut reads,
                card,
                request.clone()
            ),
            Ok(true),
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        let reply = loop {
            if let Some(reply) = reads.replies().pop() {
                break reply;
            }
            ensure!(
                Instant::now() < deadline,
                "DSH history worker did not reply"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(reply.card, card);
        assert_eq!(reply.request, request);
        let HistoryResult::Page(page) = reply.result else {
            anyhow::bail!("expected a history page")
        };
        assert_eq!(page.rows[0].payload, "old message");
        assert!(owner.conversation_cards.is_empty());
        Ok(())
    }

    #[test]
    fn fourcards_unverified_owner_rejects_inspect_edit_and_submit() -> Result<()> {
        for changed in [false, true] {
            let root = tempfile::tempdir()?;
            let id = "protected";
            let mut owner = open_owner_with_card(root.path(), id)?;
            owner.composer_v1 = true;
            owner.conversation_fixtures = false;
            owner.connection.execute("UPDATE sessions SET kind='codex' WHERE id=?", [id])?;
            if changed {
                owner.connection.execute_batch(
                    "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
                        resume_state, metadata_json, created_at, updated_at, validated_at)
                     VALUES ('binding','protected','codex','other','available','{}',2,2,2);"
                )?;
            }
            let binding = owner.environment_provider_binding(id, "codex")?;
            assert_eq!(binding.as_ref().map(|b| b.provider_session_id.as_str()), changed.then_some("other"));
            let saved = ConversationDraft { view: Default::default(), text: "remote".into(), generation: "original".into(), version: 7 };
            ConversationModeRecord {
                identity: Some("original".into()),
                conversation_mode: ConversationMode::Conversation,
                draft: Some(saved.clone()),
                ..Default::default()
            }.save(root.path(), id)?;
            let updates = owner.apply_conversation_action(root.path(), id, ConversationAction::Inspect)?;
            assert!(updates.iter().any(|u| matches!(u, ConversationUpdate::Draft(d) if d.text == saved.text && d.version == saved.version && d.generation == saved.generation)));
            assert!(updates.iter().any(|u| matches!(u, ConversationUpdate::State(EngineState::RecoveryFailed))));
            assert!(updates.iter().any(|u| matches!(u, ConversationUpdate::Error { code, message }
                if code == "CONVERSATION_RESTORE_FAILED" && message.contains("已阻止自动恢复"))));
            for action in [
                ConversationAction::EditDraft {
                    view: Default::default(),
                    generation: saved.generation.clone(), version: saved.version, request_id: Some(1),
                    text: "local".into(), edits: None, composing: false,
                },
                ConversationAction::SubmitDraft {
                    generation: saved.generation.clone(), version: saved.version, operation: None,
                },
            ] {
                let Err(error) = owner.apply_conversation_action(root.path(), id, action) else {
                    anyhow::bail!("unverified owner accepted an operation");
                };
                assert!(error.to_string().contains("已阻止自动恢复"), "{error}");
                assert!(!owner.conversation_cards.contains_key(id));
                assert!(owner.runs(id)?.is_empty());
                let record = ConversationModeRecord::load(root.path(), id)?;
                assert_eq!(record.identity.as_deref(), Some("original"));
                let unchanged = record.draft.unwrap();
                assert_eq!(unchanged.text, saved.text);
                assert_eq!(unchanged.version, saved.version);
                assert_eq!(unchanged.generation, saved.generation);
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    fn terminal_with_echo(root: &Path, id: &str) -> Result<ShellOwner> {
        let mut owner = open_owner_with_card(root, id)?;
        owner.connection.execute("UPDATE sessions SET kind='codex' WHERE id=?", [id])?;
        let launch = matou_native_core::pty::ShellLaunch {
            profile: LaunchProfile::Codex, executable: "/bin/cat".into(), argv: vec![],
            cwd: root.join("workspace"), data_root: root.into(),
            inherited_env: Default::default(), env: Default::default(), cols: 80, rows: 25,
        };
        owner.launch_run(SessionOptions {
            session_id: id.into(), terminal: matou_native_terminal::TerminalOptions::new(80, 25, 8, 16),
            launch, journal: Default::default(), restored_history: vec![], screen_recovery: None,
            collect_history: false,
        }, false, "", None, None, None, LaunchActivity::Preserve)?;
        Ok(owner)
    }

    #[cfg(unix)]
    #[test]
    fn switch_approval_cannot_discard_a_later_edit_in_the_same_terminal() -> Result<()> {
        let root = tempfile::tempdir()?;
        let id = "edited-terminal";
        let mut owner = terminal_with_echo(root.path(), id)?;
        owner.composer_v1 = true;
        owner.conversation_fixtures = true;
        let mut action = ConversationAction::SetMode { mode: ConversationMode::Conversation };
        let mut previous = None;
        for edit in [b"a".as_slice(), b"\x7fb"] {
            let (reply, result) = mpsc::channel();
            owner.send(id, WorkerCommand::Write {
                bytes: edit.to_vec(), origin: crate::session::InputOrigin::User, reply,
            })?;
            // Request the switch without waiting for the write to be processed.
            owner.switch_action(root.path(), id, action)?;
            result.recv_timeout(Duration::from_secs(2))??;
            let deadline = Instant::now() + Duration::from_secs(3);
            while owner.mode_switches.contains_key(id) {
                owner.poll(Duration::from_millis(5))?;
                owner.advance_conversation_switches(root.path(), |_, _, _| panic!("must not relaunch"));
                ensure!(Instant::now() < deadline);
            }
            let confirmation = owner.switch_approvals.get(id).context("missing discard confirmation")?;
            assert!(!confirmation.activity.running && !confirmation.activity.pending);
            assert_ne!(previous.as_ref(), Some(&confirmation.nonce));
            previous = Some(confirmation.nonce.clone());
            action = ConversationAction::ConfirmSwitch { nonce: confirmation.nonce.clone() };
        }
        owner.switch_action(root.path(), id, ConversationAction::CancelSwitch { nonce: previous.unwrap() })?;
        assert!(owner.environment_worker_active(id) && !owner.suppress_terminal_write(id));
        owner.shutdown()?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn managed_work_owner_persists_matching_receipt_and_keeps_unverified_run() -> Result<()> {
        let root = tempfile::tempdir()?;
        let id = "managed-work";
        let mut owner = terminal_with_echo(root.path(), id)?;
        let run = owner.shells[id].run_id.clone();
        let pid = owner.shells[id].worker.process_id();
        let terminal = conversation::codex::Terminal::offline(id, run.clone(), pid, root.path());
        assert!(!terminal.owns(id, "old", pid));
        assert!(!terminal.owns(id, &run, pid.wrapping_add(1)));
        assert!(!terminal.owns("other", &run, pid));
        owner.codex_terminals.insert(id.into(), terminal);
        let mut events = Vec::new();
        let submit = |owner: &mut ShellOwner, events: &mut Vec<OwnerEvent>| owner.apply(WorkerEvent {
            session_id: id.into(), run_id: run.clone(), event: SessionEvent::InputSubmitted(Instant::now()),
        }, events);
        submit(&mut owner, &mut events);
        assert!(owner.terminal_activity(id)?.running);
        let terminal = &owner.codex_terminals[id];
        terminal.offline_turn("turn/start", json!({}));
        terminal.offline_turn("turn/started", json!({"threadId":"t","turn":{"id":"second"}}));
        terminal.offline_turn("turn/completed", json!({"threadId":"t","turn":{"id":"second","status":"completed"}}));
        owner.poll(Duration::ZERO)?;
        assert!(!owner.terminal_activity(id)?.running);
        submit(&mut owner, &mut events);
        owner.codex_terminals[id].offline_disconnect();
        assert!(owner.suppress_terminal_write(id));
        assert!(!owner.codex_terminals[id].verified_idle());
        owner.switch_action(root.path(), id, ConversationAction::SetMode { mode: ConversationMode::Conversation })?;
        assert!(!owner.mode_switches.contains_key(id) && !owner.switch_approvals.contains_key(id));
        assert!(owner.environment_worker_active(id));
        owner.poll(Duration::ZERO)?;
        assert!(owner.terminal_activity(id)?.running);
        owner.shutdown()?;
        Ok(())
    }

    #[test]
    fn composer_switch_refuses_unverified_resume_and_changed_target() -> Result<()> {
        let root = tempfile::tempdir()?;
        let id = "isolated-switch";
        let mut owner = open_owner_with_card(root.path(), id)?;
        owner.composer_v1 = true;
        owner.conversation_fixtures = false;
        owner
            .connection
            .execute("UPDATE sessions SET kind='codex' WHERE id=?", [id])?;
        let record = ConversationModeRecord {
            identity: Some("saved".into()),
            ..Default::default()
        };
        record.save(root.path(), id)?;
        owner.switch_action(
            root.path(),
            id,
            ConversationAction::SetMode {
                mode: ConversationMode::Conversation,
            },
        )?;
        assert!(!owner.mode_switches.contains_key(id));
        assert!(!owner.conversation_cards.contains_key(id));
        assert!(!ConversationModeRecord::load(root.path(), id)?.switching);
        assert!(
            owner
                .conversation_card_with_record(root.path(), id, None)
                .is_err()
        );
        owner.conversation_fixtures = true;
        let scope = SwitchScope::capture(&owner.session(id)?.unwrap());
        assert!(owner.switch_scope_valid(id, &scope, &record, true)?);
        owner
            .connection
            .execute("UPDATE sessions SET kind='dsh' WHERE id=?", [id])?;
        assert!(!owner.switch_scope_valid(id, &scope, &record, true)?);
        assert!(!owner.switch_scope_valid(id, &scope, &record, false)?);
        Ok(())
    }

    #[test]
    fn startup_recovery_clears_stale_terminal_switch_and_allows_terminal_input() -> Result<()>
    {
        let root = tempfile::tempdir()?;
        let card_id = "card-terminal-interrupted";
        let mut owner = open_owner_with_card(root.path(), card_id)?;

        ConversationModeRecord {
            conversation_mode: ConversationMode::Terminal,
            switching: true,
            ..Default::default()
        }
        .save(root.path(), card_id)?;

        // Before startup recovery, switching=true blocks terminal launch.
        assert!(owner.suppress_terminal_launch(root.path(), card_id));

        let recovered = owner.recover_interrupted_switches(root.path(), [card_id])?;
        assert_eq!(recovered, vec![card_id.to_owned()]);

        let record = ConversationModeRecord::load(root.path(), card_id)?;
        assert!(!record.switching);
        assert_eq!(record.switch_failure, None);

        // After recovery, a Terminal-mode card is no longer excluded from terminal launch.
        assert!(!owner.suppress_terminal_launch(root.path(), card_id));

        // Inspect reports the restored terminal mode without a failure banner.
        owner.conversation_action(root.path(), card_id, ConversationAction::Inspect);
        let inspect_updates: Vec<_> = owner
            .pending
            .drain(..)
            .filter_map(|event| match event {
                OwnerEvent::Conversation {
                    card_id: id,
                    update,
                } if id == card_id => Some(update),
                _ => None,
            })
            .collect();
        assert!(
            inspect_updates.iter().any(|update| matches!(
                update,
                ConversationUpdate::Mode(ConversationMode::Terminal)
            ))
        );
        assert!(!inspect_updates
            .iter()
            .any(|update| matches!(update, ConversationUpdate::SwitchFailed(_))));
        assert!(!owner.suppress_terminal_write(card_id));
        Ok(())
    }

    #[test]
    fn inspect_clears_legacy_terminal_stop_unconfirmed_marker() -> Result<()> {
        let root = tempfile::tempdir()?;
        let card_id = "card-terminal-legacy-recovery-marker";
        let mut owner = open_owner_with_card(root.path(), card_id)?;

        ConversationModeRecord {
            conversation_mode: ConversationMode::Terminal,
            switching: false,
            switch_failure: Some(SwitchError::StopUnconfirmed),
            ..Default::default()
        }
        .save(root.path(), card_id)?;

        owner.conversation_action(root.path(), card_id, ConversationAction::Inspect);
        let inspect_updates: Vec<_> = owner
            .pending
            .drain(..)
            .filter_map(|event| match event {
                OwnerEvent::Conversation {
                    card_id: id,
                    update,
                } if id == card_id => Some(update),
                _ => None,
            })
            .collect();

        let record = ConversationModeRecord::load(root.path(), card_id)?;
        assert_eq!(record.switch_failure, None);
        assert_eq!(inspect_updates.len(), 1);
        assert!(matches!(
            inspect_updates.first(),
            Some(ConversationUpdate::Mode(ConversationMode::Terminal))
        ));
        assert!(!owner.suppress_terminal_write(card_id));
        Ok(())
    }

    #[test]
    fn startup_recovery_preserves_conversation_mode_and_surfaces_actionable_stop_unconfirmed()
    -> Result<()> {
        let root = tempfile::tempdir()?;
        let card_id = "card-conversation-interrupted";
        let mut owner = open_owner_with_card(root.path(), card_id)?;

        ConversationModeRecord {
            conversation_mode: ConversationMode::Conversation,
            switching: true,
            draft: Some(ConversationDraft {
                text: "unsent draft".into(),
                ..Default::default()
            }),
            ..Default::default()
        }
        .save(root.path(), card_id)?;

        let recovered = owner.recover_interrupted_switches(root.path(), [card_id])?;
        assert_eq!(recovered, vec![card_id.to_owned()]);

        let record = ConversationModeRecord::load(root.path(), card_id)?;
        assert!(!record.switching);
        assert_eq!(record.switch_failure, Some(SwitchError::StopUnconfirmed));
        // Conversation-mode cards must still suppress terminal auto-launch.
        assert!(owner.suppress_terminal_launch(root.path(), card_id));

        owner.conversation_action(root.path(), card_id, ConversationAction::Inspect);
        let inspect_updates: Vec<_> = owner
            .pending
            .drain(..)
            .filter_map(|event| match event {
                OwnerEvent::Conversation {
                    card_id: id,
                    update,
                } if id == card_id => Some(update),
                _ => None,
            })
            .collect();
        assert!(inspect_updates.iter().any(|update| matches!(
            update,
            ConversationUpdate::Mode(ConversationMode::Conversation)
        )));
        assert!(inspect_updates.iter().any(|update| matches!(
            update,
            ConversationUpdate::Draft(draft) if draft.text == "unsent draft"
        )));
        if owner.conversation_fixtures {
            assert!(inspect_updates.iter().any(|update| matches!(
                update,
                ConversationUpdate::State(_)
            )));
        }
        assert!(inspect_updates.iter().any(|update| matches!(
            update,
            ConversationUpdate::SwitchFailed(SwitchError::StopUnconfirmed)
        )));
        // Inspect reconstructs the worker immediately, so the desktop can
        // render the saved draft and continue polling the provider.
        assert!(owner.conversation_modes.contains(card_id));
        if owner.conversation_fixtures {
            assert!(owner.conversation_cards.contains_key(card_id));
        } else {
            // This shell-only fixture has no provider plan. The failed
            // rebuild leaves no half-created card while preserving the draft
            // and an actionable error update.
            assert!(!owner.conversation_cards.contains_key(card_id));
            assert!(inspect_updates.iter().any(|update| matches!(
                update,
                ConversationUpdate::Error { code, .. }
                    if code == "CONVERSATION_RESTORE_FAILED"
            )));
        }
        Ok(())
    }

    #[test]
    fn startup_recovery_skips_active_in_memory_switches() -> Result<()> {
        let root = tempfile::tempdir()?;
        let card_id = "card-live-switch";
        let mut owner = open_owner_with_card(root.path(), card_id)?;

        let record = ConversationModeRecord {
            conversation_mode: ConversationMode::Terminal,
            switching: true,
            ..Default::default()
        };
        record.save(root.path(), card_id)?;
        owner.mode_switches.insert(
            card_id.into(),
            ModeSwitch {
                codex: None,
                antigravity: None,
                claude: None,
                dsh_target: None,
                source: None,
                scope: None,
                target: ConversationMode::Conversation,
                record,
                phase: SwitchPhase::Unconfirmed,
                stopped_tasks: false,
                deadline: Instant::now() + SWITCH_TIMEOUT,
                checkpoint: None,
                failure: None,
                terminal_ready: false,
                terminal_session: None,
                rollback_error: None,
                late_terminal_stop: None,
                terminal_cleanup_unprovable: false,
                checkpoint_error: None,
            },
        );

        let recovered = owner.recover_interrupted_switches(root.path(), [card_id])?;
        assert!(recovered.is_empty());
        assert!(owner.suppress_terminal_launch(root.path(), card_id));
        assert!(owner.suppress_terminal_write(card_id));
        let persisted = ConversationModeRecord::load(root.path(), card_id)?;
        assert!(persisted.switching);
        assert_eq!(persisted.switch_failure, None);
        Ok(())
    }
}

#[cfg(test)]
mod egress_settings_tests {
    use super::*;
    use crate::egress_probe::{EgressRule, Exit, HostPair, HostSample};
    use matou_native_core::startup::{self, BootstrapResult};

    #[test]
    fn idle_live_sessions_are_not_reported_as_busy() {
        assert!(!source_busy_for_state(
            Some("running"),
            false,
            false,
            TaskStatus::Idle
        ));
        assert!(source_busy_for_state(
            Some("running"),
            false,
            true,
            TaskStatus::Idle
        ));
        assert!(source_busy_for_state(
            Some("running"),
            false,
            false,
            TaskStatus::Running
        ));
        assert!(!source_busy_for_state(
            Some("running"),
            true,
            true,
            TaskStatus::Running
        ));
    }

    #[test]
    fn antigravity_handoff_uses_the_same_safe_default_path_as_hud() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("antigravity");
        let transcript = root.join("brain/conversation-1/.system_generated/logs/transcript.jsonl");
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        std::fs::write(&transcript, "{}\n").unwrap();
        assert_eq!(
            antigravity_transcript_candidate(&root, "conversation-1", None).unwrap(),
            transcript.canonicalize().unwrap()
        );
        let outside = temp.path().join("outside.jsonl");
        std::fs::write(&outside, "{}\n").unwrap();
        assert!(
            antigravity_transcript_candidate(&root, "conversation-1", Some(&outside)).is_none()
        );
    }

    fn open(root: &Path, prepare: impl FnOnce(&Connection) -> Result<()>) -> Result<ShellOwner> {
        let BootstrapResult::Writable {
            connection,
            ownership,
            ..
        } = startup::open(root, &Uuid::new_v4().to_string())?
        else {
            anyhow::bail!("expected writable database");
        };
        prepare(&connection)?;
        ShellOwner::new(connection, ownership, || Uuid::new_v4().to_string())
    }

    fn fixture() -> Result<tempfile::TempDir> {
        Ok(tempfile::tempdir()?)
    }

    fn seed(db: &Connection, rule: &str, protection: &str) -> Result<()> {
        db.execute(
            "INSERT INTO preferences VALUES ('egress.rule', ?, 1), ('egress.protection', ?, 1)",
            [rule, protection],
        )?;
        Ok(())
    }

    fn sample(family: Family, ip: &str) -> (EgressSample, Exit) {
        let exit = Exit {
            ip: ip.into(),
            country: "US".into(),
        };
        let (api, login) = family.hosts();
        let pair = HostPair::new(
            family,
            HostSample::success(api, exit.clone()),
            HostSample::success(login, exit.clone()),
        );
        (EgressSample::new([(family, pair)].into()), exit)
    }

    #[test]
    fn egress_inherits_electron_preferences_and_keeps_changes_on_restart() -> Result<()> {
        let root = fixture()?;
        let stored = json!({
            "mode": "ip",
            "baselines": {
                "anthropic": {"ip":"203.0.113.1","country":"US"},
                "openai": {"ip":"203.0.113.2","country":"JP"},
                "chatgpt-subscription": {"ip":"203.0.113.3","country":"GB"},
                "google": {"ip":"203.0.113.4","country":"DE"}
            }
        });
        let mut owner = open(root.path(), |db| seed(db, &stored.to_string(), "false"))?;
        assert_eq!(serde_json::to_value(owner.egress().rule())?, stored);
        assert!(!owner.egress().protection_enabled());
        let (sample, new_exit) = sample(Family::Anthropic, "203.0.113.10");
        owner.apply_egress_sample(sample)?;
        assert_eq!(serde_json::to_value(owner.egress().rule())?, stored);
        owner.set_egress_rule_mode(RuleMode::Country)?;
        owner.set_egress_protection(true)?;
        owner.accept_egress_baseline(Family::Anthropic)?;
        let mut expected = stored;
        expected["mode"] = json!("country");
        expected["baselines"]["anthropic"] = serde_json::to_value(new_exit)?;
        drop(owner);

        let mut owner = open(root.path(), |_| Ok(()))?;
        assert_eq!(serde_json::to_value(owner.egress().rule())?, expected);
        assert!(owner.egress().protection_enabled());
        let rows = owner.connection.prepare(
            "SELECT value_json, updated_at FROM preferences WHERE key IN ('egress.rule', 'egress.protection') ORDER BY key",
        )?.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, "true");
        assert_eq!(serde_json::from_str::<Value>(&rows[1].0)?, expected);
        assert!(rows.iter().all(|(_, updated_at)| *updated_at > 1));
        owner.set_egress_rule_mode(RuleMode::Ip)?;
        owner.set_egress_protection(false)?;
        drop(owner);

        let owner = open(root.path(), |_| Ok(()))?;
        expected["mode"] = json!("ip");
        assert_eq!(serde_json::to_value(owner.egress().rule())?, expected);
        assert!(!owner.egress().protection_enabled());
        Ok(())
    }

    #[test]
    fn egress_recovers_corrupt_preferences_and_persists_the_first_baseline() -> Result<()> {
        let root = fixture()?;
        let mut owner = open(root.path(), |db| seed(db, "{invalid", "\"false\""))?;
        assert_eq!(owner.egress().rule(), &EgressRule::default());
        assert!(owner.egress().protection_enabled());
        owner.set_egress_protection(true)?;
        assert_eq!(
            owner.connection.query_row(
                "SELECT value_json FROM preferences WHERE key = 'egress.protection'",
                [],
                |row| row.get::<_, String>(0),
            )?,
            "true",
        );
        let (sample, exit) = sample(Family::Google, "203.0.113.5");
        owner.apply_egress_sample(sample.clone())?;
        owner.connection.execute(
            "UPDATE preferences SET updated_at = 1 WHERE key = 'egress.rule'",
            [],
        )?;
        owner.apply_egress_sample(sample)?;
        assert_eq!(
            owner.connection.query_row(
                "SELECT updated_at FROM preferences WHERE key = 'egress.rule'",
                [],
                |row| row.get::<_, i64>(0),
            )?,
            1,
        );
        drop(owner);

        let owner = open(root.path(), |_| Ok(()))?;
        assert_eq!(owner.egress().rule().mode, RuleMode::Country);
        assert_eq!(
            owner.egress().rule().baselines,
            [(Family::Google, exit)].into()
        );
        assert!(owner.egress().protection_enabled());
        Ok(())
    }

    #[test]
    fn egress_ignores_invalid_fields_and_does_not_write_in_read_only_mode() -> Result<()> {
        let root = fixture()?;
        let rule = json!({
            "mode": false,
            "baselines": {
                "anthropic": {"ip":0,"country":"US"},
                "openai": {"ip":"203.0.113.2","country":""},
                "chatgpt-subscription": ["203.0.113.3","GB"],
                "google": {"ip":"203.0.113.4","country":"DE","ignored":true},
                "unknown": {"ip":"203.0.113.9","country":"US"}
            }
        });
        let mut owner = open(root.path(), |db| seed(db, &rule.to_string(), "false"))?;
        assert_eq!(
            serde_json::to_value(owner.egress().rule())?,
            json!({"mode":"country","baselines":{"google":{"ip":"203.0.113.4","country":"DE"}}}),
        );
        owner.connection.pragma_update(None, "query_only", true)?;
        let (sample, _) = sample(Family::Anthropic, "203.0.113.8");
        owner.apply_egress_sample(sample)?;
        owner.accept_egress_baseline(Family::Anthropic)?;
        owner.set_egress_rule_mode(RuleMode::Ip)?;
        owner.set_egress_protection(true)?;
        assert_eq!(owner.egress().rule().mode, RuleMode::Ip);
        assert!(owner.egress().protection_enabled());
        drop(owner);

        let owner = open(root.path(), |_| Ok(()))?;
        assert_eq!(owner.egress().rule().mode, RuleMode::Country);
        assert_eq!(owner.egress().rule().baselines.len(), 1);
        assert!(!owner.egress().protection_enabled());
        assert_eq!(
            owner.connection.query_row(
                "SELECT COUNT(*) FROM preferences WHERE key LIKE 'egress.%' AND updated_at = 1",
                [],
                |row| row.get::<_, i64>(0),
            )?,
            2,
        );
        Ok(())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod provider_tests {
    use super::*;
    use matou_native_core::{
        pty::ShellLaunch,
        startup::{self, BootstrapResult},
    };
    use matou_native_terminal::TerminalOptions;
    use std::{
        fs,
        io::{Read, Write},
        net::TcpStream,
        os::unix::fs::PermissionsExt,
        thread,
    };

    fn work_state(owner: &ShellOwner, session: &str) -> Result<(String, i64)> {
        Ok(owner.connection.query_row(
            "SELECT work_status, version FROM sessions WHERE id=?",
            [session],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    }

    fn notification_count(owner: &ShellOwner) -> Result<i64> {
        Ok(owner.connection.query_row(
            "SELECT COUNT(*) FROM domain_events WHERE event_type='agent.notification'",
            [],
            |row| row.get(0),
        )?)
    }

    fn assert_provider_work_status(owner: &mut ShellOwner, scope: &Scope) -> Result<()> {
        let session = &scope.session_id;
        let mut events = Vec::new();
        let status_write_count = |owner: &ShellOwner| -> Result<i64> {
            Ok(owner.connection.query_row(
                "SELECT COUNT(*) FROM command_deduplication WHERE command_type='session.work-status'",
                [],
                |row| row.get(0),
            )?)
        };
        let initial_status_writes = status_write_count(owner)?;
        let hook = |event, message| {
            let payload =
                json!({"hook_event_name": event, "message": message, "session_id": "first-id"});
            Observation::parse(payload.as_object().unwrap())
        };
        let submit = |owner: &mut ShellOwner, events: &mut Vec<OwnerEvent>| {
            owner.apply(
                WorkerEvent {
                    session_id: session.clone(),
                    run_id: scope.run_id.clone(),
                    event: SessionEvent::InputSubmitted(Instant::now()),
                },
                events,
            );
        };
        submit(owner, &mut events);
        assert!(owner.claude_checking_input(session));
        assert_eq!(work_state(owner, session)?.0, "idle");
        owner.expire_claude_input(Instant::now() + CLAUDE_SUBMISSION_GUARD);
        assert!(!owner.claude_checking_input(session));
        submit(owner, &mut events);
        owner.apply_hook(scope.clone(), hook("UserPromptSubmit", ""), &mut events);
        assert!(!owner.claude_checking_input(session));
        let running = work_state(owner, session)?;
        assert_eq!(running.0, "running");
        submit(owner, &mut events);
        assert_eq!(work_state(owner, session)?, running);
        let stale_at = Instant::now() - Duration::from_millis(1);
        submit(owner, &mut events);
        owner.apply_hook_at(scope.clone(), hook("Stop", ""), stale_at, &mut events);
        assert_eq!(work_state(owner, session)?, running);

        owner.apply_hook(scope.clone(), hook("Stop", ""), &mut events);
        assert_eq!(work_state(owner, session)?.0, "idle");
        submit(owner, &mut events);
        owner.apply_hook(scope.clone(), hook("PreToolUse", ""), &mut events);
        assert_eq!(work_state(owner, session)?.0, "running");
        owner.apply_hook(scope.clone(), hook("Stop", ""), &mut events);
        let idle = work_state(owner, session)?;
        assert_eq!(idle.0, "idle");
        owner.apply_hook(scope.clone(), hook("Stop", ""), &mut events);
        owner.apply_hook(scope.clone(), hook("PostToolUse", ""), &mut events);
        assert_eq!(work_state(owner, session)?, idle);
        owner.apply_hook(scope.clone(), hook("PermissionRequest", ""), &mut events);
        assert_eq!(work_state(owner, session)?.0, "needs-input");
        owner.apply_hook(scope.clone(), hook("Notification", "Finished"), &mut events);
        assert_eq!(work_state(owner, session)?.0, "idle");
        owner.apply_hook(
            scope.clone(),
            hook("Notification", "Awaiting input"),
            &mut events,
        );
        let waiting = work_state(owner, session)?;
        assert_eq!(waiting.0, "needs-input");
        owner.apply_hook_at(
            scope.clone(),
            hook("PostToolUse", ""),
            stale_at,
            &mut events,
        );
        assert_eq!(work_state(owner, session)?, waiting);

        owner
            .connection
            .execute("UPDATE sessions SET archived_at=1 WHERE id=?", [session])?;
        let archived = work_state(owner, session)?;
        let before_archive_hook = notification_count(owner)?;
        owner.apply_hook(scope.clone(), hook("Notification", "Done"), &mut events);
        assert_eq!(work_state(owner, session)?, archived);
        assert_eq!(notification_count(owner)?, before_archive_hook);
        owner.connection.execute(
            "UPDATE sessions SET archived_at=NULL, work_status='error' WHERE id=?",
            [session],
        )?;
        let error = work_state(owner, session)?;
        for (event, message) in [
            ("Stop", ""),
            ("Notification", "Done"),
            ("Notification", "Waiting"),
            ("PermissionRequest", ""),
            ("PreToolUse", ""),
            ("PostToolUse", ""),
        ] {
            owner.apply_hook(scope.clone(), hook(event, message), &mut events);
            assert_eq!(work_state(owner, session)?, error);
        }
        submit(owner, &mut events);
        owner.apply_hook(scope.clone(), hook("UserPromptSubmit", ""), &mut events);
        assert_eq!(work_state(owner, session)?.0, "running");
        let committed_statuses: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                OwnerEvent::Domain(commit) => commit.result["workStatus"].as_str(),
                _ => None,
            })
            .collect();
        assert_eq!(
            committed_statuses,
            [
                "running",
                "idle",
                "running",
                "idle",
                "needs-input",
                "idle",
                "needs-input",
                "running",
            ]
        );
        assert_eq!(
            status_write_count(owner)? - initial_status_writes,
            committed_statuses.len() as i64
        );

        let (reply, result) = mpsc::channel();
        owner.send(
            session,
            WorkerCommand::Write {
                bytes: vec![b'\n'],
                origin: InputOrigin::User,
                reply,
            },
        )?;
        result.recv_timeout(Duration::from_secs(5))??;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !owner.shells[session].ended && Instant::now() < deadline {
            owner.poll(Duration::from_millis(25))?;
        }
        let exited = work_state(owner, session)?;
        assert_eq!(exited.0, "exited");
        let before_exit_hook = notification_count(owner)?;
        owner.apply_hook(scope.clone(), hook("Stop", ""), &mut events);
        owner.apply_hook(scope.clone(), hook("PostToolUse", ""), &mut events);
        assert_eq!(work_state(owner, session)?, exited);
        assert_eq!(notification_count(owner)?, before_exit_hook);
        Ok(())
    }

    fn assert_claude_waiting_recovery(
        owner: &mut ShellOwner,
        session: &str,
        post: impl Fn(&str, &str) -> Result<()>,
        append: impl Fn(Value) -> Result<()>,
    ) -> Result<()> {
        let mut events = Vec::new();
        post("Notification", "Awaiting input")?;
        owner.poll_provider_hooks(&mut events);
        let waiting = work_state(owner, session)?;
        assert_eq!(waiting.0, "needs-input");
        owner.poll_provider_hooks(&mut events);
        assert_eq!(work_state(owner, session)?, waiting);

        // The fixture only posts a provider hook. No PTY input is submitted.
        post("PostToolUse", "")?;
        owner.poll_provider_hooks(&mut events);
        assert_eq!(work_state(owner, session)?.0, "running");

        events.clear();
        post("Notification", "Awaiting input")?;
        post("PreToolUse", "")?;
        owner.poll_provider_hooks(&mut events);
        assert_eq!(work_state(owner, session)?.0, "running");
        assert_eq!(
            events
                .iter()
                .filter_map(|event| match event {
                    OwnerEvent::Domain(commit) => commit.result["workStatus"].as_str(),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            ["needs-input", "running"]
        );

        post("PostToolUse", "")?;
        post("PermissionRequest", "")?;
        owner.poll_provider_hooks(&mut events);
        let permission = work_state(owner, session)?;
        assert_eq!(permission.0, "needs-input");
        let waiting_since = owner.shells[session]
            .hook
            .as_ref()
            .unwrap()
            .claude_waiting_since_ms
            .context("permission notice time")?;
        let assistant = |timestamp, sidechain| {
            json!({
                "type": "assistant", "sessionId": "first-id", "timestamp": timestamp,
                "isSidechain": sidechain,
                "message": {"role": "assistant", "content": [{"type": "text", "text": "Continuing"}]}
            })
        };
        append(assistant(waiting_since - 1.0, false))?;
        append(assistant(waiting_since + 1.0, true))?;
        owner.observe_claude_transcript(session, &mut events);
        owner.poll_provider_hooks(&mut events);
        assert_eq!(work_state(owner, session)?, permission);

        append(assistant(waiting_since + 1.0, false))?;
        owner.observe_claude_transcript(session, &mut events);
        owner.poll_provider_hooks(&mut events);
        assert_eq!(work_state(owner, session)?.0, "running");

        post("Stop", "")?;
        owner.poll_provider_hooks(&mut events);
        assert_eq!(work_state(owner, session)?.0, "idle");
        Ok(())
    }

    #[test]
    fn fork_identity_is_scoped_to_the_child_run_and_must_be_new() -> Result<()> {
        let root = tempfile::tempdir()?;
        let BootstrapResult::Writable {
            mut connection,
            ownership,
            ..
        } = startup::open(root.path(), "fork-generation")?
        else {
            anyhow::bail!("expected writable database");
        };
        hierarchy::bootstrap_window(
            &mut connection,
            &command("bootstrap".into(), "window.bootstrap", "fixture".into()),
            &hierarchy::BootstrapWindowInput {
                window_id: "window".into(),
                default_root_directory: root.path().to_string_lossy().into(),
                default_name: "Workspace".into(),
                now: 1,
            },
            &HierarchyIds {
                workspace_id: "workspace".into(),
                execution_context_id: "context".into(),
                task_id: "task".into(),
                scene_id: "scene".into(),
                session_id: "source".into(),
                root_node_id: "node".into(),
                mount_id: "mount".into(),
            },
            "默认",
            1,
        )?;
        connection.execute_batch(
            r#"UPDATE sessions SET kind='claude-code', work_status='running' WHERE id='source';
             INSERT INTO provider_bindings (id, session_id, provider, provider_session_id, resume_state,
                                            metadata_json, created_at, updated_at, validated_at)
             VALUES ('source-binding', 'source', 'claude-code', 'source-id', 'available',
                     '{"canFork":true}', 2, 2, 2);
             INSERT INTO session_graph_summaries (session_id, latest_lines_json, updated_at)
             VALUES ('source', '["source summary"]', 2);
             INSERT INTO sessions (id, task_id, execution_context_id, kind, status, title, cwd,
                                   work_status, created_at, updated_at, last_activity_at)
               SELECT 'parent', task_id, execution_context_id, kind, 'running', 'Parent', cwd,
                      'running', created_at, updated_at, last_activity_at FROM sessions WHERE id='source';
             INSERT INTO scene_nodes (id, scene_id, parent_node_id, kind, ordinal, created_at)
               SELECT 'parent-node', scene_id, parent_node_id, kind, ordinal + 1, created_at
               FROM scene_nodes WHERE id = (SELECT scene_node_id FROM session_mounts WHERE session_id = 'source');
             INSERT INTO session_mounts (id, scene_id, scene_node_id, session_id, created_at)
             VALUES ('parent-mount', 'scene', 'parent-node', 'parent', 2);
             INSERT INTO provider_bindings (id, session_id, provider, provider_session_id, resume_state,
                                            metadata_json, created_at, updated_at, validated_at)
             VALUES ('parent-binding', 'parent', 'claude-code', 'parent-id', 'available',
                     '{"canFork":true}', 2, 2, 2);
             INSERT INTO session_relation_events (event_id, relation_id, operation, task_id,
                                                   from_session_id, to_session_id, relation_kind, command_id, occurred_at)
             VALUES ('parent-event', 'parent-relation', 'created', 'task',
                     'source', 'parent', 'derived-from', 'fixture', 2);
             INSERT INTO session_relations_current (relation_id, task_id, from_session_id, to_session_id,
                                                    relation_kind, created_at, updated_at, source_event_sequence)
             VALUES ('parent-relation', 'task', 'source', 'parent', 'derived-from', 2, 2, last_insert_rowid());"#,
        )?;
        let mut owner =
            ShellOwner::new(connection, ownership, || uuid::Uuid::new_v4().to_string())?;
        let source = owner.session("source")?.unwrap();
        let authority = owner.claude_binding("source")?.unwrap();
        let executable = root.path().join("test-provider");
        fs::write(&executable, "#!/bin/sh\nread -r line\nexit 23\n")?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
        let create =
            |owner: &mut ShellOwner, label: &str, placement| -> Result<canvas::ForkSessionInput> {
                let input = canvas::ForkSessionInput {
                    window_id: "window".into(),
                    scene_id: "scene".into(),
                    source_session_id: "source".into(),
                    expected_binding_id: None,
                    placement,
                    name: label.into(),
                    worktree_mode: canvas::ForkWorktreeMode::Current,
                    submission_key: label.into(),
                    now: 3,
                };
                let created = owner.create_fork_child(
                    &command(
                        format!("create-{label}"),
                        "hierarchy.fork-session",
                        label.into(),
                    ),
                    &input,
                    &canvas::CanvasIds {
                        scene_id: "scene".into(),
                        session_id: label.into(),
                        root_node_id: format!("{label}-node"),
                        secondary_node_id: format!("{label}-split"),
                        mount_id: format!("{label}-mount"),
                        relation_id: format!("{label}-relation"),
                    },
                    &canvas::CanvasMessages {
                        new_canvas: "",
                        duplicate_scene_name: "",
                        workspace_path_invalid: "",
                        detached_session_must_return: "",
                    },
                )?;
                assert_eq!(created["sessionId"], label);
                Ok(input)
            };
        let spawn = |owner: &mut ShellOwner,
                     label: &str,
                     placement,
                     expected_source: &str|
         -> Result<Scope> {
            create(owner, label, placement)?;
            let target = owner.pending_claude_fork(label)?.unwrap();
            let plan = matou_native_core::provider_launch::prepare_claude_fork(
                root.path(),
                root.path(),
                &target.metadata,
                &target.source_id,
                [(
                    "MATOU_CLAUDE_COMMAND".into(),
                    executable.clone().into_os_string(),
                )]
                .into(),
                80,
                24,
            )?;
            assert_eq!(
                plan.launch.argv,
                ["--resume", expected_source, "--fork-session"]
            );
            owner.launch_claude_fork(
                label.into(),
                TerminalOptions::new(80, 24, 7, 14),
                plan,
                target.source_id,
                LaunchActivity::Record,
            )?;
            Ok(Scope {
                profile: LaunchProfile::ClaudeCode,
                session_id: label.into(),
                run_id: owner.shells[label].run_id.clone(),
                generation: owner.generation.clone(),
                expected_id: None,
                fork_source_id: Some(expected_source.into()),
            })
        };
        let observation = |event, id| {
            let payload = json!({"hook_event_name": event, "session_id": id});
            Observation::parse(payload.as_object().unwrap())
        };
        let mut events = Vec::new();
        use canvas::ForkPlacement::{Child, Peer, Sibling};
        let rejected = spawn(&mut owner, "rejected", Child, "source-id")?;
        owner.apply_hook(
            rejected.clone(),
            observation("SessionEnd", "source-id"),
            &mut events,
        );
        owner.apply_hook(
            rejected.clone(),
            observation("unknown", "source-id"),
            &mut events,
        );
        assert!(owner.waiting_for_provider_restore("rejected"));
        assert!(owner.claude_binding("rejected")?.is_none());
        owner.apply_hook(
            rejected.clone(),
            observation("SessionStart", "source-id"),
            &mut events,
        );
        owner.apply_hook(
            rejected.clone(),
            observation("SessionStart", "other-id"),
            &mut events,
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, OwnerEvent::ProviderIdentity(value)
            if value["result"] == "fork-failed" && value["forkError"] == FORK_SOURCE_IDENTITY))
        );
        assert!(owner.claude_binding("rejected")?.is_none());
        assert_eq!(work_state(&owner, "rejected")?.0, "error");

        for (label, placement, expected_source) in [
            ("sibling-rejected", Sibling, "parent-id"),
            ("peer-rejected", Peer, "source-id"),
        ] {
            let scope = spawn(&mut owner, label, placement, expected_source)?;
            owner.apply_hook(
                scope.clone(),
                observation("SessionStart", expected_source),
                &mut events,
            );
            owner.apply_hook(scope, observation("SessionStart", "other-id"), &mut events);
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event, OwnerEvent::ProviderIdentity(value)
                if value["sessionId"] == label && value["result"] == "fork-failed"
                   && value["forkError"] == FORK_SOURCE_IDENTITY))
            );
            assert!(owner.claude_binding(label)?.is_none());
            assert_eq!(work_state(&owner, label)?.0, "error");
        }

        let timeout = spawn(&mut owner, "timeout", Child, "source-id")?;
        owner
            .shells
            .get_mut("timeout")
            .unwrap()
            .hook
            .as_mut()
            .unwrap()
            .deadline = Some(Instant::now());
        owner.poll_provider_hooks(&mut events);
        owner.apply_hook(
            timeout,
            observation("SessionStart", "too-late"),
            &mut events,
        );
        assert!(owner.claude_binding("timeout")?.is_none());
        assert_eq!(work_state(&owner, "timeout")?.0, "error");
        assert!(
            events
                .iter()
                .any(|event| matches!(event, OwnerEvent::ProviderIdentity(value)
            if value["sessionId"] == "timeout" && value["forkError"] == FORK_IDENTITY_TIMEOUT))
        );

        let early = spawn(&mut owner, "early-exit", Child, "source-id")?;
        let (reply, result) = mpsc::channel();
        owner.send(
            "early-exit",
            WorkerCommand::Write {
                bytes: vec![b'\n'],
                origin: InputOrigin::User,
                reply,
            },
        )?;
        result.recv_timeout(Duration::from_secs(5))??;
        let deadline = Instant::now() + Duration::from_secs(5);
        while owner
            .shells
            .get("early-exit")
            .is_some_and(|shell| !shell.ended)
            && Instant::now() < deadline
        {
            events.extend(owner.poll(Duration::from_millis(25))?);
        }
        assert!(events.iter().any(|event| matches!(event, OwnerEvent::ProviderIdentity(value)
            if value["runId"] == early.run_id && value["forkError"].as_str().is_some_and(|error| error.contains("code 23")))));
        assert!(owner.claude_binding("early-exit")?.is_none());

        let never_started = create(&mut owner, "start-failure", Child)?;
        assert!(owner.fail_claude_fork("start-failure", "executable unavailable")?);
        let same = owner.create_fork_child(
            &command(
                "repeat-failed".into(),
                "hierarchy.fork-session",
                "repeat".into(),
            ),
            &never_started,
            &canvas::CanvasIds {
                scene_id: String::new(),
                root_node_id: String::new(),
                secondary_node_id: String::new(),
                session_id: String::new(),
                mount_id: String::new(),
                relation_id: String::new(),
            },
            &canvas::CanvasMessages {
                new_canvas: "",
                duplicate_scene_name: "",
                workspace_path_invalid: "",
                detached_session_must_return: "",
            },
        )?;
        assert_eq!(same["sessionId"], "start-failure");
        assert_eq!(same["stage"], "failed");
        assert_eq!(same["error"], "executable unavailable");
        assert!(owner.claude_binding("start-failure")?.is_none());
        assert_eq!(owner.session("source")?.unwrap(), source);
        let after = owner.claude_binding("source")?.unwrap();
        assert_eq!(
            (after.id, after.provider_session_id, after.metadata),
            (
                authority.id,
                authority.provider_session_id,
                authority.metadata
            )
        );
        assert_eq!(
            owner.connection.query_row(
                "SELECT latest_lines_json FROM session_graph_summaries WHERE session_id='source'",
                [],
                |row| row.get::<_, String>(0)
            )?,
            r#"["source summary"]"#,
        );

        let confirmed = spawn(&mut owner, "confirmed", Child, "source-id")?;
        // The child owns its launch after acceptance, even if its source is removed.
        owner.remove_session_branch(
            &command(
                "remove-source".into(),
                "hierarchy.remove-session-branch",
                "source".into(),
            ),
            &cards::RemoveSessionBranchInput {
                window_id: "window".into(),
                scene_id: "scene".into(),
                session_id: "source".into(),
                scope: cards::RemoveScope::NodeOnly,
                now: 4,
            },
            4,
        )?;
        owner.apply_hook(
            Scope {
                generation: "stale".into(),
                ..confirmed.clone()
            },
            observation("SessionStart", "stale-id"),
            &mut events,
        );
        assert!(owner.claude_binding("confirmed")?.is_none());
        owner.apply_hook(
            confirmed.clone(),
            observation("SessionStart", "child-id"),
            &mut events,
        );
        owner.apply_hook(confirmed, observation("Stop", "source-id"), &mut events);
        assert_eq!(
            owner
                .claude_binding("confirmed")?
                .unwrap()
                .provider_session_id,
            "child-id"
        );
        assert_eq!(
            owner.connection.query_row(
                "SELECT COUNT(*) FROM provider_bindings WHERE session_id='confirmed'",
                [],
                |row| row.get::<_, i64>(0)
            )?,
            1,
        );
        assert_eq!(
            owner.connection.query_row(
                "SELECT stage FROM session_fork_intents WHERE session_id='confirmed'",
                [],
                |row| row.get::<_, String>(0)
            )?,
            "succeeded",
        );
        assert_eq!(
            owner.claude_binding("source")?.unwrap().provider_session_id,
            "source-id"
        );
        owner.shutdown()?;
        Ok(())
    }

    #[test]
    fn verified_promotion_records_a_queued_identity_before_the_child_exit() -> Result<()> {
        let root = tempfile::tempdir()?;
        let BootstrapResult::Writable {
            mut connection,
            ownership,
            ..
        } = startup::open(root.path(), "promotion-generation")?
        else {
            anyhow::bail!("expected writable database");
        };
        let session = "promoted-session";
        hierarchy::bootstrap_window(
            &mut connection,
            &command("bootstrap".into(), "window.bootstrap", "fixture".into()),
            &hierarchy::BootstrapWindowInput {
                window_id: "window".into(),
                default_root_directory: root.path().to_string_lossy().into(),
                default_name: "Workspace".into(),
                now: 1,
            },
            &HierarchyIds {
                workspace_id: "workspace".into(),
                execution_context_id: "context".into(),
                task_id: "task".into(),
                scene_id: "scene".into(),
                session_id: session.into(),
                root_node_id: "node".into(),
                mount_id: "mount".into(),
            },
            "默认",
            1,
        )?;
        let executable = root.path().join("test-provider");
        fs::write(&executable, "#!/bin/sh\nread -r line\nexit 24\n")?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
        let mut owner =
            ShellOwner::new(connection, ownership, || uuid::Uuid::new_v4().to_string())?;
        owner.set_shell_launch_directory(session, &root.path().to_string_lossy())?;
        owner.promote_shell_to_agent(session, LaunchProfile::ClaudeCode)?;
        let run = owner.launch_promoted_claude(
            session,
            TerminalOptions::new(80, 24, 7, 14),
            matou_native_core::provider_launch::ClaudeLaunch {
                launch: ShellLaunch {
                    profile: LaunchProfile::ClaudeCode,
                    executable,
                    argv: Vec::new(),
                    cwd: root.path().to_owned(),
                    data_root: root.path().to_owned(),
                    inherited_env: Default::default(),
                    env: Default::default(),
                    cols: 80,
                    rows: 24,
                },
                provider_config_id: "fixture-config".into(),
                model: "fixture-model".into(),
                permission_mode: "default".into(),
                assigned_role: None,
                exact_model: false,
                effort: None,
                clear_assignment_environment: false,
                gateway: None,
                gateway_refresh: None,
                subscription_settings: None,
                subscription_role: None,
            },
        )?;
        assert_eq!(
            owner.egress().status().session_families.get(session),
            Some(&vec![Family::Anthropic])
        );
        let registration = &owner.shells[session].hook.as_ref().unwrap()._registration;
        let settings: Value = serde_json::from_slice(&fs::read(&registration.settings_path)?)?;
        let url = url::Url::parse(
            settings["hooks"]["UserPromptSubmit"][0]["hooks"][0]["url"]
                .as_str()
                .unwrap(),
        )?;
        let post = |identity: &str| -> Result<()> {
            let mut socket = TcpStream::connect(("127.0.0.1", url.port().unwrap()))?;
            socket.set_read_timeout(Some(Duration::from_secs(3)))?;
            let body =
                json!({"hook_event_name": "UserPromptSubmit", "session_id": identity}).to_string();
            write!(
                socket,
                "POST {} HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
                url.path(),
                body.len()
            )?;
            let mut response = String::new();
            socket.read_to_string(&mut response)?;
            assert!(response.starts_with("HTTP/1.1 200"));
            Ok(())
        };

        owner.begin_promotion_process_check(session)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !owner.shells[session].promotion_verified() {
            ensure!(Instant::now() < deadline, "check did not pass");
            thread::sleep(Duration::from_millis(2));
        }
        // Keep the owner from polling until the real child exit is also queued.
        post("recoverable-conversation")?;
        assert!(owner.claude_binding(session)?.is_none());
        let (reply, written) = mpsc::channel();
        owner.send(
            session,
            WorkerCommand::Write {
                bytes: b"\r".to_vec(),
                origin: InputOrigin::User,
                reply,
            },
        )?;
        written.recv_timeout(Duration::from_secs(5))??;
        let mut queued = Vec::new();
        loop {
            let event = owner.receive.recv_timeout(Duration::from_secs(5))?;
            let exit = matches!(event.event, SessionEvent::SavedExit { .. });
            queued.push(event);
            if exit {
                break;
            }
        }
        post("too-late-conversation")?;
        let mut events = Vec::new();
        for event in queued {
            owner.apply(event, &mut events);
        }
        assert!(owner.finish_promotion_startup(session, &run)?);
        assert!(events.iter().any(|event| matches!(event,
            OwnerEvent::ProviderIdentity(value) if value["reason"] == "retired-run")));
        assert_eq!(owner.runs(session)?[0].exit_code, Some(24));
        owner.shutdown()?;
        drop(owner);
        let reopened = startup::open_read_only(&root.path().join("matou.sqlite"))?;
        let binding = sessions::claude_binding(&reopened, session)?.context("durable binding")?;
        assert_eq!(binding.provider_session_id, "recoverable-conversation");
        assert!(binding.resumable);
        Ok(())
    }

    #[test]
    fn current_provider_run_alone_can_project_identity() -> Result<()> {
        let root = tempfile::tempdir()?;
        let cwd = root.path().join("workspace");
        fs::create_dir(&cwd)?;
        let git = |path: &Path, args: &[&str]| -> Result<()> {
            let output = std::process::Command::new("git")
                .current_dir(path)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(args)
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(())
        };
        git(&cwd, &["init", "--quiet", "--initial-branch=main"])?;
        git(
            &cwd,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "commit",
                "--allow-empty",
                "-m",
                "Initial commit",
            ],
        )?;
        git(&cwd, &["worktree", "add", "-b", "linked", "../linked"])?;
        let linked_cwd = root.path().join("linked");
        let config_root = root.path().join("claude");
        let projects = config_root.join("projects/project-bucket");
        fs::create_dir_all(&projects)?;
        fs::create_dir(cwd.join(".claude"))?;
        fs::write(
            config_root.join("settings.json"),
            r#"{"hooks":{"Stop":[],"PreToolUse":[]},"mcpServers":{"global":{},"shared":{}}}"#,
        )?;
        fs::write(
            cwd.join(".claude/settings.local.json"),
            r#"{"hooks":{"Stop":[],"SessionStart":[]},"mcpServers":{"local":{},"shared":{}}}"#,
        )?;
        let BootstrapResult::Writable {
            mut connection,
            ownership,
            ..
        } = startup::open(root.path(), "runtime-generation")?
        else {
            anyhow::bail!("expected writable database");
        };
        let session = "provider-session";
        hierarchy::bootstrap_window(
            &mut connection,
            &command("bootstrap".into(), "window.bootstrap", "fixture".into()),
            &hierarchy::BootstrapWindowInput {
                window_id: "window".into(),
                default_root_directory: cwd.to_string_lossy().into(),
                default_name: "Workspace".into(),
                now: 1,
            },
            &HierarchyIds {
                workspace_id: "workspace".into(),
                execution_context_id: "context".into(),
                task_id: "task".into(),
                scene_id: "scene".into(),
                root_node_id: "node".into(),
                session_id: session.into(),
                mount_id: "mount".into(),
            },
            "默认",
            1,
        )?;
        connection.execute(
            "UPDATE sessions SET kind='claude-code', cwd=?, work_status='needs-input' WHERE id=?",
            params![cwd.to_string_lossy(), session],
        )?;
        let mut owner =
            ShellOwner::new(connection, ownership, || uuid::Uuid::new_v4().to_string())?;
        owner.connection.execute(
            "INSERT INTO execution_context_git_states
                (execution_context_id, repository_root, state, branch, dirty, updated_at)
             VALUES ('context', ?, 'ready', 'main', 1, 1)",
            [cwd.to_str().unwrap()],
        )?;
        owner.connection.execute(
            "UPDATE sessions SET cwd=? WHERE id=?",
            params![linked_cwd.to_str().unwrap(), session],
        )?;
        let graph = owner.graph("scene", Some("window"))?;
        assert_eq!(graph["nodes"][0]["environment"]["path"], json!(cwd));
        assert_eq!(
            graph["nodes"][0]["git"],
            json!({"cwd": linked_cwd, "state": "ready", "branch": "linked", "dirty": false}),
        );
        git(&linked_cwd, &["checkout", "--detach", "HEAD"])?;
        let graph = owner.graph("scene", Some("window"))?;
        let git_state = &graph["nodes"][0]["git"];
        assert!(git_state.get("branch").is_none());
        assert!(matches!(
            git_state["detachedHead"].as_str().map(str::len),
            Some(40 | 64)
        ));
        owner.connection.execute(
            "UPDATE sessions SET cwd=? WHERE id=?",
            params![root.path().to_str().unwrap(), session],
        )?;
        let graph = owner.graph("scene", Some("window"))?;
        assert_eq!(
            graph["nodes"][0]["git"],
            json!({"cwd": root.path(), "state": "unavailable", "dirty": false}),
        );
        owner.connection.execute(
            "UPDATE sessions SET cwd=? WHERE id=?",
            params![cwd.to_str().unwrap(), session],
        )?;
        let executable = root.path().join("test-provider");
        assert_eq!(
            owner.notification_scene_id("window", session)?.as_deref(),
            Some("scene")
        );
        assert_eq!(
            owner.notification_scene_id("window", "missing-session")?,
            None
        );
        fs::write(
            &executable,
            "#!/bin/sh\nprintf 'provider output before identity\\n'\nread -r line\n",
        )?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
        let plan = || matou_native_core::provider_launch::ClaudeLaunch {
            launch: ShellLaunch {
                profile: LaunchProfile::ClaudeCode,
                executable: executable.clone(),
                argv: Vec::new(),
                cwd: cwd.clone(),
                data_root: root.path().to_owned(),
                inherited_env: Default::default(),
                env: [(
                    "CLAUDE_CONFIG_DIR".into(),
                    config_root.clone().into_os_string(),
                )]
                .into(),
                cols: 80,
                rows: 24,
            },
            provider_config_id: "fixture-config".into(),
            model: "fixture-model".into(),
            permission_mode: "default".into(),
            assigned_role: None,
            exact_model: false,
            effort: None,
            clear_assignment_environment: false,
            gateway: None,
            gateway_refresh: None,
            subscription_settings: None,
            subscription_role: None,
        };
        let terminal = TerminalOptions::new(80, 24, 7, 14);
        let blocked_directory = root.path().join("provider-hooks");
        fs::write(&blocked_directory, "")?;
        let failure = owner
            .launch_claude(
                session.into(),
                terminal,
                plan(),
                None,
                LaunchActivity::Record,
            )
            .unwrap_err();
        assert!(failure.downcast_ref::<HookSetup>().is_some());
        assert!(!owner.has_shell_run(session)?);
        fs::remove_file(blocked_directory)?;
        owner.launch_claude(
            session.into(),
            terminal,
            plan(),
            None,
            LaunchActivity::Record,
        )?;
        assert!(
            owner
                .launch_claude(
                    session.into(),
                    terminal,
                    plan(),
                    None,
                    LaunchActivity::Record
                )
                .is_err()
        );
        let scope = Scope {
            profile: LaunchProfile::ClaudeCode,
            session_id: session.into(),
            run_id: owner.shells[session].run_id.clone(),
            generation: owner.generation.clone(),
            expected_id: None,
            fork_source_id: None,
        };
        let observation = |event, identity: Option<&str>| {
            let payload = json!({"hook_event_name": event, "session_id": identity});
            Observation::parse(payload.as_object().unwrap())
        };
        let mut events = Vec::new();
        for (event, id) in [
            ("SessionEnd", Some("end-id")),
            ("unknown", Some("statusline-id")),
            ("UserPromptSubmit", None),
            ("Stop", None),
        ] {
            owner.apply_hook(scope.clone(), observation(event, id), &mut events);
        }
        assert_eq!(notification_count(&owner)?, 0);
        let count = |owner: &ShellOwner| {
            owner
                .connection
                .query_row("SELECT COUNT(*) FROM provider_bindings", [], |row| {
                    row.get::<_, i64>(0)
                })
        };
        assert_eq!(count(&owner)?, 0);
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], OwnerEvent::ProviderIdentity(value)
                         if value["reason"] == "missing-identity"));
        owner.apply_output(session, "dropped terminal text", &[], &mut events);
        assert!(!owner.summaries.contains_key(session));
        owner
            .shells
            .get_mut(session)
            .unwrap()
            .hook
            .as_mut()
            .unwrap()
            .deadline = Some(Instant::now());
        owner.poll_provider_hooks(&mut events);
        assert!(
            matches!(&events[1], OwnerEvent::ProviderIdentity(value) if value["result"] == "timed-out")
        );
        let registration = &owner.shells[session].hook.as_ref().unwrap()._registration;
        let config: Value = serde_json::from_slice(&fs::read(&registration.settings_path)?)?;
        let url = url::Url::parse(
            config["hooks"]["UserPromptSubmit"][0]["hooks"][0]["url"]
                .as_str()
                .unwrap(),
        )?;
        let post_payload = |mut payload: Value| -> Result<()> {
            let mut socket = TcpStream::connect(("127.0.0.1", url.port().unwrap()))?;
            socket.set_read_timeout(Some(Duration::from_secs(3)))?;
            payload["session_id"] = json!("first-id");
            let body = payload.to_string();
            write!(
                socket,
                "POST {} HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
                url.path(),
                body.len()
            )?;
            let mut response = String::new();
            socket.read_to_string(&mut response)?;
            assert!(response.starts_with("HTTP/1.1 200"));
            Ok(())
        };
        let post = |event: &str, message: &str| {
            post_payload(json!({"hook_event_name": event, "message": message}))
        };
        thread::scope(|threads| -> Result<()> {
            let first = threads.spawn(|| post("UserPromptSubmit", ""));
            let second = threads.spawn(|| post("UserPromptSubmit", ""));
            first.join().unwrap()?;
            second.join().unwrap()?;
            Ok(())
        })?;
        owner.poll_provider_hooks(&mut events);
        assert_eq!(count(&owner)?, 1);
        assert_eq!(
            owner.connection.query_row(
                "SELECT COUNT(*) FROM domain_events WHERE event_type='provider-binding.recorded'",
                [],
                |row| row.get::<_, i64>(0),
            )?,
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, OwnerEvent::ProviderIdentity(value)
            if value["result"] == "confirmed"))
                .count(),
            1
        );
        owner.apply_output(session, "accepted terminal text", &[], &mut events);
        assert_eq!(owner.summaries[session].raw, "accepted terminal text");
        let first_path = projects.join("first-id.jsonl");
        let append = |row: Value| -> Result<()> {
            let mut file = fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(&first_path)?;
            writeln!(file, "{row}")?;
            Ok(())
        };
        let hook_with_transcript = |event| {
            let payload = json!({"hook_event_name": event, "session_id":"first-id", "transcript_path":first_path,
                "cwd":cwd, "tool_use_id":"read", "tool_name":"Read"});
            let mut observation = Observation::parse(payload.as_object().unwrap());
            observation.hud_payload = Some(payload);
            observation
        };
        append(
            json!({"type":"user","sessionId":"first-id","message":{"role":"user",
            "content":"<system-reminder>internal instructions</system-reminder>"}}),
        )?;
        append(
            json!({"type":"user","sessionId":"different-id","message":{"role":"user","content":"Wrong conversation"}}),
        )?;
        append(
            json!({"type":"user","sessionId":"first-id","message":{"role":"user",
            "content":[{"type":"text","text":"请接手  Matou 原生迁移"}]}}),
        )?;
        owner.apply_hook(
            scope.clone(),
            hook_with_transcript("UserPromptSubmit"),
            &mut events,
        );
        assert_eq!(
            owner.session(session)?.unwrap().title,
            "请接手 Matou 原生迁移"
        );
        let graph = owner.graph("scene", Some("window"))?;
        assert_eq!(graph["nodes"][0]["title"], "请接手 Matou 原生迁移");
        assert_eq!(graph["nodes"][0]["git"]["branch"], "main");
        append(json!({"type":"summary","summary":"Transcript summary"}))?;
        owner
            .shells
            .get_mut(session)
            .unwrap()
            .hook
            .as_mut()
            .unwrap()
            .claude_transcript_poll = Some(Instant::now());
        owner.poll_claude_transcripts(&mut events, true);
        assert_eq!(owner.session(session)?.unwrap().title, "Transcript summary");
        append(json!({"type":"ai-title","aiTitle":"Native migration"}))?;
        append(json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","id":"read","name":"Read"},
            {"type":"tool_use","id":"agent","name":"Agent","input":{"name":"Reviewer"}},
            {"type":"tool_use","id":"agent-2","name":"Agent","input":{"name":"Verifier"}},
        ]}}))?;
        append(
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"read"}]}}),
        )?;
        owner.apply_hook(
            scope.clone(),
            hook_with_transcript("PostToolUse"),
            &mut events,
        );
        owner.observe_claude_transcript(session, &mut events);
        assert_eq!(owner.session(session)?.unwrap().title, "Native migration");
        let hud = owner.agent_hud(session, root.path())?;
        assert_eq!(hud["hud"]["defaultAccountUsage"], false);
        assert_eq!(hud["hud"]["gitCwd"], json!(cwd));
        assert_eq!(hud["hud"]["gitBranch"], "main");
        assert!(hud["hud"]["gitDetachedHead"].is_null());
        assert_eq!(hud["hud"]["toolCounts"], json!([{"name":"Read","count":1}]));
        assert_eq!(hud["hud"]["subagentCount"], 2);
        assert_eq!(hud["hud"]["configCounts"]["mcps"], 3);
        assert_eq!(
            hud["hud"]["mcpServerNames"],
            json!(["global", "local", "shared"])
        );
        assert_eq!(hud["hud"]["configCounts"]["hooks"], 3);
        assert_eq!(
            hud["hud"]["configCounts"]["hookNames"],
            json!(["PreToolUse", "SessionStart", "Stop"])
        );
        owner.set_session_title(session, Some("My card"))?;
        append(json!({"type":"custom-title","customTitle":"New provider title"}))?;
        owner.observe_claude_transcript(session, &mut events);
        let card = owner.session(session)?.unwrap();
        assert_eq!(card.title, "My card");
        assert_eq!(card.provider_title.as_deref(), Some("New provider title"));

        assert_claude_waiting_recovery(&mut owner, session, post, append)?;

        // An idle notification must stay silent on the same HTTP path as the
        // preceding completion. Explicit prompts must still reach the card.
        let waiting_since = |owner: &ShellOwner| {
            owner.shells[session]
                .hook
                .as_ref()
                .unwrap()
                .claude_waiting_since_ms
        };
        let before_stop = notification_count(&owner)?;
        post("Stop", "Finished")?;
        owner.poll_provider_hooks(&mut events);
        let idle = work_state(&owner, session)?;
        assert_eq!(idle.0, "idle");
        assert_eq!(waiting_since(&owner), None);
        let completed_notices = notification_count(&owner)?;
        assert_eq!(completed_notices, before_stop + 1);
        for mut payload in [
            json!({"notification_type": " Idle_Prompt ", "message": "Claude is waiting for your input"}),
            json!({"notificationType": "auth_success", "message": "Login successful"}),
            json!({"message": "Claude is waiting for your input"}),
        ] {
            payload["hook_event_name"] = json!("Notification");
            post_payload(payload)?;
            owner.poll_provider_hooks(&mut events);
            assert_eq!(work_state(&owner, session)?, idle);
            assert_eq!(waiting_since(&owner), None);
            assert_eq!(notification_count(&owner)?, completed_notices);
            assert_eq!(
                owner.agent_hud(session, root.path())?["hud"]["taskStatus"],
                "idle"
            );
        }
        for (notification_type, message, kind, body) in [
            (
                "elicitation_dialog",
                "请选择一个选项",
                "waiting",
                "请选择一个选项",
            ),
            (
                "permission_prompt",
                "",
                "permission",
                "Claude requires approval",
            ),
        ] {
            let before_prompt = notification_count(&owner)?;
            post_payload(json!({
                "hook_event_name": "Notification", "notification_type": notification_type,
                "message": message,
            }))?;
            owner.poll_provider_hooks(&mut events);
            assert_eq!(work_state(&owner, session)?.0, "needs-input");
            assert_eq!(
                owner.agent_hud(session, root.path())?["hud"]["taskStatus"],
                "needs-input"
            );
            assert!(waiting_since(&owner).is_some());
            assert_eq!(notification_count(&owner)?, before_prompt + 1);
            let event: String = owner.connection.query_row(
                "SELECT payload_json FROM domain_events WHERE event_type='agent.notification' ORDER BY seq DESC LIMIT 1",
                [],
                |row| row.get(0),
            )?;
            let event: Value = serde_json::from_str(&event)?;
            assert_eq!(event["event"]["eventType"], kind);
            assert_eq!(event["event"]["body"], body);
            post("Stop", "Finished")?;
            owner.poll_provider_hooks(&mut events);
        }

        assert_provider_work_status(&mut owner, &scope)?;
        owner.retire_sessions(&[session.into()]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while owner.has_shell_worker(session) && Instant::now() < deadline {
            owner.poll(Duration::from_millis(25))?;
        }
        assert!(!owner.has_shell_worker(session));
        let mut default_login = plan();
        default_login.provider_config_id = "anthropic-official".into();
        default_login.launch.env = [
            ("HOME".into(), root.path().as_os_str().to_owned()),
            (
                "ANTHROPIC_BASE_URL".into(),
                "https://api.anthropic.com".into(),
            ),
        ]
        .into();
        owner.provider_environment = Some(Default::default());
        owner.launch_claude(
            session.into(),
            terminal,
            default_login,
            None,
            LaunchActivity::Record,
        )?;
        assert_eq!(
            owner.agent_hud(session, root.path())?["hud"]["defaultAccountUsage"],
            false
        );
        let current = Scope {
            run_id: owner.shells[session].run_id.clone(),
            ..scope.clone()
        };
        let stop = |id| observation("Stop", Some(id));
        let before = work_state(&owner, session)?;
        let previous_notifications = notification_count(&owner)?;
        let start_event = events.len();
        owner.apply_hook(current.clone(), stop("current-id"), &mut events);
        assert_eq!(
            owner.agent_hud(session, root.path())?["hud"]["defaultAccountUsage"],
            true
        );
        assert!(owner.provider_allows_derivation(session));
        assert_eq!(work_state(&owner, session)?, before);
        assert_eq!(notification_count(&owner)?, previous_notifications + 1);
        let (seq, payload, command_id, request_hash): (i64, String, String, String) =
            owner.connection.query_row(
                "SELECT seq, payload_json, domain_events.command_id, request_hash
                 FROM domain_events JOIN command_deduplication USING (command_id)
                 WHERE event_type='agent.notification' AND workspace_id='workspace'
                   AND task_id='task' AND session_id=? AND aggregate_id=?
                   AND aggregate_type='session' AND schema_version=1
                   AND json_extract(payload_json, '$.runId')=?
                   AND command_type='agent.notification.publish'",
                params![session, session, current.run_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
        let payload: Value = serde_json::from_str(&payload)?;
        assert_eq!(
            payload,
            json!({
                "targetSessionId": session, "runId": current.run_id, "provider": "claude-code",
                "event": {
                    "eventType": "completed", "title": "Claude Code", "subtitle": "Completed",
                    "body": "Claude session completed", "sound": true, "cooldownKey": "Stop",
                },
            })
        );
        assert!(events[start_event..].iter().any(|event| matches!(event,
            OwnerEvent::Domain(commit) if commit.first_event_sequence == Some(seq)
                && commit.last_event_sequence == Some(seq))));
        let duplicate = sessions::publish_claude_notification(
            &mut owner.connection,
            &command(command_id, "agent.notification.publish", request_hash),
            session,
            &current.run_id,
            &current.generation,
            payload["event"].clone(),
            now(),
        )?;
        assert!(duplicate.replayed);
        assert_eq!(duplicate.first_event_sequence, Some(seq));
        append(json!({"type":"custom-title","customTitle":"Retired run title"}))?;
        owner.apply_hook(scope, hook_with_transcript("Stop"), &mut events);
        let card = owner.session(session)?.unwrap();
        assert_eq!(card.title, "My card");
        assert_eq!(card.provider_title.as_deref(), Some("New provider title"));
        owner.apply_hook(
            Scope {
                generation: "old-generation".into(),
                ..current.clone()
            },
            stop("current-id"),
            &mut events,
        );
        assert_eq!(work_state(&owner, session)?, before);
        assert_eq!(notification_count(&owner)?, previous_notifications + 1);
        assert_eq!(count(&owner)?, 2);
        assert!(
            matches!(events.last(), Some(OwnerEvent::ProviderIdentity(value)) if value["reason"] == "retired-run")
        );
        let at = now() - 270_000;
        let payload = json!({
            "session_id": "current-id", "timestamp": at, "context_window":{
                "context_window_size": 200000, "current_usage":{
                    "input_tokens": 35000, "output_tokens": 10000,
                    "cache_read_input_tokens": 130000, "cache_creation_input_tokens": 0
                }
            }
        });
        let mut statusline = Observation::parse(payload.as_object().unwrap());
        statusline.statusline = true;
        statusline.hud_payload = Some(payload);
        owner.apply_hook(current.clone(), statusline, &mut events);
        let hud = owner.agent_hud(session, root.path())?;
        assert_eq!(hud["hud"]["contextPercent"], 88.0);
        assert_eq!(hud["hud"]["contextUsedTokens"], 175000);

        let compact = json!({
            "session_id": "current-id", "hook_event_name": "SessionStart",
            "source": "compact", "prompt_id": "fixture-compact"
        });
        let complete = || {
            let mut observation = Observation::parse(compact.as_object().unwrap());
            observation.hud_payload = Some(compact.clone());
            observation
        };
        owner.apply_hook(current.clone(), complete(), &mut events);
        owner.apply_hook(current.clone(), complete(), &mut events);
        let after_context_reminders = notification_count(&owner)?;
        assert_eq!(after_context_reminders, previous_notifications + 1);

        owner.retire_sessions(&[session.into()]);
        owner.apply_hook(current, stop("current-id"), &mut events);
        assert_eq!(work_state(&owner, session)?, before);
        assert_eq!(notification_count(&owner)?, after_context_reminders);
        let deadline = Instant::now() + Duration::from_secs(5);
        while owner.has_shell_worker(session) && Instant::now() < deadline {
            owner.poll(Duration::from_millis(25))?;
        }
        let binding = owner
            .claude_binding(session)?
            .context("existing provider binding")?;
        assert!(binding.resumable);
        owner.launch_claude(
            session.into(),
            terminal,
            plan(),
            Some(&binding),
            LaunchActivity::Record,
        )?;
        let resume = Scope {
            profile: LaunchProfile::ClaudeCode,
            session_id: session.into(),
            run_id: owner.shells[session].run_id.clone(),
            generation: owner.generation.clone(),
            expected_id: Some(binding.provider_session_id.clone()),
            fork_source_id: None,
        };
        assert_eq!(resume.expected_id.as_deref(), Some("current-id"));
        assert!(owner.waiting_for_provider_restore(session));
        assert!(!owner.can_launch_provider(session));
        let last = events.len();
        for event in ["SessionEnd", "unknown"] {
            owner.apply_hook(
                resume.clone(),
                observation(event, Some("wrong-id")),
                &mut events,
            );
        }
        assert_eq!(events.len(), last);
        owner.apply_hook(
            Scope {
                generation: "old-generation".into(),
                ..resume.clone()
            },
            observation("SessionStart", Some("current-id")),
            &mut events,
        );
        assert!(
            matches!(events.last(), Some(OwnerEvent::ProviderIdentity(event))
            if event["reason"] == "retired-run")
        );
        owner
            .shells
            .get_mut(session)
            .unwrap()
            .hook
            .as_mut()
            .unwrap()
            .deadline = Some(Instant::now());
        owner.poll_provider_hooks(&mut events);
        assert!(!owner.waiting_for_provider_restore(session));
        assert!(!owner.provider_allows_derivation(session));
        assert!(
            matches!(events.last(), Some(OwnerEvent::ProviderIdentity(event))
            if event["result"] == "timed-out"
                && event["restoreState"] == "none"
                && event["provider"] == "claude-code"
                && event["sessionId"] == session
                && event["runId"] == resume.run_id
                && event["providerSessionId"] == "current-id")
        );
        owner.apply_hook(
            resume.clone(),
            observation("SessionStart", Some("current-id")),
            &mut events,
        );
        assert!(owner.provider_allows_derivation(session));
        assert_eq!(
            owner.claude_binding(session)?.unwrap().restore_state,
            "none"
        );
        // Once the targeted run confirmed its identity, a later foreign hook is
        // rejected without retiring the active session or mutating its binding.
        owner.apply_hook(
            resume.clone(),
            observation("Stop", Some("CURRENT-ID")),
            &mut events,
        );
        assert!(owner.provider_allows_derivation(session));
        assert_eq!(count(&owner)?, 2);
        assert_eq!(notification_count(&owner)?, after_context_reminders);
        assert_eq!(
            owner.claude_binding(session)?.unwrap().restore_state,
            "none"
        );
        assert!(
            matches!(events.last(), Some(OwnerEvent::ProviderIdentity(event))
            if event["reason"] == "unexpected-child-identity")
        );

        // Before confirmation, a mismatched identity still retires the restore run.
        owner.retire_sessions(&[session.into()]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while owner.has_shell_worker(session) && Instant::now() < deadline {
            owner.poll(Duration::from_millis(25))?;
        }
        let binding = owner
            .claude_binding(session)?
            .context("confirmed binding")?;
        owner.launch_claude(
            session.into(),
            terminal,
            plan(),
            Some(&binding),
            LaunchActivity::Record,
        )?;
        let unconfirmed = Scope {
            profile: LaunchProfile::ClaudeCode,
            session_id: session.into(),
            run_id: owner.shells[session].run_id.clone(),
            generation: owner.generation.clone(),
            expected_id: Some(binding.provider_session_id.clone()),
            fork_source_id: None,
        };
        owner.apply_hook(
            unconfirmed.clone(),
            observation("Stop", Some("CURRENT-ID")),
            &mut events,
        );
        assert!(!owner.provider_allows_derivation(session));
        assert_eq!(count(&owner)?, 2);
        assert_eq!(notification_count(&owner)?, after_context_reminders);
        assert_eq!(
            owner.claude_binding(session)?.unwrap().restore_state,
            "failed"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while owner.has_shell_worker(session) && Instant::now() < deadline {
            owner.poll(Duration::from_millis(25))?;
        }
        assert!(owner.can_launch_provider(session));
        owner.apply_hook(
            unconfirmed,
            observation("Stop", Some("current-id")),
            &mut events,
        );
        assert!(
            matches!(events.last(), Some(OwnerEvent::ProviderIdentity(event))
            if event["reason"] == "retired-run")
        );

        assert!(owner.change_claude_restore(session, ClaudeRestore::Retry)?);
        assert!(!owner.change_claude_restore(session, ClaudeRestore::Retry)?);
        let binding = owner.claude_binding(session)?.context("retried binding")?;
        fs::write(&executable, "#!/bin/sh\nexit 23\n")?;
        owner.launch_claude(
            session.into(),
            terminal,
            plan(),
            Some(&binding),
            LaunchActivity::Record,
        )?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut failure_seen = false;
        while owner.has_shell_worker(session) && Instant::now() < deadline {
            for event in owner.poll(Duration::from_millis(25))? {
                if let OwnerEvent::ProviderIdentity(event) = event
                    && event["result"] == "restore-failed"
                {
                    assert_eq!(event["providerSessionId"], "current-id");
                    assert_eq!(event["restoreError"], "provider resume exited with code 23");
                    failure_seen = true;
                }
            }
        }
        assert!(failure_seen);
        assert!(owner.can_launch_provider(session));
        owner.shutdown()?;
        assert!(
            fs::read_dir(root.path().join("provider-hooks"))?
                .next()
                .is_none()
        );
        Ok(())
    }
}

#[cfg(test)]
mod status_version_tests {
    use super::*;

    #[test]
    fn claude_terminal_records_must_belong_to_the_current_main_turn() {
        let mut cancelled = json!({"type":"user","rowSource":"harness","timestamp":150,
            "message":{"content":[{"text":"[Request interrupted by user for tool use]"}]}});
        assert!(claude_turn_ended(&cancelled, Some(100.), Some(120.)));
        assert!(!claude_turn_ended(&cancelled, Some(160.), Some(120.)));
        assert!(!claude_turn_ended(&cancelled, Some(100.), Some(160.)));
        cancelled["rowSource"] = Value::Null;
        assert!(!claude_turn_ended(&cancelled, Some(100.), Some(120.)));
        let mut failed = json!({"type":"assistant","isApiErrorMessage":true,
            "timestamp":150,"message":{"model":"<synthetic>"}});
        assert!(claude_turn_ended(&failed, Some(100.), None));
        assert!(!claude_turn_ended(&failed, None, None));
        failed["isSidechain"] = json!(true);
        assert!(!claude_turn_ended(&failed, Some(100.), None));
    }

    #[test]
    fn picker_requires_stable_compatible_version() {
        for v in ["2.1.348","2.1.349"] {assert!(claude_picker_candidate(v))}
        for v in ["2.1.347","2.1.349-rc1","2.2.0","3.0.0","2.1.0348",""] {
            assert!(!claude_picker_candidate(v));
        }
    }

    #[test]
    fn claude_status_versions_cover_supported_builds() {
        assert!(claude_status_version_supported("2.1.346"));
        assert!(claude_status_version_supported("2.1.337"));
        assert!(claude_status_version_supported("2.1.337 (Claude Code)"));
        assert!(claude_status_version_supported("2.2.0"));
        assert!(!claude_status_version_supported("2.1.336"));
        assert!(!claude_status_version_supported("2.0.99"));
        assert!(!claude_status_version_supported("1.9.9"));
        assert!(!claude_status_version_supported("unknown"));
    }

    #[cfg(all(unix, feature = "conversation-fake"))]
    #[test]
    fn resumed_claude_card_serves_local_transcript_and_draft_edits_before_worker_ready() -> Result<()>
    {
        use crate::conversation::{
            claude::ClaudeLaunch,
            history::{HistoryResult, ReplayPosition, ReplayRequest, ReplayScope},
            launch::ConversationLaunchPlan,
        };
        use super::switch_fixture::SwitchFixture;
        use std::ffi::{OsStr, OsString};

        const RESUME_ID: &str = "aa000000-0000-4000-8000-000000000001";
        let mut fixture = SwitchFixture::new()?;
        let card_id = fixture.card().to_owned();
        let root = fixture.path().canonicalize()?;
        fixture.change_kind("claude-code")?;
        fixture.insert_resumable_binding("claude-code", RESUME_ID)?;
        fixture.disable_conversation_fixtures();
        fixture.owner.composer_v1 = true;
        fixture.owner.restore_verification_v1 = true;
        fixture.owner.data_root = Some(root.clone());
        ConversationMode::enforce_conversation_only(&root)?;

        // Before Inspect runs, frame-0 graph projection must already classify the card as UI Conversation.
        assert_eq!(
            fixture
                .owner
                .projected_card_conversation_mode(&root, &card_id),
            (ConversationMode::Conversation, false)
        );

        let session_cwd = PathBuf::from(fixture.owner.session(&card_id)?.unwrap().cwd);
        let canonical_cwd = session_cwd.canonicalize()?;
        let claude_config = session_cwd.clone();
        let projects_root = claude_config.join("projects");
        std::fs::create_dir_all(&projects_root)?;
        let project_name: String = canonical_cwd
            .to_string_lossy()
            .chars()
            .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
            .collect();
        let project_dir = projects_root.join(project_name);
        std::fs::create_dir_all(&project_dir)?;
        let transcript_lines = [
            json!({
                "type": "user",
                "cwd": session_cwd.to_string_lossy(),
                "sessionId": RESUME_ID,
                "message": { "role": "user", "content": "之前的历史提问" }
            }),
            json!({
                "type": "assistant",
                "cwd": session_cwd.to_string_lossy(),
                "sessionId": RESUME_ID,
                "message": { "role": "assistant", "content": "立即可见的历史回答", "stop_reason": "end_turn" }
            }),
        ];
        std::fs::write(
            project_dir.join(format!("{RESUME_ID}.jsonl")),
            format!("{}\n{}\n", transcript_lines[0], transcript_lines[1]),
        )?;

        // Hold the fake Claude subprocess behind a gate file so Inspect happens strictly before Ready.
        let gate_file = root.join("allow-claude-ready");
        let delayed_wrapper = root.join("delayed-claude.sh");
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude");
        let fake_sh = fixtures.join("fake-claude.sh");
        let fake_cjs = fixtures.join("fake-claude.cjs");
        let node = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join("node"))
            .find(|file| file.is_file())
            .expect("node binary");
        std::fs::write(
            &delayed_wrapper,
            format!(
                "#!/bin/sh\nwhile [ ! -f '{}' ]; do /bin/sleep 0.02; done\nexec /bin/sh '{}' \"$@\"\n",
                gate_file.display(),
                fake_sh.display()
            ),
        )?;

        let launch = ClaudeLaunch {
            executable: PathBuf::from("/bin/sh"),
            args: vec![delayed_wrapper.into_os_string()],
            inherit_env: false,
            env: [
                ("MATOU_FIXTURE_SCENARIO", OsStr::new("restore")),
                ("MATOU_FIXTURE_LOG", root.join("claude-frames.jsonl").as_os_str()),
                ("MATOU_FIXTURE_NODE", node.as_os_str()),
                ("MATOU_FIXTURE_SCRIPT", fake_cjs.as_os_str()),
                ("MATOU_FIXTURE_SETTING", OsStr::new("fixture-setting")),
                ("ANTHROPIC_BASE_URL", OsStr::new("https://fixture.invalid")),
                ("ANTHROPIC_AUTH_TOKEN", OsStr::new("fixture-token")),
                ("ANTHROPIC_API_KEY", OsStr::new("fixture-key")),
                ("CLAUDE_CONFIG_DIR", claude_config.as_os_str()),
            ]
            .into_iter()
            .map(|(k, v)| (OsString::from(k), v.to_owned()))
            .collect(),
        };
        fixture.owner.restore_test_plan = Some(ConversationLaunchPlan::Claude {
            launch,
            settings: Value::Null,
            resume_id: Some(RESUME_ID.to_owned()),
            reserved_id: None,
            subscriptions: None,
        });

        // 1. Inspect returns HistoryBinding(generation = 0) immediately while RestoreStatus::Checking is locked.
        let initial_updates = fixture
            .owner
            .apply_conversation_action(&root, &card_id, ConversationAction::Inspect)?;
        let eager_binding = initial_updates
            .iter()
            .find_map(|update| match update {
                ConversationUpdate::HistoryBinding(binding) => Some(binding.clone()),
                _ => None,
            })
            .expect("eager local HistoryBinding on frame 0");
        assert_eq!(eager_binding.generation, 0);
        assert_eq!(eager_binding.session_id, RESUME_ID);
        assert!(eager_binding.read_on_mount);
        assert!(initial_updates.iter().any(|u| matches!(
            u,
            ConversationUpdate::Restore(RestoreStatus::Checking)
        )));
        assert!(fixture.owner.conversation_cards[&card_id].gate.locked());

        // 2. Timeline replay succeeds immediately while worker is still cold-booting.
        let request = ReplayRequest {
            id: 1,
            scope: ReplayScope::Timeline {
                snapshot: eager_binding.snapshot.clone(),
            },
            position: ReplayPosition::Latest,
        };
        assert!(fixture
            .owner
            .read_replay(&root, &card_id, request)
            .expect("eager local replay allowed during Checking"));
        let deadline = Instant::now() + Duration::from_secs(3);
        let eager_page = loop {
            let page = fixture
                .owner
                .poll(Duration::from_millis(10))?
                .into_iter()
                .find_map(|event| match event {
                    OwnerEvent::Conversation {
                        update:
                            ConversationUpdate::HistoryResult {
                                result: HistoryResult::Page(page),
                                ..
                            },
                        ..
                    } => Some(page),
                    _ => None,
                });
            if let Some(page) = page {
                break page;
            }
            ensure!(Instant::now() < deadline, "timed out reading eager local history");
        };
        assert_eq!(eager_page.rows.len(), 2);
        assert_eq!(eager_page.rows[0].payload, "之前的历史提问");
        assert_eq!(eager_page.rows[1].payload, "立即可见的历史回答");

        // 3. Typing a draft while RestoreStatus::Checking is locked succeeds without CONVERSATION_NOT_READY.
        let initial_draft = fixture.owner.conversation_cards[&card_id].draft.clone();
        let edit_updates = fixture.owner.apply_conversation_action(
            &root,
            &card_id,
            ConversationAction::EditDraft {
                view: Default::default(),
                request_id: Some(7),
                edits: None,
                generation: initial_draft.generation,
                version: initial_draft.version,
                text: "连接中预先写好的草稿".into(),
                composing: false,
            },
        )?;
        assert!(edit_updates.iter().any(|u| matches!(
            u,
            ConversationUpdate::DraftEdited {
                accepted: true,
                draft,
                ..
            } if draft.text == "连接中预先写好的草稿"
        )));

        // 4. Release the gate so Claude finishes booting; Ready must keep the exact same snapshot UUID & draft!
        std::fs::write(&gate_file, "ok")?;
        let ready_deadline = Instant::now() + Duration::from_secs(5);
        let mut ready_binding = None;
        let mut ready_draft = None;
        while Instant::now() < ready_deadline {
            for event in fixture.owner.poll(Duration::from_millis(15))? {
                if let OwnerEvent::Conversation { update, .. } = event {
                    match update {
                        ConversationUpdate::HistoryBinding(binding) if binding.generation >= 1 => {
                            ready_binding = Some(binding);
                        }
                        ConversationUpdate::Draft(draft) => {
                            ready_draft = Some(draft);
                        }
                        _ => {}
                    }
                }
            }
            if ready_binding.is_some()
                && matches!(
                    fixture.owner.conversation_cards[&card_id].state,
                    EngineState::Ready { .. }
                )
            {
                break;
            }
        }
        let ready_binding = ready_binding.expect("upgraded HistoryBinding on Ready");
        assert_eq!(
            ready_binding.snapshot, eager_binding.snapshot,
            "Ready must reuse the exact snapshot UUID so Desktop does not reset scroll/timeline"
        );
        assert!(ready_binding.generation >= 1);
        assert_eq!(
            ready_draft.expect("Ready draft").text,
            "连接中预先写好的草稿"
        );
        fixture.owner.shutdown()?;
        Ok(())
    }

    #[cfg(all(unix, feature = "conversation-fake"))]
    #[test]
    fn conversation_cards_sync_task_activity_and_publish_attention_notifications() -> Result<()> {
        use super::switch_fixture::SwitchFixture;

        let mut fixture = SwitchFixture::new()?;
        let card_id = fixture.card().to_owned();
        let root = fixture.path().canonicalize()?;
        fixture.change_kind("claude-code")?;
        fixture.owner.data_root = Some(root.clone());
        let task_id: String = fixture.owner.connection.query_row(
            "SELECT task_id FROM sessions WHERE id = ?",
            [&card_id],
            |row| row.get(0),
        )?;
        fixture.owner.connection.execute(
            "UPDATE sessions SET work_status='exited' WHERE id=?",
            [&card_id],
        )?;
        let run_id = "conv-run-activity-1".to_owned();
        sessions::start_run(
            &mut fixture.owner.connection,
            &command("conv-start-1".into(), "session.run-start", "conv:start:1".into()),
            &StartRunInput {
                id: run_id.clone(),
                session_id: card_id.clone(),
                runtime_generation: fixture.owner.generation.clone(),
                pid: None,
                cols: 80,
                rows: 24,
                now: now(),
            },
            now(),
        )?;
        fixture
            .owner
            .open_conversation_card(&root, &card_id, None, false)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let _ = fixture.owner.poll(Duration::from_millis(15))?;
            if matches!(
                fixture.owner.conversation_cards[&card_id].state,
                EngineState::Ready { .. }
            ) {
                break;
            }
        }
        assert!(matches!(
            fixture.owner.conversation_cards[&card_id].state,
            EngineState::Ready { .. }
        ));

        // 1) Initial settled Ready state is synced immediately to task_activity (demo adapter may start waiting or idle).
        let mut card = fixture
            .owner
            .conversation_cards
            .remove(&card_id)
            .expect("card");
        card.conversation_run_id = Some(run_id);
        card.user_submitted_turn = true;
        let idle = EngineState::Ready {
            root_running: false,
            waiting: false,
            idle: true,
            background_tasks: 0,
        };
        let running = EngineState::Ready {
            root_running: true,
            waiting: false,
            idle: false,
            background_tasks: 0,
        };
        let waiting = EngineState::Ready {
            root_running: true,
            waiting: true,
            idle: false,
            background_tasks: 0,
        };
        let mut events = Vec::new();
        card.state = idle;
        fixture.owner.sync_conversation_activity_and_notifications(
            &card_id,
            &mut card,
            EngineState::Starting,
            true,
            &[],
            &mut events,
        );
        let activity = fixture.owner.task_activity()?;
        let row = activity
            .iter()
            .find(|a| a.task_id == task_id)
            .expect("task activity");
        assert_eq!((row.running_count, row.needs_input_count), (0, 0));

        // 2) Entering running sets work_status='running' -> running_count = 1.
        card.state = running;
        events.clear();
        fixture.owner.sync_conversation_activity_and_notifications(
            &card_id,
            &mut card,
            idle,
            false,
            &[],
            &mut events,
        );
        let activity = fixture.owner.task_activity()?;
        let row = activity
            .iter()
            .find(|a| a.task_id == task_id)
            .expect("task activity");
        assert_eq!((row.running_count, row.needs_input_count), (1, 0));

        // 3) Entering approval waiting sets work_status='needs-input' -> needs_input_count = 1 + publishes needs-input notification.
        card.state = waiting;
        let approval_update = ConversationUpdate::Envelope(conversation::EventEnvelope {
            meta: conversation::EventMeta {
                provider: ProviderId::Claude,
                card_id: card_id.clone(),
                session_id: "claude-sess-1".into(),
                generation: 1,
                sequence: 2,
            },
            event: conversation::ConversationEvent::ApprovalRequested {
                request_id: "req-1".into(),
                tool_id: None,
                tool: "Bash".into(),
                input: json!({"command": "node test.js"}),
                options: Vec::new(),
                supports_updated_input: false,
            },
        });
        events.clear();
        fixture.owner.sync_conversation_activity_and_notifications(
            &card_id,
            &mut card,
            running,
            false,
            &[approval_update],
            &mut events,
        );
        let activity = fixture.owner.task_activity()?;
        let row = activity
            .iter()
            .find(|a| a.task_id == task_id)
            .expect("task activity");
        assert_eq!((row.running_count, row.needs_input_count), (0, 1));
        let notif = events
            .iter()
            .find_map(|e| match e {
                OwnerEvent::Domain(c) if c.result["published"] == true => {
                    Some(c.result["agentNotification"].clone())
                }
                _ => None,
            })
            .expect("approval notification");
        assert_eq!(notif["eventType"], "needs-input");
        assert_eq!(notif["operation"], "upsert");
        assert_eq!(notif["body"], "等待审批：Bash");

        // 4) Leaving waiting back to running dismisses waiting notification and moves task back to running_count = 1.
        card.state = running;
        events.clear();
        fixture.owner.sync_conversation_activity_and_notifications(
            &card_id,
            &mut card,
            waiting,
            false,
            &[],
            &mut events,
        );
        let activity = fixture.owner.task_activity()?;
        let row = activity
            .iter()
            .find(|a| a.task_id == task_id)
            .expect("task activity");
        assert_eq!((row.running_count, row.needs_input_count), (1, 0));
        let dismiss = events
            .iter()
            .find_map(|e| match e {
                OwnerEvent::Domain(c) if c.result["published"] == true => {
                    Some(c.result["agentNotification"].clone())
                }
                _ => None,
            })
            .expect("dismiss notification");
        assert_eq!(dismiss["operation"], "dismiss");

        // 5) Completing turn sets work_status='idle' (0 running, 0 needs_input) and publishes completed notification.
        card.state = idle;
        let done_update = ConversationUpdate::Envelope(conversation::EventEnvelope {
            meta: conversation::EventMeta {
                provider: ProviderId::Claude,
                card_id: card_id.clone(),
                session_id: "claude-sess-1".into(),
                generation: 1,
                sequence: 3,
            },
            event: conversation::ConversationEvent::TurnEnded {
                turn_id: "t-1".into(),
                reason: conversation::TurnEndReason::Completed,
                detail: None,
            },
        });
        events.clear();
        fixture.owner.sync_conversation_activity_and_notifications(
            &card_id,
            &mut card,
            running,
            false,
            &[done_update],
            &mut events,
        );
        let activity = fixture.owner.task_activity()?;
        let row = activity
            .iter()
            .find(|a| a.task_id == task_id)
            .expect("task activity");
        assert_eq!((row.running_count, row.needs_input_count), (0, 0));
        let done = events
            .iter()
            .find_map(|e| match e {
                OwnerEvent::Domain(c) if c.result["published"] == true => {
                    Some(c.result["agentNotification"].clone())
                }
                _ => None,
            })
            .expect("completed notification");
        assert_eq!(done["eventType"], "completed");
        assert_eq!(done["operation"], "upsert");
        assert_eq!(done["body"], "回复已完成");

        fixture.owner.conversation_cards.insert(card_id, card);
        fixture.owner.shutdown()?;
        Ok(())
    }
}
