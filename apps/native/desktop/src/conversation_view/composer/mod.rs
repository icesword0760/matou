//! Desktop view models. Only the negotiated, card-owning bridge may supply them.
//! No wire format or executable provider method lives here.
use super::ConversationView;
use crate::right_drawer::{DrawerHost, DrawerKind, DrawerAsyncToken, RightDrawer, Slot};
use matou_native_runtime::protocol::{
    DraftIntent, ModePill, ModeTransition, SessionFacts, TransitionKind, displayed_mode_pill,
};
use gpui::{prelude::*, *};
use matou_native_core::sessions::InterfaceLocale;
use matou_native_runtime::conversation::{EngineState, ProviderId};
use std::{ops::Range, sync::Arc};

mod events;
mod draft;
pub(crate) use events::permission_labels;
mod discovery;
mod activity;
mod continuation;
mod inspector;
mod files;
mod commands;
mod goal;
mod feedback;
mod copy;
mod export;
mod archive;
mod diff;
use matou_native_runtime::conversation::skill_word;
mod materials;
mod image_viewer;
mod surface;
mod model_picker;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Loading,
    Ready,
    Failed,
    Unsupported,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Args {
    None,
    Required,
    Optional,
    FollowUp,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    CopyReply,
    Export,
    Archive,
    Diff,
    File,
    Reference,
    Directory,
    Model,
    Permission,
    Skill,
    Command(Args),
}

/// Only authorized, invocable entries or safe, explicitly discoverable explanations.
/// Labels, source disambiguators and reasons are localized by the snapshot producer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub source: String,
    pub version: String,
    pub label: String,
    pub native: String,
    pub aliases: Vec<String>,
    pub detail: String,
    pub kind: Kind,
    pub disabled: Option<String>,
    pub exact_only: bool,
}
impl Entry {
    fn matches(&self, s: &str) -> bool {
        self.id!="card-action" && !s.is_empty() && (self.native == s || self.aliases.iter().any(|a| a == s))
    }
}

impl Composer {
    pub(in crate::conversation_view) fn has_submitted(&self) -> bool {
        self.submitted.is_some()
    }

    pub(in crate::conversation_view) fn owns_vertical_scroll_at(
        &self,
        position: Point<Pixels>,
        cx: &App,
    ) -> bool {
        (self.menu.is_some() && self.scroll.bounds().contains(&position))
            || self
                .goal_editor
                .as_ref()
                .is_some_and(|(_, editor)| editor.read(cx).contains_position(position))
            || self
                .feedback_form
                .as_ref()
                .is_some_and(|form| form.editor.read(cx).contains_position(position))
    }

