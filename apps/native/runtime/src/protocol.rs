//! Versioned messages for private native parent/child pipes, not the external CLI.
//!
//! This module encodes owned data only. The child and supervisor must check Hello
//! before accepting domain commands when their connection is integrated.
use std::io::{BufReader, Read, Write};

use anyhow::{Result, ensure};
use matou_native_core::provider_launch::{ClaudeRoleAssignment, ClaudeRoleAssignments};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::host::{Command, Event};
pub use crate::conversation::continuation::{AsideIdentity, AsidePhase};

/// Read-only inputs to verify a moved worktree's Git registration.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeRepairQuery {
    pub repository_root: std::path::PathBuf,
    pub isolation_root: std::path::PathBuf,
    pub branch: String,
    pub candidate: std::path::PathBuf,
}

pub const VERSION: u32 = 3;

mod desktop_image;
mod review;
pub use review::{ReviewAccess, ReviewTarget};
pub use desktop_image::{DesktopImage, ImagePreview};
mod goal;
pub use goal::{GoalChoice, GoalDecision, GoalSubmit, GoalInput, GoalPhase, GoalUsage, GoalView, GoalRestartStage};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Key {
    pub connection: u64,
    pub scope: u64,
    pub revision: u64,
    pub source: String,
    pub id: String,
    pub version: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub token: Option<std::ops::Range<usize>>,
    pub key: Key,
    pub args: std::ops::Range<usize>,
    pub consume: std::ops::Range<usize>,
    pub follow_up: bool,
}

impl Binding {
    /// Menu actions leave the draft in place. Their typed form consumes
    /// just the standalone command and never runs a trailing prompt.
    pub fn valid_standalone(&self, text: &str) -> bool {
        let command = match self.key.id.as_str() {
            "acp-usage" => "/usage",
            "claude-plugins" => "/reload-plugins",
            _ => return false,
        };
        if self.follow_up { return false; }
        match &self.token {
            None => self.args == (0..0) && self.consume == (0..0),
            Some(token) => !text.contains(['\r', '\n']) && text.get(token.clone()) == Some(command)
                && text.trim() == command && self.consume == (0..text.len())
                && self.args == (text.len()..text.len()),
        }
    }

    /// ACP /plan is a single model task. It never changes session permissions.
    pub fn antigravity_plan_task<'a>(&self, text: &'a str) -> Option<&'a str> {
        if self.key.id != "acp-plan" || self.follow_up || self.consume != (0..text.len())
            || text.contains(['\n', '\r'])
        { return None; }
        let rest = match &self.token {
            Some(t) if text.get(t.clone()) == Some("/plan") && text[..t.start].trim().is_empty()
                && text[t.end..].starts_with(char::is_whitespace) => &text[t.end..],
            Some(_) => return None,
            None => text,
        };
        let task = rest.trim();
        (self.args == (text.len() - rest.trim_start().len()..text.len())
            && valid_antigravity_plan_task(task)).then_some(task)
    }

    /// A menu-only switch never borrows the ordinary draft. DSH can accept a
    /// task from an explicit /plan command, with its own send confirmation.
    pub fn sends_plan_task(&self) -> bool {
        self.key.id == "session-plan" && self.key.version == "plan-on"
            && self.key.source.starts_with("dsh-plan:") && self.token.is_some() && !self.args.is_empty()
    }

    pub fn valid_plan_switch(&self, text: &str) -> bool {
        if self.follow_up || !matches!(self.key.version.as_str(), "plan-on" | "plan-off") {
            return false;
        }
        let Some(token) = &self.token else {
            return self.args == (0..0) && self.consume == (0..0);
        };
        if text.contains(['\r', '\n']) || text.get(token.clone()) != Some("/plan")
            || !text[..token.start].trim().is_empty() || self.consume != (0..text.len()) {
            return false;
        }
        let rest = &text[token.end..];
        self.args == (text.len() - rest.trim_start().len()..text.len())
            && match self.key.version.as_str() {
                "plan-on" => rest.trim().is_empty() || (self.sends_plan_task()
                    && rest.starts_with(char::is_whitespace) && valid_plan_task(rest.trim())),
                "plan-off" => rest.starts_with(char::is_whitespace) && rest.trim() == "off",
                _ => false,
            }
    }
}

pub(crate) fn valid_antigravity_plan_task(task: &str) -> bool {
    valid_plan_task(task) && task == task.trim()
        && !task.contains(['<', '>'])
        && !task.split_whitespace().any(|w| w.starts_with(['/', '@']))
}

// DSH accepts even "on" as a prompt. Keep control words, flags and chained
// commands out of the task path, including if supplied by a stale menu.
pub(crate) fn valid_plan_task(task: &str) -> bool {
    !task.trim().is_empty() && task.len() <= 16 * 1024
        && !task.chars().any(char::is_control)
        && !task.starts_with(['-', '/'])
        && !matches!(task.split_whitespace().next().unwrap_or_default().to_ascii_lowercase().as_str(),
            "on" | "off" | "status" | "cancel" | "exit")
}

/// The verified ACP command consumes a single prompt after the separator.
pub fn valid_compact_task(task: &str) -> bool {
    !task.trim().is_empty() && task.len() <= 16 * 1024
        && !task.chars().any(char::is_control) && !task.trim_start().starts_with('/')
}

/// Skill expansion is one line. Don't let arguments trigger another native
/// command or mention, or insert markup into the native transcript.
pub fn valid_slash_skill_args(args: &str) -> bool {
    args.len() <= 64 * 1024 && !args.contains(['<', '>']) && !args.chars().any(char::is_control)
        && !args.split_whitespace().any(|word| word.starts_with(['/', '@']))
}