    pub(in crate::conversation_view) fn active_model_summary(&self) -> Option<String> {
        let catalog = self.catalog.as_ref()?;
        let model = catalog
            .control
            .confirmed_model
            .as_deref()
            .or(catalog.control.model.as_deref())?
            .trim();
        if model.is_empty() {
            return None;
        }
        if let Some(effort) = catalog
            .control
            .confirmed_effort
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            Some(format!("{model} · {effort}"))
        } else {
            Some(model.to_owned())
        }
    }
}
#[derive(Clone, Default)]
pub struct ControlState {
    pub expected_turn: Option<String>,
    pub waiting: bool,
    pub frozen: bool,
    pub blocked: Option<String>,
    pub can_stop: bool,
    pub queue: Option<String>,
    pub model: Option<String>,
    pub confirmed_model: Option<String>,
    pub confirmed_effort: Option<String>,
    pub confirmed_speed: Option<String>,
    pub permission: Option<String>,
    pub permission_detail: Option<String>,
    pub permission_unrestricted: bool,
    pub codex_planning: bool,
    pub codex_feedback: Option<String>,
    pub codex_goal: Option<matou_native_runtime::protocol::GoalView>,
}
#[derive(Clone)]
pub struct ComposerSnapshot {
    pub connection: u64,
    pub provider: ProviderId,
    pub scope: u64,
    /// Strictly increasing across scope changes within this card connection.
    /// The bridge merges source sequences before delivering this authorized view.
    pub revision: u64,
    pub status: Status,
    pub entries: Vec<Entry>,
    pub dollar: bool,
    pub references: bool,
    pub control: ControlState,
}
pub use matou_native_runtime::protocol::{Binding, Key, Submit};
pub use matou_native_runtime::protocol::Search;
#[derive(Clone, Debug)]
pub enum Material {
    Pick,
    Paste,
    DropFiles,
    Remove(String),
    Retry(String),
    Search(Search),
    Select(Search, Key),
}
#[derive(Clone, Debug)]
pub enum ComposerRequest {
    McpInventory {scope:u64, request_id:u64},
    ReadChange {scope:u64,request_id:u64,range:matou_native_runtime::protocol::ChangeRange},
    SkillText {scope:u64,request_id:u64, skill:Option<(String,String)>},
    Drafts { scope:u64, generation:String, version:u64, action:matou_native_runtime::protocol::DraftAction },
    Continuation { scope: u64, action: matou_native_runtime::conversation::continuation::Action },
    Refresh(u64),
    StageArchive { key: Key, request_id: u64, folder: String },
    ViewDiff { key: Key, request_id: u64 },
    RetryDiscovery { scope: u64, sequence: u64 },
    RefreshCommands { scope: u64 },
    CommandPanel { scope: u64, request_id:u64, input: matou_native_runtime::protocol::PanelInput },
    Material(Material),
    EditMaterial(matou_native_runtime::protocol::MaterialRequest),
    Open(Key),
    Submit(Submit),
    Stop { op_id: u64, expected_turn: String,scope:u64,revision:u64 },
}
#[derive(Clone, PartialEq, Eq)]
struct Choice {
    native: String,
    key: Key,
    token: Option<Range<usize>>,
    use_body: bool,
}
enum Plan {
    Text,
    Open(Key),
    Bind(Binding),
}
#[derive(Clone, PartialEq, Eq)]
enum Menu {
    CommandPanel(Key),
    Usage(matou_native_runtime::protocol::SessionUsage),
    Permissions,
    Models,
    ModelList(Option<Entity<crate::rename_input::RenameInput>>),
    Efforts,
    Speeds,
    Browse,
    Skills(Entity<crate::rename_input::RenameInput>),
    Token(Range<usize>),
    Confirm(Submit),
}
// Local intent only. It never owns a draft or a delivery ticket while the
// current turn is running. The verified menu remains the source of truth.
struct NextSetting {
    key: Key,
    turn: String,
    generation: String,
    ended_at_revision: Option<u64>,
    label: String,
}

#[derive(Default)]
pub(crate) struct Composer {
    facts: SessionFacts,
    transition: ModeTransition,
    pub(crate) continuation: continuation::State,
    inspector:inspector::Details,
    activity_filter:activity::Filter,
    files:files::Panel,
    claude_turn: Option<String>,
    next_setting: Option<NextSetting>,
    applying_setting: Option<(u64, String)>,
    pub(crate) connection: u64,
    blur: Option<Subscription>,
    pub(crate) request: Option<Arc<dyn Fn(ComposerRequest) -> bool>>,
    pub(crate) card: Option<String>,
    pub(crate) project_instructions_name: Option<String>,
    vim: crate::rename_input::composer_vim::Mode,
    reply: Option<copy::Reply>,
    drawer: DrawerHost,
    drawer_card: Option<String>,
    drawer_generation: u64,
    review: diff::Review,
    diff: Option<diff::Preview>,
    diff_key: Option<Key>,
    workspace_diff_cache: Option<diff::Preview>,
    archive: Option<archive::Pending>,
    #[cfg(test)]
    pub(crate) clipboard: Option<Box<dyn Fn(&str) -> bool>>,
    catalog: Option<ComposerSnapshot>,
    discovery: Option<(u64, matou_native_runtime::protocol::Discovery)>,
    commands: commands::Commands,
    selected: Option<Choice>,
    restored: Option<Box<matou_native_runtime::protocol::DraftChoice>>,
    feedback_form: Option<feedback::Form>,
    goal_editor: Option<(Key, Entity<crate::rename_input::RenameInput>)>,
    pending_goal_restart: Option<goal::PendingRestart>,
    select_goal_after_exit: Option<u64>,
    enter_plan_after_pause: Option<(u64, Key)>,
    confirm_plan_after_pause: Option<(u64, Key)>,
    menu: Option<Menu>,
    rich:bool,
    material_wait: bool,
    material_missing: bool,
    material_pending: Option<u64>,
    auto_confirm_material: Option<String>,
    preparing_files: Option<materials::FilePreparation>,
    queued_material_refs: Option<Vec<std::path::PathBuf>>,
    file_retry: Option<u64>,
    // Current material request and whether it discloses only workspace paths.
    file_preview: Option<(u64, bool)>,
    thumbnails: materials::Thumbnails,
    sent_images: materials::SentPreviews,
    viewer: Option<image_viewer::Viewer>,
    material_recover: bool,
    material_view: u64,
    late_material: Option<(u64, u64)>,
    pending: Option<Submit>,
    submitted: Option<Submit>,
    stop_id:Option<u64>,
    // Retained only for reconciliation. No draft text, no replay queue.
    unconfirmed: Vec<Submit>,
    active: usize,
    navigated: bool,
    scroll: ScrollHandle,
    menu_scroll_epoch: u64,
    reveal_active: std::cell::Cell<bool>,
    search: Option<Search>,
    folders: Vec<(String, String)>,
    results: Vec<Entry>,
    search_status: Option<Status>,
    search_coverage: matou_native_runtime::protocol::ReferenceCoverage,
    pub(crate) tray: Option<Arc<dyn Fn(&mut Context<ConversationView>) -> AnyElement>>,
    pub(crate) feedback: Option<String>,
}

fn trigger(s: &str, cursor: usize) -> Option<Range<usize>> {
    let before = s.get(..cursor)?;
    if before.trim_start().eq_ignore_ascii_case("/copy last reply") && cursor == s.len() {
        return Some(cursor - "/copy last reply".len()..cursor);
    }
    let word = before.split_whitespace().next_back()?;
    if !before.ends_with(word)
        || s[cursor..]
            .chars()
            .next()
            .is_some_and(|c| !c.is_whitespace())
    {
        return None;
    }
    let start = cursor - word.len();
    let prefix = &s[..start];
    if prefix.matches('`').count() % 2 != 0 || prefix.matches("~~~").count() % 2 != 0 {
        return None;
    }
    match word.as_bytes()[0] {
        b'/' if prefix.trim().is_empty() && !word[1..].contains(['/', '\\']) => {}
        b'@' => {}
        b'$' if skill_word(word) => {}
        _ => return None,
    }
    Some(start..cursor)
}
#[derive(Debug, PartialEq)]
enum Placement {
    Blocked,
    Page,
    Popup(f32),
}
fn placement(height: f32, waiting: bool) -> Placement {
    if waiting {
        Placement::Blocked
    } else if height < 8. + 2. + 24. + 2. * 36. {
        // Popup clearance, both borders, a heading and two full options.
        Placement::Page
    } else {
        Placement::Popup((height - 8.).min(400.))
    }
}

impl Composer {
    pub(super) fn clear_reply(&mut self) { self.reply = None; }
    // Keep the existing editor choice as the single source of draft intent.
    // A restored, unverified token is not an executable selection.
    fn draft_intent(&self) -> DraftIntent<&Choice> {
        let Some(choice) = &self.selected else { return DraftIntent::Plain };
        match choice.key.id.as_str() {
            "acp-plan" => DraftIntent::PlanTask(choice),
            "session-plan" if choice.key.source.starts_with("dsh-plan:") && choice.use_body =>
                DraftIntent::PlanTask(choice),
            _ if choice.key.is_goal() && choice.token.is_none() && choice.use_body => DraftIntent::GoalDraft,
            _ if choice.key.id.ends_with("-skill") || choice.key.source == "mcp" => DraftIntent::Skill(choice),
            _ => DraftIntent::OneShotCommand(choice),
        }
    }

    fn mode_pill(&self) -> Option<ModePill<&Choice>> {
        displayed_mode_pill(&self.facts, self.draft_intent(), &self.transition)
    }

    // A hand-written /plan task has no menu Choice. Only the existing
    // command parser may distinguish it from the session-level switch.
    fn typed_plan_task(&self, text: &str, locale: InterfaceLocale) -> Option<Binding> {
        if !text.trim_start().starts_with("/plan ") || self.restored.is_some() {
            return None;
        }
        let Plan::Bind(binding) = self.plan(locale, text).ok()? else {
            return None;
        };
        (binding.sends_plan_task() || binding.key.id == "acp-plan").then_some(binding)
    }

    fn visible_pill(&self, text: &str, locale: InterfaceLocale) -> Option<ModePill<()>> {
        let intent = match self.draft_intent() {
            _ if self.typed_plan_task(text, locale).is_some() => DraftIntent::PlanTask(()),
            DraftIntent::Plain => DraftIntent::Plain,
            DraftIntent::GoalDraft => DraftIntent::GoalDraft,
            DraftIntent::PlanTask(_) => DraftIntent::PlanTask(()),
            DraftIntent::OneShotCommand(_) => DraftIntent::OneShotCommand(()),
            DraftIntent::Skill(_) => DraftIntent::Skill(()),
        };
        displayed_mode_pill(&self.facts, intent, &self.transition)
    }