/// Claude advertises server:prompt (MCP), but stream input uses the
/// unambiguous full spelling. Never reconstruct missing separators.
pub fn claude_mcp_prompt(name: &str) -> Option<(&str, &str)> {
    let (server, prompt) = name.strip_prefix("mcp__")?.split_once("__")?;
    let token = |s: &str| !s.is_empty() && s.len() <= 64 && !s.contains("__")
        && !s.starts_with('_') && !s.ends_with('_')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    (token(server) && token(prompt)).then_some((server, prompt))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submit {
    /// True only for a skill token selected from the live menu or explicitly
    /// reselected after restore. Exact matches found during Send are implicit.
    #[serde(default)]
    pub selected_skill_token: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<FeedbackNote>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<GoalDecision>,
    pub op_id: u64,
    pub expected_turn: Option<String>,
    pub generation: String,
    pub version: u64,
    pub binding: Binding,
}

impl Key {
    pub fn is_goal(&self) -> bool {
        matches!(self.id.as_str(), "dsh-goal" | "codex-goal" | "native-goal")
    }
}

impl Submit {
    pub fn controls_goal_readonly(&self) -> bool {
        self.binding.key.is_goal() && self.goal.as_ref().is_some_and(|g| g.choice().independent_control())
    }

    pub fn restarts_goal(&self) -> bool {
        self.binding.key.is_goal() && self.goal.as_ref().is_some_and(|g|
            g.choice().restarts() || matches!(g, GoalDecision::ExtendAndResume(_)))
    }

    pub fn pauses_goal(&self) -> bool {
        self.binding.key.is_goal() && self.goal == Some(GoalDecision::Confirm(GoalChoice::Pause))
    }

    /// For policy controls only, the otherwise unused follow-up bit records
    /// the explicit confirmation click. It never authorizes a task or plan execution.
    pub fn policy_confirmed(&self) -> bool { self.changes_policy() && self.binding.follow_up }

    pub fn confirm_policy(&mut self) {
        if self.changes_policy() { self.binding.follow_up = true; }
    }

    pub fn changes_policy(&self) -> bool {
        matches!(self.binding.key.id.as_str(), "permission-value" | "session-plan")
    }

    pub fn blocks_retry(&self, next: &Self) -> bool {
        let old = &self.binding.key;
        let key = &next.binding.key;
        if old.id != key.id {
            return false;
        }
        if old.is_goal() {
            return old.scope == key.scope && old.version == key.version;
        }
        if matches!(
            old.id.as_str(),
            "model-value" | "effort-value" | "speed-value"
        ) {
            // The owner issues a scope per connection. A catalog repaint can
            // advance its revision without obtaining a fresh provider read.
            return old.scope == key.scope
                && (old.source == key.source || key.revision <= old.revision);
        }
        self.generation == next.generation && self.version == next.version
    }

    pub fn consumes_draft(&self) -> bool {
        self.binding.key.id == "materials"
            || self.binding.token.is_some()
            || !self.binding.consume.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Search {
    pub other: bool,
    /// Opaque id returned by this search, never an editable path.
    #[serde(default)]
    pub directory: Option<String>,
    pub scope: u64,
    pub revision: u64,
    pub seq: u64,
    pub range: std::ops::Range<usize>,
    pub word: String,
    pub generation: String,
    pub version: u64,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Reference {
    pub id: String,
    #[serde(default)]
    pub directory: bool,
    pub label: String,
    pub source: String,
}
/// Coverage of the whole search, including searches with zero displayable rows.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize)]
pub struct ReferenceCoverage {
    pub partial: bool,
    pub more: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum MaterialPick {
    Image(DesktopImage),
    Original(std::path::PathBuf),
    Path(std::path::PathBuf),
    Text {
        path: std::path::PathBuf,
        range: std::ops::Range<usize>,
    },
    Quote {
        source: String,
        other: bool,
        ids: Vec<String>,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum MaterialEdit {
    Preview(#[serde(deserialize_with = "desktop_image::preview")] Vec<MaterialPick>),
    /// An explicit local picker or drop. Only the owner can grant path disclosure.
    ReferenceFiles { revision: u64, paths: Vec<std::path::PathBuf> },
    Confirm(String),
    Cancel(String),
    Page { preview: String, older: bool },
    Inspect,
    Toggle { preview: String, message: String },
    Remove(String),
    Recheck,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaterialRequest {
    pub request_id: u64,
    pub scope: u64,
    pub generation: String,
    pub version: u64,
    pub edit: MaterialEdit,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct MaterialRow {
    pub id: String,
    /// Stable per item while a batch shares a single confirmation button.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_id: Option<String>,
    pub name: String,
    pub kind: String,
    pub count: usize,
    pub bytes: usize,
    pub text: Option<String>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct QuoteChoice {
    pub question: bool,
    pub key: String,
    pub label: String,
    pub selected: bool,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct MaterialView {
    pub request_id: u64,
    pub older: bool,
    pub newer: bool,
    pub choices: Vec<QuoteChoice>,
    pub scope: u64,
    pub generation: String,
    pub version: u64,
    pub destination: String,
    pub rows: Vec<MaterialRow>,
    pub preview: bool,
    pub blocked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DraftAction {
    List,
    Save,
    Queue,
    SteerQueued { id: String, expected_turn: String },
    Take(String),
    Withdraw(String),
    Remove(String),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DraftStatus { Saved, Queued, Sending, Unconfirmed }
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DraftSlot {
    pub id:String,
    pub text:String,
    pub reattach:bool,
    pub status:DraftStatus,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum ComposerAction {
    McpInventory {scope:u64, request_id:u64},
    SyncTitle {scope:u64, ticket:String, title:String},
    ReadChange {scope:u64, request_id:u64, range:ChangeRange},
    SkillText {scope:u64, request_id:u64, skill:Option<(String,String)>},
    Drafts { scope:u64, generation:String, version:u64, action:DraftAction },
    Continuation { scope: u64, action: crate::conversation::continuation::Action },
    Refresh,
    StageArchive { key: Key, request_id: u64, folder: String },
    ViewDiff { scope: u64, revision: u64, request_id: u64 },
    RetryDiscovery { scope: u64, sequence: u64 },
    RefreshCommands { scope: u64 },
    CommandPanel { scope: u64, request_id:u64, input: PanelInput },
    Bind(Submit),
    Material(MaterialRequest),
    Find(Search),
    Select(Search, Key),
    Stop {
        op_id: u64,
        scope: u64,
        revision: u64,
        expected_turn: String,
    },
}
/// A deliberately small projection. Never expose server commands, headers or credentials.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum McpState {
    Configured,
    Connecting,
    Connected,
    SignIn,
    Failed,
    Disabled,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpServer {
    pub name: String,
    pub state: McpState,
    pub tools: Option<usize>,
}

/// Only the active repository, recent commits, and this worker's own
/// completed turns are addressable. No caller-supplied revision expressions.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ChangeRange {
    Unstaged,
    Staged,
    Workspace,
    Branch,
    Commit(String),
    Turn(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangeReport {
    pub range:ChangeRange,
    pub patch:Option<GitPatch>,
    pub version:String,
    pub base:Option<String>,
    pub commits:Vec<(String,String)>,
    pub turns:Vec<String>,
    pub stale:bool,
}

/// A bounded, read-only preview of this card's tracked files. No provider
/// turn, draft data or client-supplied path participates in this request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum GitChanges {
    Patch { unstaged: GitPatch, staged: GitPatch },
    MissingGit,
    NotRepository,
    TimedOut,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitPatch {
    pub text: String,
    pub partial: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum OperationOutcome {
    Usage(SessionUsage),
    McpMissingArguments(u16),
    Rejected,
    Accepted,
    Unknown,
    Applied,
    Mismatch,
    NoHistory,
    CompactionInterrupted,
    CompactedTaskUnknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionUsage {
    /// (Used tokens, context window). A session loaded from disk may
    /// report only the total until the next turn.
    pub context: Option<(u64, u64)>,
    pub tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOptions {
    pub source: String,
    pub option: String,
    pub current: String,
    pub values: Vec<String>,
}

/// Display metadata from the installed agent. An appearance here is never
/// authority to run a command, approve a prompt, or send text to the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandItem {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub panel: bool,
}

/// Inputs allowed by an already-open, revision-bound agent preferences
/// panel. No terminal byte stream or arbitrary prompt is exposed to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PanelInput {
    Open { name: String, sequence: u64 },
    Press { revision: u64, key: PanelKey },
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PanelKey {
    Up,
    Down,
    Left,
    Right,
    Tab,
    Back,
    Choose,
    Space,
    Focus(usize),
    Shortcut {
        key: ShortcutKey,
        control: bool,
        alt: bool,
        shift: bool,
    },
}

/// A key on the shortcut recorder, never an unbounded text/terminal payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShortcutKey {
    Character(char),
    Function(u8),
    Space,
    Tab,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelRow {
    pub label: String,
    pub current: bool,
    pub choice: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelPage {
    #[serde(default)]
    pub capture: bool,
    pub revision: u64,
    pub title: String,
    pub rows: Vec<PanelRow>,
    pub focus: Option<usize>,
    pub hint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PanelState {
    Loading,
    Ready(PanelPage),
    Closed,
    Changed,
    Expired,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandMenu {
    Reading,
    /// Verified prefix of the first menu, while the rest is being read.
    Partial(Vec<CommandItem>),
    Ready(Vec<CommandItem>),
    Unavailable,
}

/// Display only. No executable key, filesystem path, or provider payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Discovery {
    Loading,
    Failed,
    Unsupported,
    Ready(Vec<DiscoveredCommand>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredCommand {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_ticket: Option<String>,
    pub name: String,
    pub source: CommandSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandSource {
    Session, Project, Personal, System, Admin, Skill, AmbiguousSkill, Plugin, McpPrompt,
    ClaudeRename {ticket:String},
    ClaudePlugins { ticket: String },
    AntigravityCompact { revision: u64 },
    AntigravityPlan { revision: u64 },
    AntigravityUsage { revision: u64 },
    DshPlan { active: bool },
    NativeGoal(GoalView),
    DshGoal(GoalView),
    DshFeedback(FeedbackPreview),
    DshArchive { offset: u64 },
}

/// Native feedback authorizes either a local record or the current log
/// prefix. A previous confirmation never covers later session events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackPreview {
    pub include_history: bool,
    pub offset: u64,
}

impl FeedbackPreview {
    pub fn version(self) -> String {
        let scope = if self.include_history { "include-history" } else { "local" };
        format!("{scope}:{}", self.offset)
    }
}

impl Binding {
    /// Only the explicit command can prefill the independent note editor.
    /// The + action must neither read nor consume an existing conversation draft.
    pub fn feedback_text<'a>(&self, draft: &'a str) -> Option<&'a str> {
        if !matches!(self.key.id.as_str(), "dsh-feedback" | "codex-feedback") || self.follow_up {
            return None;
        }
        let Some(range) = &self.token else {
            return (self.args == (0..0) && self.consume == (0..0)).then_some("");
        };
        if self.consume != (0..draft.len()) || draft.get(range.clone())? != "/feedback"
            || !draft[..range.start].trim().is_empty() { return None; }
        let body = &draft[range.end..];
        if !body.is_empty() && !body.starts_with(char::is_whitespace) { return None; }
        let args = body.trim_start();
        (self.args == (draft.len() - args.len()..draft.len())).then_some(args.trim_end())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FeedbackCategory {
    TaskResult, InstructionFollowing, ProductInteraction, ServiceStability,
    ResourceCost, SecurityPrivacyPermission, Other,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedbackNote {
    pub text: String,
    pub category: Option<FeedbackCategory>,
    pub include_history: bool,
}

impl FeedbackNote {
    pub fn valid(&self) -> bool {
        self.text.len() <= 16 * 1024 && !self.text.contains('\0')
            && (self.category.is_some() || !self.text.trim().is_empty())
    }
}

impl std::fmt::Debug for FeedbackNote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FeedbackNote").field("bytes", &self.text.len())
            .field("include_history", &self.include_history).finish_non_exhaustive()
    }
}

pub use matou_native_core::codex_access::CodexProfile;

/// Display facts only. No command, provider path, or write grant crosses the pipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PermissionFact {
    Claude(ClaudeMode),
    Antigravity(AgMode),
    /// Presets whose effective sandbox and approval policy were read back.
    Dsh {
        workspace_write: bool,
        #[serde(default)]
        full_access: bool,
        plan: bool,
    },
    Codex {
        sandbox: SandboxScope,
        approval: ApprovalPolicy,
        reviewer: Reviewer,
        #[serde(default)]
        plan: bool,
    },
}

/// Safety semantics, independent of provider command naming.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyChange { PlanOnly, RestorePlanPermission, Permission, RequiresConfirmation }

impl PolicyChange {
    pub fn dangerous_target(target: &str) -> bool {
        matches!(target, "bypassPermissions" | "danger-full-access" | ":full-access" | ":danger-full-access")
    }
    pub fn requires_confirmation(self) -> bool { self == Self::RequiresConfirmation }
}

impl PermissionFact {
    pub fn policy_change(self, provider: crate::conversation::ProviderId, key_id: &str,
        source: &str, target: &str, prior_permission: Option<Self>) -> Option<PolicyChange>
    {
        use crate::conversation::ProviderId;
        if key_id == "session-plan" {
            return matches!(provider, ProviderId::Codex | ProviderId::Dsh)
                .then_some(self.planning()).flatten()
                .filter(|active| target == if *active { "plan-off" } else { "plan-on" })
                .map(|_| PolicyChange::PlanOnly);
        }
        if key_id != "permission-value" { return None; }
        // Classify the escalation without granting a new executable provider transition.
        if matches!((provider, self, source, target),
            (ProviderId::Antigravity, Self::Antigravity(AgMode::Plan), "plan", "auto"))
        {
            return Some(PolicyChange::RequiresConfirmation);
        }
        let valid = self.allows_permission_transition(provider, source, target)
            || provider == ProviderId::Codex && self.codex_profile().is_some_and(|from|
                from.id() == source && CodexProfile::from_id(target).is_some_and(|to| from != to));
        if !valid { return None; }
        if PolicyChange::dangerous_target(target) { return Some(PolicyChange::RequiresConfirmation); }
        if matches!(provider, ProviderId::Claude | ProviderId::Antigravity) {
            if target == "plan" { return Some(PolicyChange::PlanOnly); }
            if source == "plan" {
                let restored = prior_permission.and_then(|prior| prior.permission_mode_id(provider))
                    .is_some_and(|prior| prior != "plan" && (target == prior
                        || target == "default" && (matches!(prior, "acceptEdits" | "accept-edits" | "bypassPermissions")
                            || provider == ProviderId::Antigravity && prior == "auto")));
                return Some(if restored { PolicyChange::RestorePlanPermission }
                    else { PolicyChange::RequiresConfirmation });
            }
        }
        Some(PolicyChange::Permission)
    }
    /// Identifies a possible preset. The runtime must verify the complete
    /// policy and the list for this connection before exposing a transition.
    pub fn codex_profile(self) -> Option<CodexProfile> {
        let Self::Codex {
            sandbox,
            approval,
            reviewer: Reviewer::User,
            ..
        } = self
        else {
            return None;
        };
        match (sandbox, approval) {
            (SandboxScope::ReadOnly, ApprovalPolicy::OnRequest) => Some(CodexProfile::ReadOnly),
            (
                SandboxScope::Workspace {
                    extra_roots: false,
                    temp: true,
                },
                ApprovalPolicy::OnRequest,
            ) => Some(CodexProfile::Workspace),
            (SandboxScope::Unrestricted, ApprovalPolicy::OnRequest) => {
                Some(CodexProfile::Unrestricted)
            }
            (SandboxScope::Unrestricted, ApprovalPolicy::Never) => Some(CodexProfile::FullAccess),
            _ => None,
        }
    }

    pub fn is_codex_yolo(self) -> bool {
        matches!(
            self,
            Self::Codex {
                sandbox: SandboxScope::Unrestricted,
                approval: ApprovalPolicy::Never,
                ..
            }
        )
    }

    pub fn is_unrestricted(self) -> bool {
        matches!(
            self,
            Self::Claude(ClaudeMode::BypassPermissions)
                | Self::Antigravity(AgMode::BypassPermissions)
                | Self::Dsh {
                    full_access: true,
                    ..
                }
                | Self::Codex {
                    sandbox: SandboxScope::Unrestricted,
                    approval: ApprovalPolicy::Never,
                    ..
                }
        )
    }

    pub fn planning(self) -> Option<bool> {
        match self {
            Self::Dsh { plan, .. } | Self::Codex { plan, .. } => Some(plan),
            _ => None,
        }
    }

    pub fn permission_mode_id(self, provider: crate::conversation::ProviderId) -> Option<&'static str> {
        use crate::conversation::ProviderId;
        match (provider, self) {
            (ProviderId::Claude, Self::Claude(mode)) => Some(mode.as_cli_str()),
            (ProviderId::Dsh, Self::Dsh { full_access: true, .. }) => Some("danger-full-access"),
            (ProviderId::Dsh, Self::Dsh { workspace_write: true, full_access: false, .. }) => {
                Some("workspace-write")
            }
            (ProviderId::Dsh, Self::Dsh { workspace_write: false, full_access: false, .. }) => {
                Some("read-only")
            }
            (ProviderId::Antigravity, Self::Antigravity(mode)) => Some(mode.as_id()),
            (ProviderId::Codex, _) => self.codex_profile().map(CodexProfile::id),
            _ => None,
        }
    }

    pub fn permission_targets(self, provider: crate::conversation::ProviderId) -> &'static [&'static str] {
        use crate::conversation::ProviderId;
        match (provider, self) {
            (ProviderId::Claude, Self::Claude(_)) => {
                &["default", "acceptEdits", "plan", "bypassPermissions"]
            }
            (ProviderId::Dsh, Self::Dsh { .. }) => {
                &["read-only", "workspace-write", "danger-full-access"]
            }
            (ProviderId::Antigravity, Self::Antigravity(_)) => {
                &["default", "accept-edits", "plan", "auto", "bypassPermissions"]
            }
            _ => &[],
        }
    }

    pub fn allows_permission_transition(
        self,
        provider: crate::conversation::ProviderId,
        source: &str,
        target: &str,
    ) -> bool {
        if self.plan_change(provider) == Some((source, target)) {
            return true;
        }
        self.permission_mode_id(provider) == Some(source)
            && source != target
            && self.permission_targets(provider).contains(&target)
    }

    /// Closed session transitions. A display label or a provider string is not a grant.
    pub fn plan_change(self, provider: crate::conversation::ProviderId) -> Option<(&'static str, &'static str)> {
        use crate::conversation::ProviderId;
        match (provider, self) {
            (ProviderId::Dsh, Self::Dsh { full_access: false, workspace_write: true, .. }) => {
                Some(("workspace-write", "read-only"))
            }
            (ProviderId::Dsh, Self::Dsh { full_access: false, workspace_write: false, .. }) => {
                Some(("read-only", "workspace-write"))
            }
            (ProviderId::Codex, Self::Codex {
                sandbox: SandboxScope::ReadOnly, approval, reviewer: Reviewer::User, ..
            }) => match approval {
                ApprovalPolicy::OnRequest => Some(("on-request", "untrusted")),
                ApprovalPolicy::Untrusted => Some(("untrusted", "on-request")),
                ApprovalPolicy::Never => None,
            },
            (ProviderId::Antigravity, Self::Antigravity(AgMode::Default)) => Some(("default", "plan")),
            (ProviderId::Antigravity, Self::Antigravity(AgMode::Plan)) => Some(("plan", "default")),
            (ProviderId::Claude, Self::Claude(ClaudeMode::Default)) => Some(("default", "plan")),
            (ProviderId::Claude, Self::Claude(ClaudeMode::Plan)) => Some(("plan", "default")),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgMode {
    Auto,
    Plan,
    Default,
    AcceptEdits,
    BypassPermissions,
}

impl AgMode {
    pub(crate) fn as_id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Plan => "plan",
            Self::Default => "default",
            Self::AcceptEdits => "accept-edits",
            Self::BypassPermissions => "bypassPermissions",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClaudeMode {
    Default,
    AcceptEdits,
    Plan,
    DontAsk,
    BypassPermissions,
    Auto,
}

impl ClaudeMode {
    pub fn as_cli_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Plan => "plan",
            Self::DontAsk => "dontAsk",
            Self::BypassPermissions => "bypassPermissions",
            Self::Auto => "auto",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SandboxScope {
    ReadOnly,
    Workspace { extra_roots: bool, temp: bool },
    Unrestricted,
    External,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalPolicy {
    OnRequest,
    Untrusted,
    Never,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reviewer {
    User,
    AutoReview,
    Guardian,
}

/// A link to the desktop's in-memory preview. Only the adapter that assigned
/// the user message id can associate its image blocks with this submission.
/// Offsets in the fallback text distinguish literal "[图片]" from real images.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentImages {
    pub generation: u64,
    pub message: String,
    pub positions: Vec<(String, usize)>,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum ComposerUpdate {
    McpInventory {scope:u64, request_id:u64, entries:Option<Vec<McpServer>>},
    TitleSynced {scope:u64,confirmed:bool},
    Change {scope:u64, request_id:u64, result:Option<ChangeReport>},
    SkillText {scope:u64, request_id:u64, body:Option<String>},
    Drafts { rows:Vec<DraftSlot>, notice:Option<String>, changed:bool },
    Continuation(crate::conversation::continuation::Update),
    Archive { scope: u64, request_id: u64, staged: bool },
    Diff { scope: u64, request_id: u64, changes: GitChanges },
    SentImages { scope: u64, images: SentImages },
    Discovery { scope: u64, sequence: u64, snapshot: Discovery },
    Commands { scope: u64, sequence: u64, menu: CommandMenu },
    CommandPanel { scope: u64, request_id:u64, state: PanelState },
    MaterialRejected { scope: u64, request_id: u64 },
    Materials(MaterialView),
    References(Search, Vec<Reference>, ReferenceCoverage),
    Catalog {
        #[serde(default)]
        readback: Option<ModeReceipt>,
        #[serde(default)]
        plan: PlanState,
        provider: crate::conversation::ProviderId,
        scope: u64,
        revision: u64,
        models: Option<ModelOptions>,
        #[serde(default)]
        reasoning: Option<ModelOptions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speed: Option<ModelOptions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission: Option<PermissionFact>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        codex_approval_change: bool,
        #[serde(default)]
        codex_plan_change: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        codex_profiles: Vec<CodexProfile>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        review_scope: Option<ReviewAccess>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        codex_feedback: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        codex_goal: Option<GoalView>,
        compact: bool,
        steer: bool,
        interrupt: bool,
        files: bool,
        references: bool,
        turn: Option<String>,
    },
    Stopped {
        op_id: u64,
        outcome: OperationOutcome,
    },
    Bound {
        receipt: ModeReceipt,
        op_id: u64,
        accepted: bool,
    },
    Result {
        receipt: ModeReceipt,
        op_id: u64,
        outcome: OperationOutcome,
    },
}

impl ConversationAction {
    pub fn requires_composer(&self) -> bool {
        matches!(
            self,
            Self::DecideRestore { .. } | Self::Composer(_)
                | Self::SubmitDraft {
                    operation: Some(_),
                    ..
                }
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Features {
    pub composer_v1: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub context_usage_v1: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub response_retry_v1: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub restore_verification_v1: bool,
}

impl Features {
    pub fn local() -> Self {
        Self {
            restore_verification_v1: true,
            context_usage_v1: true,
            response_retry_v1: true,
            composer_v1: !(cfg!(debug_assertions)
                && std::env::var_os("MATOU_COMPOSER_V1").as_deref()
                    == Some(std::ffi::OsStr::new("0"))),
        }
    }
    pub fn permits_event(&self, event: &Event) -> bool {
        use crate::conversation::ConversationEvent;
        match event {
            Event::Conversation {
                update: ConversationUpdate::AwaitingAgentChoice(_),
                ..
            } => self.composer_v1,
            Event::Conversation {
                update: ConversationUpdate::Envelope(envelope),
                ..
            } => match envelope.event {
                ConversationEvent::ContextUsageUpdated { .. } => self.context_usage_v1,
                ConversationEvent::ResponseRetry { .. } => self.response_retry_v1,
                _ => true,
            },
            _ => true,
        }
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

pub fn negotiated(local: Features, remote: Features) -> Features {
    Features {
        restore_verification_v1: local.restore_verification_v1 && remote.restore_verification_v1,
        context_usage_v1: local.context_usage_v1 && remote.context_usage_v1,
        response_retry_v1: local.response_retry_v1 && remote.response_retry_v1,
        composer_v1: local.composer_v1 && remote.composer_v1,
    }
}

/// Validate the peer before accepting any features for this connection.
pub fn accept_hello(version: u32, local: Features, remote: Features) -> Result<Features> {
    check_version(version)?;
    Ok(negotiated(local, remote))
}

#[derive(Serialize, Deserialize)]
pub enum ClientMessage {
    Hello {
        version: u32,
        #[serde(default, skip_serializing_if = "Features::is_empty")]
        features: Features,
    },
    Command(Command),
}

#[derive(Serialize, Deserialize)]
pub enum ServerMessage {
    Hello {
        version: u32,
        #[serde(default, skip_serializing_if = "Features::is_empty")]
        features: Features,
    },
    Event(Event),
}

/// Each replacement addresses the preceding UTF-8 buffer. Inserted bytes
/// come from the final text, never a second copy of the draft.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum DraftEdit {
    Replace {
        start: usize,
        end: usize,
        insert: usize,
        group: u64,
        /// A merged or replayed native history group can end at the same
        /// text. Preserve its undo item even when the net bytes match.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        grouped: bool,
    },
    /// User retained a local snapshot whose base is no longer authoritative.
    /// Never grants clearance, including when the text happens to match.
    Restore,
    Undo {
        group: u64,
    },
    Redo {
        group: u64,
    },
}

impl DraftEdit {
    pub const LIMIT: usize = 128;

    /// A later edit touching inserted bytes needs a separate batch.
    pub fn inserted_range(&self, later: &[Self]) -> Option<std::ops::Range<usize>> {
        let Self::Replace { start, insert, .. } = *self else {
            return None;
        };
        let mut at = start;
        if insert != 0 {
            for op in later {
                let Self::Replace {
                    start,
                    end,
                    insert: len,
                    ..
                } = *op
                else {
                    return None;
                };
                if end <= at {
                    at = (at - end).checked_add(start)?.checked_add(len)?;
                } else if start < at.checked_add(insert)? {
                    return None;
                }
            }
        }
        Some(at..at.checked_add(insert)?)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub enum ConversationAction {
    Composer(ComposerAction),
    Inspect,
    DecideRestore { nonce: String, accept: bool },
    Retry,
    SetMode {
        mode: crate::owner::ConversationMode,
    },
    ConfirmSwitch {
        nonce: String,
    },
    CancelSwitch {
        nonce: String,
    },
    RetrySwitchCleanup,
    /// Caret motion and menu selection never resubmit or replace editor text.
    SetDraftView {
        generation: String,
        version: u64,
        view: DraftView,
    },
    EditDraft {
        #[serde(default, skip_serializing_if = "DraftView::is_empty")]
        view: DraftView,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        edits: Option<Vec<DraftEdit>>,
        generation: String,
        version: u64,
        text: String,
        composing: bool,
    },
    SubmitDraft {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operation: Option<Submit>,
        generation: String,
        version: u64,
    },
    Worker(crate::conversation::WorkerCommand),
    ReadHistory {
        from: Option<crate::conversation::history::HistoryOffset>,
        through: Option<crate::conversation::history::HistoryOffset>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request: Option<crate::conversation::history::ReplayRequest>,
    },
}

/// Only presentation data survives a reconnect. Never serialize a command
/// ticket, filesystem location, grant or reference to a living worker here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftChoice {
    pub name: String,
    pub source: String,
    pub token: Option<std::ops::Range<usize>>,
    pub use_body: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caret: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<Box<DraftChoice>>,
}

impl DraftView {
    fn is_empty(&self) -> bool {
        self.caret.is_none() && self.choice.is_none()
    }

    pub fn fits(&self, text: &str) -> bool {
        self.caret.is_none_or(|at| text.is_char_boundary(at))
            && self.choice.as_ref().is_none_or(|choice| {
                !choice.name.is_empty() && choice.name.len() <= 1024
                    && !choice.name.chars().any(char::is_control)
                    && matches!(choice.source.as_str(), "repo" | "user" | "extension" | "system" | "plugin" | "mcp" | "command")
                    && choice.token.as_ref().is_none_or(|r| {
                        text.get(r.clone()).is_some_and(|s| !s.is_empty() && s.starts_with(['/', '$']))
                    })
            })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConversationDraft {
    #[serde(default, skip_serializing_if = "DraftView::is_empty")]
    pub view: DraftView,
    pub text: String,
    pub version: u64,
    pub generation: String,
}

impl ConversationDraft {
    pub fn is_older_than(&self, other: &Self) -> bool {
        self.generation == other.generation && self.version < other.version
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub enum ConversationUpdate {
    Restore(RestoreStatus),
    Composer(ComposerUpdate),
    Mode(crate::owner::ConversationMode),
    AwaitingAgentChoice(bool),
    SwitchConfirmation {
        nonce: String,
        mode: crate::owner::ConversationMode,
        reason: crate::conversation::switching::SwitchError,
    },
    SwitchStarted,
    SwitchFinished(crate::conversation::switching::SwitchOutcome),
    SwitchFailed(crate::conversation::switching::SwitchError),
    Draft(ConversationDraft),
    DraftEdited {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<u64>,
        draft: ConversationDraft,
        accepted: bool,
    },
    State(crate::conversation::EngineState),
    Envelope(crate::conversation::EventEnvelope),
    Receipt(crate::conversation::SendReceipt),
    History {
        page: crate::conversation::history::HistoryPage,
        tail: crate::conversation::history::HistoryOffset,
    },
    HistoryBinding(crate::conversation::history::ReplayBinding),
    HistoryResult {
        request: crate::conversation::history::ReplayRequest,
        result: crate::conversation::history::HistoryResult,
    },
    Error {
        code: String,
        message: String,
    },
}

/// Returned in the Graph event's `claudeRoleAssignmentsResult` field.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeRoleAssignmentsReply {
    pub request_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignments: Option<ClaudeRoleAssignments>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present"
    )]
    pub web_search: Option<Option<ClaudeRoleAssignment>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ClaudeModelPreferencesReply {
    #[serde(flatten)]
    pub roles: ClaudeRoleAssignmentsReply,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compaction: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeZoneSettingsSnapshot {
    pub time_zone: String,
    pub system_time_zone: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_time_zone: Option<String>,
    pub zones: Vec<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TimeZoneSettingsError {
    InvalidRequest,
    Storage,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeZoneSettingsReply {
    pub request_id: u64,
    pub result: Result<TimeZoneSettingsSnapshot, TimeZoneSettingsError>,
}

// A missing field uses Serde's default. A present null belongs to the payload.
pub(crate) fn deserialize_present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCatalogModel {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_context_window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supported_efforts: Option<Vec<String>>,
}

/// Returned in the Graph event's `claudeModelCatalogResult` field.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeModelCatalogReply {
    pub request_id: u64,
    #[serde(flatten)]
    pub result: ClaudeModelCatalogResult,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClaudeModelCatalogResult {
    Models(Vec<ClaudeCatalogModel>),
    Error(String),
}

/// Returned in the Graph event's `providerSettingsResult` field.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSettingsReply {
    pub request_id: u64,
    #[serde(flatten)]
    pub result: ProviderSettingsResult,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProviderSettingsResult {
    Snapshot(serde_json::Value),
    Provider(serde_json::Value),
    Models(serde_json::Value),
    Accepted(bool),
    SubscriptionLogin(SubscriptionLoginView),
    SubscriptionSettings(SubscriptionSettingsView),
    SubscriptionModels(SubscriptionModelsView),
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SubscriptionLoginStatus {
    Waiting,
    Exchanging,
    Ready,
    Failed,
    Expired,
    Cancelled,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionLoginView {
    pub attempt_id: String,
    pub provider: crate::subscription_launch::SubscriptionProvider,
    pub status: SubscriptionLoginStatus,
    pub can_reopen: bool,
    pub system_browser_available: bool,
    pub reason: Option<String>,
    pub draft: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionAccountDetails {
    pub id: String,
    pub active: bool,
    pub account: Value,
    pub quota: Vec<SubscriptionQuota>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionDetails {
    pub account: Value,
    pub models: Vec<Value>,
    pub quota: Vec<SubscriptionQuota>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<SubscriptionAccountDetails>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionQuota {
    pub name: String,
    pub group: Option<String>,
    pub used_percent: f64,
    pub window_seconds: Option<u64>,
    pub resets_at: Option<String>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionSettingsView {
    pub snapshot: Value,
    pub accounts: std::collections::BTreeMap<String, SubscriptionDetails>,
    pub antigravity_risk_accepted: bool,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionModelsView {
    pub snapshot: Value,
    pub provider_id: String,
    pub details: SubscriptionDetails,
}

pub fn check_version(version: u32) -> Result<()> {
    ensure!(
        version == VERSION,
        "unsupported native runtime protocol version {version}; expected {VERSION}"
    );
    Ok(())
}

/// Stream one JSON value, append LF and flush so the peer can consume it now.
pub fn write_message(writer: &mut impl Write, message: &impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut *writer, message)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

/// One persistent parser retains read-ahead and split UTF-8/JSON across values.
/// Clean EOF ends iteration; malformed or truncated data is returned as an error.
pub fn read_messages<T: DeserializeOwned>(
    reader: impl Read,
) -> impl Iterator<Item = serde_json::Result<T>> {
    serde_json::Deserializer::from_reader(BufReader::new(reader)).into_iter()
}

#[cfg(test)]
mod hello_tests {
    use super::*;

    #[test]
    fn hello_features_are_mutual() -> Result<()> {
        let off = Features::default();
        let on = Features {
            composer_v1: true,
            restore_verification_v1: true,
            context_usage_v1: true,
            response_retry_v1: true,
        };
        for (local, remote, expected) in [
            (off, off, false),
            (on, off, false),
            (off, on, false),
            (on, on, true),
        ] {
            let reply = accept_hello(VERSION, remote, local)?;
            assert_eq!(reply.composer_v1, expected);
            assert_eq!(reply.restore_verification_v1, expected);
            assert_eq!(reply.context_usage_v1, expected);
            assert_eq!(reply.response_retry_v1, expected);
            assert_eq!(accept_hello(VERSION, local, reply)?.composer_v1, expected);
        }
        assert!(accept_hello(VERSION + 1, on, on).is_err());
        Ok(())
    }

    #[test]
    fn usage_projection_legacy_peer_keeps_messages_across_filtered_context() -> Result<()> {
        use crate::conversation::{
            ConversationEvent as C, EventEnvelope, EventMeta, MessageRole, ProviderId, Timeline,
            TimelineKind,
        };
        let legacy = serde_json::from_str::<Features>(r#"{"composer_v1":true}"#)?;
        let current = Features::local();
        let old = accept_hello(VERSION, current, legacy)?;
        assert!(!accept_hello(VERSION, legacy, current)?.restore_verification_v1);
        assert!(!accept_hello(VERSION, legacy, current)?.context_usage_v1);
        let mut timeline = Timeline::default();
        let mut sequences = vec![];
        for (index, event) in [
            C::MessageDelta {
                turn_id: "t".into(),
                item_id: "i".into(),
                text: "a".into(),
            },
            C::ContextUsageUpdated { used: 3, size: 10 },
            C::MessageDone {
                turn_id: "t".into(),
                item_id: "i".into(),
                text: "ab".into(),
                role: MessageRole::Assistant,
            },
            C::UsageUpdated {
                input_tokens: 7,
                output_tokens: 3,
            },
        ]
        .into_iter()
        .enumerate()
        {
            let envelope = EventEnvelope {
                meta: EventMeta {
                    provider: ProviderId::Antigravity,
                    card_id: "c".into(),
                    session_id: "s".into(),
                    generation: 1,
                    sequence: index as u64 + 1,
                },
                event,
            };
            let event = Event::Conversation {
                card_id: "c".into(),
                update: ConversationUpdate::Envelope(envelope.clone()),
            };
            assert!(negotiated(current, current).permits_event(&event));
            if old.permits_event(&event) {
                sequences.push(envelope.meta.sequence);
                timeline.apply(envelope.clone());
                timeline.apply(envelope);
            }
        }
        assert_eq!(sequences, [1, 3, 4]);
        assert_eq!(timeline.items().len(), 1);
        assert!(
            matches!(&timeline.items()[0].kind, TimelineKind::AssistantText { text, streaming: false } if text == "ab")
        );
        Ok(())
    }

    #[test]
    fn hello_unknown_features_do_not_grant_composer() -> Result<()> {
        let wire = serde_json::json!({"Hello":{
            "version": VERSION, "future": true, "features": {"composer_v2": true}
        }});
        let ClientMessage::Hello {
            features: offer, ..
        } = serde_json::from_value(wire.clone())?
        else {
            unreachable!()
        };
        let ServerMessage::Hello {
            features: reply, ..
        } = serde_json::from_value(wire)?
        else {
            unreachable!()
        };
        assert!(!offer.composer_v1 && !reply.composer_v1);
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn edits_round_trip_through_legacy_shapes() -> anyhow::Result<()> {
    #[derive(Serialize, Deserialize)]
    enum OldAction {
        EditDraft {
            generation: String,
            version: u64,
            text: String,
            composing: bool,
        },
    }
    #[derive(Serialize, Deserialize)]
    enum OldUpdate {
        DraftEdited {
            draft: ConversationDraft,
            accepted: bool,
        },
    }
    let new = ConversationAction::EditDraft {
        view: Default::default(),
        generation: "g".into(),
        version: 3,
        text: "字".into(),
        composing: false,
        request_id: Some(41),
        edits: Some(vec![DraftEdit::Replace {
            start: 0,
            end: 0,
            insert: 3,
            group: 1,
            grouped: true,
        }]),
    };
    let legacy_op = r#"{"Replace":{"start":0,"end":0,"insert":3,"group":1}}"#;
    let decoded: DraftEdit = serde_json::from_str(legacy_op)?;
    assert!(matches!(decoded, DraftEdit::Replace { grouped: false, .. }));
    assert_eq!(serde_json::to_string(&decoded)?, legacy_op);
    let old: OldAction = serde_json::from_slice(&serde_json::to_vec(&new)?)?;
    let bytes = serde_json::to_vec(&old)?;
    let action: ConversationAction = serde_json::from_slice(&bytes)?;
    assert!(matches!(&action, ConversationAction::EditDraft {
        view: DraftView { caret: None, choice: None },
        generation, version: 3, text, composing: false, request_id: None, edits: None,
    } if generation == "g" && text == "字"));
    assert_eq!(serde_json::to_vec(&action)?, bytes);
    for accepted in [true, false] {
        let reply = ConversationUpdate::DraftEdited {
            draft: ConversationDraft::default(),
            accepted,
            request_id: Some(41),
        };
        let old: OldUpdate = serde_json::from_slice(&serde_json::to_vec(&reply)?)?;
        let bytes = serde_json::to_vec(&old)?;
        let decoded: ConversationUpdate = serde_json::from_slice(&bytes)?;
        assert!(matches!(&decoded, ConversationUpdate::DraftEdited {
            request_id: None, accepted: a, ..
        } if *a == accepted));
        assert_eq!(serde_json::to_vec(&decoded)?, bytes);
    }
    assert!(!Features::default().composer_v1);
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreReason {
    BaselineMissing,
    IdentityMismatch,
    RouteChanged,
    PermissionUnreadable,
    PermissionWider,
    UserDeclined,
    ModelUnreadable,
    /// Legacy terminal card has no saved resumable provider session ID (unbound or pending/expired).
    LegacyUnbound,
    /// Saved provider session ID exists, but the local transcript/session record is gone.
    SessionMissing,
}

impl RestoreReason {
    /// Returns true when retrying the exact same restore cannot succeed because
    /// the underlying session ID or local transcript record is permanently absent.
    pub fn is_unrecoverable(self) -> bool {
        matches!(self, Self::LegacyUnbound | Self::SessionMissing)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RestoreStatus {
    Checking,
    Confirm {
        nonce: String,
        model: Option<[String; 2]>,
        effort: Option<[String; 2]>,
        permission: Option<[PermissionFact; 2]>,
        network_restricted: bool,
    },
    Blocked(RestoreReason),
    Restored,
}

#[cfg(test)]
mod policy_change_safety_tests {
    use super::*;
    use crate::conversation::ProviderId;

    #[test]
    fn policy_change_distinguishes_plan_from_permission_and_unknown_restore() {
        let dsh = PermissionFact::Dsh { workspace_write: false, full_access: false, plan: false };
        assert_eq!(dsh.policy_change(ProviderId::Dsh, "session-plan", "dsh-plan", "plan-on", None), Some(PolicyChange::PlanOnly));
        assert_eq!(dsh.policy_change(ProviderId::Dsh, "permission-value", "read-only", "workspace-write", None), Some(PolicyChange::Permission));
        assert_eq!(dsh.policy_change(ProviderId::Dsh, "permission-value", "read-only", "danger-full-access", None), Some(PolicyChange::RequiresConfirmation));
        assert_eq!(dsh.policy_change(ProviderId::Dsh, "permission-value", "workspace-write", "danger-full-access", None), None);
        assert_eq!(PermissionFact::Antigravity(AgMode::Default).policy_change(ProviderId::Antigravity,
            "permission-value", "default", "plan", None), Some(PolicyChange::PlanOnly));
        let plan = PermissionFact::Claude(ClaudeMode::Plan);
        assert_eq!(plan.policy_change(ProviderId::Claude, "permission-value", "plan", "default", None), Some(PolicyChange::RequiresConfirmation));
        assert_eq!(plan.policy_change(ProviderId::Claude, "permission-value", "plan", "default", Some(PermissionFact::Claude(ClaudeMode::AcceptEdits))), Some(PolicyChange::RestorePlanPermission));
        assert_eq!(plan.policy_change(ProviderId::Claude, "permission-value", "plan", "acceptEdits", Some(PermissionFact::Claude(ClaudeMode::Default))), Some(PolicyChange::RequiresConfirmation));
        for target in ["bypassPermissions", "danger-full-access", ":full-access", ":danger-full-access"] {
            assert!(PolicyChange::dangerous_target(target));
        }
        let ag = PermissionFact::Antigravity(AgMode::Plan);
        assert_eq!(ag.policy_change(ProviderId::Antigravity, "permission-value", "plan", "auto",
            Some(PermissionFact::Antigravity(AgMode::Default))), Some(PolicyChange::RequiresConfirmation));
        assert_eq!(ag.policy_change(ProviderId::Antigravity, "permission-value", "plan", "default",
            Some(PermissionFact::Antigravity(AgMode::Auto))), Some(PolicyChange::RestorePlanPermission));
        assert_eq!(ag.policy_change(ProviderId::Antigravity, "permission-value", "plan", "default", None), Some(PolicyChange::RequiresConfirmation));
        assert_eq!(ag.policy_change(ProviderId::Antigravity, "permission-value", "plan", "default", Some(PermissionFact::Antigravity(AgMode::Default))), Some(PolicyChange::RestorePlanPermission));
        assert_eq!(PermissionFact::Claude(ClaudeMode::AcceptEdits).policy_change(ProviderId::Claude,
            "permission-value", "acceptEdits", "plan", None), Some(PolicyChange::PlanOnly));
        assert_eq!(plan.policy_change(ProviderId::Claude, "permission-value", "plan", "bypassPermissions",
            Some(PermissionFact::Claude(ClaudeMode::BypassPermissions))), Some(PolicyChange::RequiresConfirmation));
        let codex = PermissionFact::Codex { sandbox: SandboxScope::ReadOnly, approval: ApprovalPolicy::OnRequest,
            reviewer: Reviewer::User, plan: false };
        assert_eq!(codex.policy_change(ProviderId::Codex, "session-plan", "codex-plan", "plan-on", None), Some(PolicyChange::PlanOnly));
        assert_eq!(codex.policy_change(ProviderId::Codex, "permission-value", "on-request", "untrusted", None), Some(PolicyChange::Permission));
        for target in [":full-access", ":danger-full-access"] {
            assert_eq!(codex.policy_change(ProviderId::Codex, "permission-value", ":read-only", target, None), Some(PolicyChange::RequiresConfirmation));
        }
    }
}

#[cfg(test)]
mod mode_tests {
    use super::*;
    fn operation(kind: TransitionKind) -> ModeOperation {
        ModeOperation {
            receipt: ModeReceipt { card_id: "card".into(), connection: 2, scope: 3, op_id: 4, revision: 5 },
            draft_generation: "g".into(), draft_version: 6, kind, binds_draft: true,
        }
    }
    fn planning() -> SessionFacts {
        let mut facts = SessionFacts::default();
        facts.observe_permission(PermissionFact::Claude(ClaudeMode::Default));
        facts.observe_permission(PermissionFact::Claude(ClaudeMode::Plan));
        facts
    }
    #[test]
    fn repeated_readback_accepts_only_the_same_receipt() {
        let op = operation(TransitionKind::ExitPlanForGoal);
        let mut state = ModeTransition::Applying(op.clone());
        assert!(state.await_readback(&op.receipt));
        assert!(state.await_readback(&op.receipt));
        let mut stale = op.receipt.clone();
        stale.revision += 1;
        assert!(!state.await_readback(&stale));
        assert_eq!(state, ModeTransition::AwaitingReadback(op));
    }
    #[test]
    fn a01_exit_requires_authoritative_off_before_goal() {
        let mut facts = planning();
        let op = operation(TransitionKind::ExitPlanForGoal);
        let mut state = ModeTransition::Binding(op.clone());
        assert!(!facts.can_start_goal(&state));
        assert!(state.commit(&op.receipt));
        assert!(!facts.can_start_goal(&state));
        state.await_readback(&op.receipt);
        assert!(!facts.can_start_goal(&state));
        facts.observe_permission(PermissionFact::Claude(ClaudeMode::Default));
        assert!(!facts.can_start_goal(&state));
        state.settle(&op.receipt, OperationOutcome::Applied);
        assert!(facts.can_start_goal(&state));
    }
    #[test]
    fn a02_pause_survives_rejected_plan_entry() {
        let mut facts = SessionFacts::default();
        facts.goal = Some(GoalView { ticket:"paused".into(), phase:GoalPhase::Paused,
            objective:"keep".into(), usage:GoalUsage::Rounds { rounds:1, limit:3 } });
        let op = operation(TransitionKind::EnterPlan);
        let mut state = ModeTransition::Applying(op.clone());
        assert!(state.settle(&op.receipt, OperationOutcome::Rejected));
        assert_eq!(facts.goal.unwrap().phase, GoalPhase::Paused);
        assert_eq!(state, ModeTransition::Idle);
    }
    #[test]
    fn a03a_cancel_before_submission_only_bound_drafts() {
        for (locked, generation, version) in [(true,"g",6),(false,"h",6),(false,"g",7)] {
            let mut op = operation(TransitionKind::PlanTask);
            let mut state = ModeTransition::Binding(op.clone());
            assert!(state.invalidate_binding(locked, generation, version));
            assert!(!state.commit(&op.receipt));
            op.binds_draft = false;
            let mut state = ModeTransition::Binding(op);
            assert_eq!(state.invalidate_binding(locked, generation, version), locked);
        }
    }
    #[test]
    fn a03b_post_commit_approval_and_new_draft_do_not_cancel() {
        let op = operation(TransitionKind::PlanTask);
        let mut state = ModeTransition::Binding(op.clone());
        assert!(state.commit(&op.receipt));
        for readback in [false,true] {
            if readback { state.await_readback(&op.receipt); }
            assert!(!state.invalidate_binding(true,"new",7));
            assert!(!state.operation().unwrap().same_draft("new",7));
            assert_eq!(state.operation(),Some(&op));
        }
        assert!(state.settle(&op.receipt,OperationOutcome::Applied));
    }
    #[test]
    fn a03c_rejection_keeps_latest_plan_and_prior() {
        let facts = planning();
        let op = operation(TransitionKind::ExitPlanForGoal);
        let mut state = ModeTransition::Applying(op.clone());
        assert!(state.settle(&op.receipt,OperationOutcome::Rejected));
        assert_eq!(facts.plan.prior_permission(),Some(PermissionFact::Claude(ClaudeMode::Default)));
        assert_eq!(displayed_mode_pill(&facts, DraftIntent::<()>::Plain,&state),Some(ModePill::Plan));
    }
    #[test]
    fn a03d_disconnect_and_each_stale_identity_are_inert() {
        let op = operation(TransitionKind::ExitPlanForGoal);
        let mut state = ModeTransition::Applying(op.clone());
        for i in 0..5 {
            let mut stale = op.receipt.clone();
            match i {0=>stale.card_id.clear(),1=>stale.connection+=1,2=>stale.scope+=1,3=>stale.op_id+=1,_=>stale.revision+=1}
            assert!(!state.await_readback(&stale));
            assert!(!state.settle(&stale,OperationOutcome::Applied));
            assert_eq!(state,ModeTransition::Applying(op.clone()));
        }
        state.disconnect();
        assert!(!state.settle(&op.receipt,OperationOutcome::Applied));
        assert_eq!(state,ModeTransition::Unconfirmed(op));
    }
    #[test]
    fn a04_compact_cancel_and_completion_rederive_from_facts() {
        let mut facts = planning();
        let idle = ModeTransition::Idle;
        let mut intent = DraftIntent::OneShotCommand("compact");
        assert_eq!(displayed_mode_pill(&facts,intent,&idle),Some(ModePill::Intent(intent)));
        intent = DraftIntent::Plain;
        assert_eq!(displayed_mode_pill(&facts,intent,&idle),Some(ModePill::Plan));
        facts.observe_permission(PermissionFact::Claude(ClaudeMode::Default));
        assert_eq!(displayed_mode_pill(&facts,intent,&idle),None);
    }
    #[test]
    fn a05_plan_task_keeps_writable_permission() {
        let mut facts = SessionFacts::default();
        let write = PermissionFact::Antigravity(AgMode::AcceptEdits);
        facts.observe_permission(write);
        let intent = DraftIntent::PlanTask("acp-plan");
        assert_eq!(displayed_mode_pill(&facts,intent,&ModeTransition::Idle),Some(ModePill::PlanThenExecute("acp-plan")));
        assert_eq!(facts.permission,Some(write));
        assert!(!facts.plan.active());
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlanState {
    #[default]
    Off,
    Active { prior_permission: Option<PermissionFact> },
}

impl PlanState {
    pub fn active(self) -> bool { matches!(self, Self::Active { .. }) }
    pub fn prior_permission(self) -> Option<PermissionFact> {
        match self {
            Self::Active { prior_permission } => prior_permission,
            Self::Off => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionFacts {
    pub plan: PlanState,
    pub goal: Option<GoalView>,
    pub permission: Option<PermissionFact>,
}

impl SessionFacts {
    /// Only a verified snapshot may move the baseline. A temporary permission
    /// lock hides the controls but is not evidence that Plan ended.
    pub fn observe_permission(&mut self, permission: PermissionFact) {
        let active = match permission {
            PermissionFact::Claude(mode) => mode == ClaudeMode::Plan,
            PermissionFact::Antigravity(mode) => mode == AgMode::Plan,
            _ => permission.planning() == Some(true),
        };
        self.plan = match (active, self.plan) {
            (false, _) => PlanState::Off,
            (true, PlanState::Off) => PlanState::Active { prior_permission: self.permission },
            (true, prior) => prior,
        };
        self.permission = Some(permission);
    }

    pub fn goal_active(&self) -> bool {
        self.goal.as_ref().is_some_and(|g| g.phase == GoalPhase::Active)
    }

    pub fn can_start_goal(&self, transition: &ModeTransition) -> bool {
        !self.plan.active() && matches!(transition, ModeTransition::Idle)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DraftIntent<C> {
    #[default]
    Plain,
    GoalDraft,
    PlanTask(C),
    OneShotCommand(C),
    Skill(C),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModePill<C> {
    Plan,
    Intent(DraftIntent<C>),
    PlanThenExecute(C),
    ExitingPlanForGoal,
}

pub fn displayed_mode_pill<C>(facts: &SessionFacts, intent: DraftIntent<C>, transition: &ModeTransition) -> Option<ModePill<C>> {
    if transition.in_flight() && transition.operation()?.kind == TransitionKind::ExitPlanForGoal {
        return Some(ModePill::ExitingPlanForGoal);
    }
    match intent {
        DraftIntent::Plain => facts.plan.active().then_some(ModePill::Plan),
        DraftIntent::PlanTask(choice) => Some(ModePill::PlanThenExecute(choice)),
        other => Some(ModePill::Intent(other)),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeReceipt {
    pub card_id: String,
    pub connection: u64,
    pub scope: u64,
    pub op_id: u64,
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransitionKind {
    EnterPlan, ExitPlan, ExitPlanForGoal, PlanTask, Permission, Goal, Compact,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModeOperation {
    pub receipt: ModeReceipt,
    pub draft_generation: String,
    pub draft_version: u64,
    pub kind: TransitionKind,
    pub binds_draft: bool,
}

impl Submit {
    pub fn is_session_switch(&self) -> bool {
        self.changes_policy() && !self.consumes_draft() && !self.binding.sends_plan_task()
    }

    pub fn receipt(&self, card: &str) -> ModeReceipt {
        let key = &self.binding.key;
        ModeReceipt { card_id: card.into(), connection: key.connection,
            scope: key.scope, op_id: self.op_id, revision: key.revision }
    }

    pub fn mode_operation(&self, card: &str) -> Option<ModeOperation> {
        let key = &self.binding.key;
        let kind = match key.id.as_str() {
            "acp-plan" => TransitionKind::PlanTask,
            "session-plan" if self.binding.sends_plan_task() => TransitionKind::PlanTask,
            "permission-value" | "session-plan" => match key.version.as_str() {
                "plan-on" | "plan" => TransitionKind::EnterPlan,
                "plan-off" => TransitionKind::ExitPlan,
                _ if key.source == "plan" => TransitionKind::ExitPlan,
                _ => TransitionKind::Permission,
            },
            "compact" => TransitionKind::Compact,
            _ if key.is_goal() => TransitionKind::Goal,
            _ => return None,
        };
        Some(ModeOperation { receipt: self.receipt(card), draft_generation: self.generation.clone(),
            draft_version: self.version, kind, binds_draft: self.consumes_draft() })
    }
}

impl ModeOperation {
    pub fn same_draft(&self, generation: &str, version: u64) -> bool {
        self.draft_generation == generation && self.draft_version == version
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ModeTransition {
    #[default]
    Idle,
    Binding(ModeOperation),
    Applying(ModeOperation),
    AwaitingReadback(ModeOperation),
    Unconfirmed(ModeOperation),
}

impl ModeTransition {
    pub fn operation(&self) -> Option<&ModeOperation> {
        match self {
            Self::Idle => None,
            Self::Binding(op) | Self::Applying(op) | Self::AwaitingReadback(op) | Self::Unconfirmed(op) => Some(op),
        }
    }

    pub fn in_flight(&self) -> bool {
        matches!(self, Self::Binding(_) | Self::Applying(_) | Self::AwaitingReadback(_))
    }

    pub fn cancel_binding(&mut self) {
        if matches!(self, Self::Binding(_)) { *self = Self::Idle; }
    }

    pub fn invalidate_binding(&mut self, locked: bool, generation: &str, version: u64) -> bool {
        if matches!(self, Self::Binding(op) if locked || op.binds_draft && !op.same_draft(generation, version)) {
            *self = Self::Idle;
            return true;
        }
        false
    }

    pub fn commit(&mut self, receipt: &ModeReceipt) -> bool {
        let Self::Binding(op) = self else { return false };
        if &op.receipt != receipt { return false; }
        *self = Self::Applying(op.clone());
        true
    }

    pub fn await_readback(&mut self, receipt: &ModeReceipt) -> bool {
        if let Self::AwaitingReadback(op) = self { return &op.receipt == receipt; }
        let Self::Applying(op) = self else { return false };
        if &op.receipt != receipt { return false; }
        *self = Self::AwaitingReadback(op.clone());
        true
    }

    pub fn settle(&mut self, receipt: &ModeReceipt, outcome: OperationOutcome) -> bool {
        let (Self::Applying(op) | Self::AwaitingReadback(op)) = self else { return false };
        if &op.receipt != receipt { return false; }
        *self = if outcome == OperationOutcome::Unknown
            || outcome == OperationOutcome::Accepted && op.kind == TransitionKind::Compact {
            Self::Unconfirmed(op.clone())
        } else { Self::Idle };
        true
    }

    pub fn disconnect(&mut self) {
        match self {
            Self::Binding(_) => *self = Self::Idle,
            Self::Applying(op) | Self::AwaitingReadback(op) => *self = Self::Unconfirmed(op.clone()),
            _ => {}
        }
    }
}