    fn cancel_binding(&mut self) {
        if let Some(op) = self.pending.take() {
            self.cancel_goal_exit(op.op_id);
        }
        self.transition.cancel_binding();
    }

    fn lose_owner(&mut self) { self.reset_owner(true); }

    fn reset_owner(&mut self, clear_asides: bool) {
        self.invalidate_drawer();
        self.transition.disconnect();
        self.facts = SessionFacts::default();
        #[cfg(target_os = "macos")]
        self.continuation.cancel_voice();
        self.continuation.clear_queue();
        if clear_asides { self.continuation.clear_asides(); }
        self.close_panel();
        self.archive = None;
        self.goal_editor = None;
        self.pending_goal_restart = None;
        self.select_goal_after_exit = None;
        self.enter_plan_after_pause = None;
        self.feedback_form = None;
        self.claude_turn = None;
        self.next_setting = None;
        self.applying_setting = None;
        self.discovery = None;
        self.commands = Default::default();
        self.vim = Default::default();
        self.reply = None;
        self.late_material = None;
        self.preparing_files = None;
        self.queued_material_refs = None;
        self.file_retry = None;
        self.file_preview = None;
        self.thumbnails = Default::default();
        self.sent_images = Default::default();
        self.viewer = None;
        self.material_missing = false;
        if self.material_pending.take().is_some() || self.material_wait || self.rich {
            self.material_wait = true;
            self.material_recover = true;
            self.material_view = 0;
            self.tray = None;
        }
        if let Some(op) = self.submitted.take() {
            if self
                .selected
                .as_ref()
                .is_some_and(|choice| choice.key == op.binding.key)
            {
                self.selected = None;
            }
            self.unconfirmed.push(op);
        }
        self.feedback = None;
    }
    pub(crate) fn disconnect(&mut self) {
        self.lose_owner();
        self.close();
        self.tray=None;
        self.stop_id=None;
        self.connection = 0;
        self.catalog = None;
        self.request = None;
        self.pending = None;
        self.tray = None;
    }
    fn activate(&mut self, index: usize) {
        self.active = index;
        self.reveal_active.set(true);
    }
    pub(crate) fn close(&mut self) {
        self.close_panel();
        self.confirm_plan_after_pause = None;
        if let Some(Menu::Confirm(op)) = self.menu.take() {
            self.cancel_goal_exit(op.op_id);
        }

        self.blur = None;
        self.search = None;
        self.folders.clear();
        self.results.clear();
        self.search_status = None;
        self.search_coverage = Default::default();
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.active = 0;
        self.reveal_active.set(false);
        self.navigated = false;
    }
    fn install(&mut self, snap: ComposerSnapshot) {
        if self.connection != snap.connection
            || self
                .catalog
                .as_ref()
                .is_some_and(|old| old.revision >= snap.revision)
        {
            return;
        }
        let changed_scope = self
            .catalog
            .as_ref()
            .is_some_and(|old| old.scope != snap.scope || old.provider != snap.provider);
        if changed_scope {
            self.tray = None;
            let provider_changed = self.catalog.as_ref().is_some_and(|old| old.provider != snap.provider);
            self.reset_owner(provider_changed);
            self.continuation.rebind_asides(snap.scope);
        } else if snap.provider == ProviderId::Claude
            && let Some(next) = &mut self.next_setting
            && let Some(old) = &self.catalog
        {
            // Idle get_settings rotates the grants. Carry only the local
            // selection across an otherwise identical verified menu.
            let options = |e: &Entry| e.kind == Kind::Model;
            let unchanged = old.entries.iter().filter(|e| options(e))
                .map(|e| (&e.id, &e.version, &e.disabled))
                .eq(snap.entries.iter().filter(|e| options(e))
                    .map(|e| (&e.id, &e.version, &e.disabled)));
            if !unchanged {
                self.next_setting = None;
            } else if let Some(e) = snap.entries.iter().find(|e| {
                options(e) && e.id == next.key.id && e.version == next.key.version
            }) {
                next.key.source = e.source.clone();
            }
        }
        // A background change must not turn a confirmation keystroke into
        // Send for the underlying chat draft. Keep the prompt until dismissed.
        let setting = self.menu.as_ref().is_some_and(|m| m.is_model() || matches!(m, Menu::Permissions));
        let changed_setting = setting && self.catalog.as_ref().is_some_and(|old| {
            let relevant = |e: &&Entry| match self.menu {
                Some(Menu::Permissions) => e.id == "permission-value",
                _ => matches!(e.id.as_str(), "model-value" | "effort-value" | "speed-value"),
            };
            !old.entries.iter().filter(relevant).eq(snap.entries.iter().filter(relevant))
        });
        if changed_scope || self.search.is_some() {
            self.close()
        }
        self.cancel_binding();
        if let Some(Menu::Confirm(op)) = &mut self.menu
            && op.controls_goal_readonly() && op.binding.key.id == "codex-goal"
            && op.binding.key.connection == snap.connection && op.binding.key.scope == snap.scope
            && snap.control.codex_goal.as_ref().is_some_and(|v| v.ticket == op.binding.key.version)
        {
            op.binding.key.revision = snap.revision;
        }
        if let Some(Menu::CommandPanel(key)) = &mut self.menu && !changed_scope {
            key.revision = snap.revision;
        }
        if changed_setting && !changed_scope {
            // The keystroke intended for a retired option must never send the draft.
            self.active = Self::RESELECT;
        } else if !setting && !matches!(self.menu, Some(Menu::Confirm(_))) {
            self.activate(0);
        }
        self.navigated = false;
        self.catalog = Some(snap);
    }
    fn key(&self, i: usize) -> Key {
        let c = self.catalog.as_ref().unwrap();
        let e = &c.entries[i];
        Key {
            connection: c.connection,
            scope: c.scope,
            revision: c.revision,
            source: e.source.clone(),
            id: e.id.clone(),
            version: e.version.clone(),
        }
    }
    fn lookup(&self, k: &Key) -> Option<&Entry> {
        let c = self.catalog.as_ref()?;
        if c.connection != k.connection
            || c.status != Status::Ready
            || c.scope != k.scope
            || c.revision != k.revision
        {
            return None;
        }
        c.entries.iter().find(|e| {
            e.id == k.id
                && e.source == k.source
                && e.version == k.version
                && e.disabled.is_none()
                && !e.exact_only
        })
    }
    fn exact(&self, s: &str) -> Option<Key> {
        self.exact_token(s, false)
    }
    fn exact_token(&self, s: &str, dollar: bool) -> Option<Key> {
        let catalog = self.catalog.as_ref()?;
        let mut matches = catalog.entries.iter().enumerate().filter(|(_, e)| {
            !matches!(e.id.as_str(), "model-value" | "effort-value" | "speed-value" | "permission-value" | "local-copy") && e.matches(s)
                && !matches!(e.kind, Kind::Reference | Kind::Directory | Kind::File)
                && (!catalog.dollar || (e.kind == Kind::Skill) == dollar)
        });
        let (i, _) = matches.next()?;
        matches.next().is_none().then(|| self.key(i))
    }
    fn plan(&self, locale: InterfaceLocale, text: &str) -> Result<Plan, &str> {
        if self.restored.is_some() {
            return Err(locale.text("请重新确认原操作，或移除后发送原文", "Confirm the saved action or remove it to send the text."));
        }
        // An unresolved inline reference must not fall through to ordinary Send.
        // Inspect only word starts outside inline and fenced code. The owner
        // remains responsible for native parsing and for authorizing the target.
        let mut inline = None;
        if let Some(c) = &self.catalog
            && (c.dollar || c.references)
            && (self.selected.is_none()
                || self
                    .selected
                    .as_ref()
                    .is_some_and(|s| s.token.is_some() || s.use_body))
        {
            let mut offset = 0;
            let mut code = false;
            let mut tilde = false;
            for part in text.split_inclusive(char::is_whitespace) {
                let word = part.trim_end();
                let range = offset..offset + word.len();
                offset += part.len();
                if !code && !tilde && word.len() > 1 {
                    if c.references && word.starts_with('@') {
                        return Err(locale.text("请先选择引用内容", "Choose a reference first."));
                    }
                    if c.dollar && skill_word(word) {
                        if inline.is_some() {
                            return Err(locale
                                .text("请选择具体技能和来源", "Choose a skill and its source."));
                        }
                        inline = Some(range);
                    }
                }
                if !tilde && word.matches('`').count() % 2 != 0 {
                    code = !code
                }
                if !code && word.starts_with("~~~") {
                    tilde = !tilde
                }
            }
        }
        let trimmed = text.trim_start();
        let first = trimmed.split_whitespace().next().unwrap_or("");
        let start = text.len() - trimmed.len();
        let (key, token, use_body) = if let Some(ch) = &self.selected {
            if inline.is_some() && inline != ch.token {
                return Err(locale.text("请选择具体技能和来源", "Choose a skill and its source."));
            }
            (ch.key.clone(), ch.token.clone(), ch.use_body)
        } else if let Some(range) = inline {
            if first.starts_with('/') {
                return Err(locale.text("请分开提交指令", "Submit commands separately."));
            }
            self.check_discovery(locale, &text[range.start + 1..range.end], true)?;
            let key = self
                .exact_token(&text[range.start + 1..range.end], true)
                .ok_or(locale.text("请选择具体技能和来源", "Choose a skill and its source."))?;
            (key, Some(range), false)
        } else {
            let name = if let Some(name) = first.strip_prefix('/') {
                name
            } else {
                return Ok(Plan::Text);
            };
            if name.contains(['/', '\\']) {
                if let Some((prefix, _)) = name.split_once('/') {
                    self.check_discovery(locale, prefix, false)?;
                }
                return Ok(Plan::Text);
            }
            if matches!(name, "tmp" | "usr" | "etc" | "home" | "var" | "opt" | "bin") {
                return Err(locale.text(
                    "路径或指令不明确，请重新选择",
                    "This could be a path or a command. Select it again.",
                ));
            }
            if self
                .catalog
                .as_ref()
                .is_some_and(|c| c.status != Status::Ready)
            {
                return Err(locale.text(
                    "目录暂不可用，草稿已保留",
                    "Catalog unavailable. Draft kept.",
                ));
            }
            self.check_discovery(locale, name, false)?;
            let key = self.exact(name).ok_or(locale.text(
                "没有找到这条指令，请检查名称或来源",
                "Command not found. Check the name or source.",
            ))?;
            (key, Some(start..start + first.len()), false)
        };
        if let Some(c) = &self.catalog
            && c.status != Status::Ready
        {
            return Err(locale.text(
                "目录暂不可用，草稿已保留",
                "Catalog unavailable. Draft kept.",
            ));
        }
        let e = self.lookup(&key).ok_or(locale.text(
            "原操作已失效，请重新选择",
            "Action no longer available. Select it again.",
        ))?;
        if let Some(t) = &token {
            let prefix = if e.kind == Kind::Skill && self.catalog.as_ref().is_some_and(|c| c.dollar)
            {
                '$'
            } else {
                '/'
            };
            let word = text
                .get(t.clone())
                .and_then(|w| w.strip_prefix(prefix))
                .ok_or(locale.text(
                    "原操作已失效，请重新选择",
                    "Action no longer available. Select it again.",
                ))?;
            if !e.matches(word)
                || text[t.end..]
                    .chars()
                    .next()
                    .is_some_and(|c| !c.is_whitespace())
            {
                return Err(locale.text(
                    "指令已修改，请重新选择",
                    "Command changed. Select it again.",
                ));
            }
        }
        let end = token.as_ref().map_or(0, |t| t.end);
        let args = if token.is_some() || use_body {
            text.len() - text[end..].trim_start().len()..text.len()
        } else {
            0..0
        };
        if e.id == "agent-panel" {
            return if args.is_empty() { Ok(Plan::Open(key)) } else {
                Err(locale.text("请在指令面板中填写参数，草稿已保留", "Use the command panel. Draft kept."))
            };
        }
        let mut consume = if token.is_some() || use_body {
            0..text.len()
        } else {
            0..0
        };
        let mut follow_up = false;
        match e.kind {
            Kind::Skill => {
                if matches!(key.id.as_str(), "claude-skill" | "acp-skill")
                    && (text[..end].chars().any(char::is_control)
                        || !matou_native_runtime::protocol::valid_slash_skill_args(&text[end..])) {
                    return Err(locale.text(
                        "请输入一行技能参数，不含其他指令、引用或尖括号",
                        "Enter one line of arguments without other commands, mentions or angle brackets.",
                    ));
                }
                if token.is_none() && !text.trim().is_empty() && !use_body {
                    return Err(locale.text(
                        "请先确认使用当前草稿",
                        "Confirm that you want to use this draft.",
                    ));
                }
            }
            Kind::Command(mode) => {
                if mode == Args::FollowUp && (use_body || !args.is_empty())
                    && (!matou_native_runtime::protocol::valid_compact_task(&text[end..])
                        || text[end..].contains(['\n', '\r']))
                {
                    return Err(locale.text("请输入一行任务文字，不能再接另一条指令", "Enter a single-line task, without another command."));
                }
                if !args.is_empty() && mode == Args::None && key.id != "session-plan" {
                    return Err(locale.text(
                        "此会话仅支持无参指令",
                        "This command takes no arguments in this session.",
                    ));
                }
                if args.is_empty() && mode == Args::Required {
                    if key.id == "acp-plan" {
                        return Err(locale.text("请写下这次要规划的任务", "Enter the task to plan."));
                    }
                    return Err(locale.text(
                        "请填写参数或明确使用当前草稿",
                        "Enter arguments or choose Use draft.",
                    ));
                }
                if text[end..]
                    .lines()
                    .skip(1)
                    .any(|s| s.trim_start().starts_with('/'))
                {
                    return Err(locale.text("请分开提交指令", "Submit commands separately."));
                }
                follow_up = mode == Args::FollowUp && !args.is_empty();
                if follow_up {
                    consume = 0..end
                }
            }
            Kind::CopyReply if e.native=="copy" && args.is_empty() => return Ok(Plan::Open(key)),
            Kind::Model | Kind::Permission | Kind::Export | Kind::Archive | Kind::Diff if args.is_empty() => return Ok(Plan::Open(key)),
            _ => {
                return Err(locale.text(
                    "请检查参数或重新选择",
                    "Check the arguments or select again.",
                ));
            }
        }
        let binding = Binding {
            token,
            key,
            args,
            consume,
            follow_up,
        };
        if binding.key.id == "session-plan" && !binding.valid_plan_switch(text) {
            return Err(if binding.key.version == "plan-off" {
                locale.text("已在计划模式。用 /plan off 退出，正文请单独发送。",
                    "Already planning. Use /plan off to exit and send your text separately.")
            } else if binding.key.source.starts_with("dsh-plan:") {
                locale.text("用 /plan 进入计划模式，或在后面写一行任务。请勿追加其他指令。",
                    "Use /plan alone or add one line of task text. Submit commands separately.")
            } else {
                locale.text("用 /plan 进入计划模式，正文请单独发送。",
                    "Use /plan to start planning and send your text separately.")
            });
        }
        if binding.key.id == "claude-plugins" && !binding.valid_standalone(text) {
            return Err(locale.text("请单独输入 /reload-plugins", "Enter /reload-plugins on its own."));
        }
        if binding.key.id == "acp-usage" && !binding.valid_standalone(text) {
            return Err(locale.text("请单独输入 /usage", "Enter /usage on its own."));
        }
        if binding.key.id == "acp-plan" && binding.antigravity_plan_task(text).is_none() {
            return Err(locale.text(
                "请写一行任务，不含开关、其他指令、引用或尖括号",
                "Enter one task line without mode switches, commands, mentions or angle brackets.",
            ));
        }
        Ok(Plan::Bind(binding))
    }
}

#[cfg(all(test, target_os = "macos", feature = "conversation-fake"))]
impl ConversationView {
    pub(crate) fn offline_rows(&self, cx: &App) -> Vec<Key> {
        self.composer.rows(&self.input.draft.read(cx).text, cx)
            .into_iter().map(|i| self.composer.row_key(i)).collect()
    }

    pub(crate) fn offline_display(&self) -> Option<&str> {
        self.model_label()
    }

    pub(crate) fn offline_delayed_choice(&mut self, key: Key, w: &mut Window, cx: &mut Context<Self>) {
        self.choose(key, false, w, cx);
    }
}

impl Composer {
    fn invalidate_drawer(&mut self) {
        if self
            .drawer
            .0
            .borrow()
            .token
            .as_ref()
            .is_some_and(|t| t.drawer_generation == self.drawer_generation)
        {
            self.drawer.close();
        }
        self.continuation.rewind = None;
        self.drawer_generation = 0;
        self.review = Default::default();
        self.diff = None;
        self.diff_key = None;
        self.workspace_diff_cache = None;
        self.inspector.pending_return = None;
        self.continuation.reset_drawer_page();
    }
}

impl ConversationView {
    pub(crate) fn bind_drawer(&mut self, host: DrawerHost, card: &str) {
        self.composer.drawer = host;
        self.composer.drawer_card = Some(card.to_owned());
    }

    pub(crate) fn drawer_token(&self) -> Option<DrawerAsyncToken> {
        let c = &self.composer;
        let slot = c.drawer.0.borrow();
        let t = slot.token.as_ref()?;
        (t.drawer_generation == c.drawer_generation
            && t.connection == c.connection
            && t.scope == c.catalog.as_ref().map_or(0, |s| s.scope)
            && slot.workspace == self.workspace_id
            && c.card.as_ref().is_none_or(|id| id == &t.card_id)
            && c.drawer_card.as_ref().is_none_or(|id| id == &t.card_id))
        .then(|| t.clone())
    }

    fn drawer_accepts(&self, token: &DrawerAsyncToken) -> bool {
        self.drawer_token().as_ref() == Some(token)
    }

    fn drawer_request(&self, kind: DrawerKind, request_id: u64) -> bool {
        self.drawer_token()
            .is_some_and(|t| t.kind == kind && t.request_id == request_id)
    }

    fn open_drawer(
        &mut self,
        kind: DrawerKind,
        request_id: u64,
        source_version: String,
        cx: &mut Context<Self>,
    ) {
        let c = &mut self.composer;
        c.invalidate_drawer();
        c.drawer_generation = events::sequence();
        let card_id = c
            .drawer_card
            .clone()
            .or_else(|| c.card.clone())
            .unwrap_or_else(|| format!("{:?}", cx.entity_id()));
        let token = DrawerAsyncToken {
            card_id: card_id.clone(),
            scope: c.catalog.as_ref().map_or(0, |s| s.scope),
            connection: c.connection,
            drawer_generation: c.drawer_generation,
            kind,
            request_id,
            source_version,
        };
        let panel = match kind {
            DrawerKind::Aside => RightDrawer::Aside { card_id },
            DrawerKind::GitDiff => RightDrawer::GitDiff { card_id },
            DrawerKind::Files => RightDrawer::Files { card_id },
            DrawerKind::Details => RightDrawer::Details { card_id },
            DrawerKind::PreviousSegments => RightDrawer::PreviousSegments {
                card_id,
                reading: None,
            },
            DrawerKind::SkillPreview => RightDrawer::SkillPreview {
                card_id,
                token: token.clone(),
                title: self.strip_locale.text("技能预览", "Skill preview").into(),
                body: String::new(),
            },
        };
        *c.drawer.0.borrow_mut() = Slot {
            panel,
            token: Some(token),
            focus: Some(cx.focus_handle()),
            focus_pending: true,
            recording_focus: false,
            workspace: self.workspace_id.clone(),
            owner: Some(cx.entity_id()),
        };
        c.drawer.notify(cx);
        cx.notify();
    }

    fn drawer_next(&self, request_id: u64, source_version: String) {
        if let Some(mut token) = self.drawer_token() {
            token.request_id = request_id;
            token.source_version = source_version;
            self.composer.drawer.0.borrow_mut().token = Some(token);
        }
    }

    pub(crate) fn dismiss_drawer(&mut self, cx: &mut Context<Self>) {
        self.composer.invalidate_drawer();
        self.composer.drawer.notify(cx);
        cx.notify();
    }
}
impl ConversationView {
    pub(crate) fn feedback_focused(&self, w: &Window, cx: &App) -> bool {
        self.composer
            .feedback_form
            .as_ref()
            .is_some_and(|f| f.ring(cx).iter().any(|h| h.is_focused(w)))
    }
    pub(crate) fn has_drawer_host(&self) -> bool {
        self.composer.drawer.1.is_some()
    }
    pub(crate) fn pending_drawer_request(&self) -> Option<String> {
        self.pinned_request
            .as_ref()
            .filter(|id| self.request_is_pending(id))
            .map(|id| format!("{id:?}"))
    }
}

#[cfg(all(test, feature = "conversation-fake"))]
impl ConversationView {
    pub(crate) fn test_menu_open(&self) -> bool {
        self.composer.menu.is_some()
    }
    pub(crate) fn open_test_drawer_menu(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.enable_branch_actions_for_test(ProviderId::Codex);
        continuation::add_card_actions(
            &mut self.composer.catalog.as_mut().unwrap().entries,
            self.strip_locale,
        );
        self.set_engine(
            EngineState::Ready {
                idle: true,
                waiting: false,
                root_running: false,
                background_tasks: 0,
            },
            cx,
        );
        self.browse(w, cx);
    }
}
