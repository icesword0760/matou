use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Sizable,
    button::{Button, ButtonVariants},
    scroll::{ScrollableElement, Scrollbar, ScrollbarShow},
    text::TextView,
};
use matou_native_runtime::conversation::{
    ControllerError, ConversationEvent, EngineState, EventEnvelope, RequestState, Timeline,
    TimelineItem, TimelineItemId, TimelineKind, ToolStatus, WorkerCommand, WorkerEvent,
    provider::ProviderProfile,
};

#[cfg(feature = "conversation-fake")]
use matou_native_runtime::conversation::{SendInput, SendIntent};

use matou_native_runtime::{
    conversation::history::{
        HistoryItemKind, HistoryOffset, HistoryPage, ReplayPosition, ReplayRequest,
    },
    protocol::{ConversationAction, ConversationUpdate},
};

use crate::{
    conversation_cards::{self, RequestControls},
    conversation_input::{self, ConversationInput},
    conversation_skin,
    conversation_states,
    conversation_style::{ConversationStyle, RADIUS_LG, RADIUS_XL},
    skin_engine::{ResolvedSkin, SurfaceRole, SurfaceRolePalette},
};

pub use crate::card_status_strip::{ConversationStateView, HostStatus, StatusAction};

pub mod composer;
pub mod launchpad;
mod history_panel;
use history_panel::HistoryPanel;
mod history_process_group;
mod process_group;
mod process_group_view;
use process_group_view::LiveRows;
mod replay;
use replay::{HistorySurface, ReplayTimeline, RowAnchor};
mod turn_fold;

const TAIL_THRESHOLD: Pixels = px(24.);

// Height of the card content (not the whole window). The thresholds are the
// combined minimums of the timeline, request, one-line strip and composer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RequestSpace {
    Normal,
    OneMessageLine,
    CompactHeader,
    ScrollCard,
    RequestOnly,
}

impl RequestSpace {
    fn for_height(height: Pixels) -> Self {
        if height >= px(355.) {
            Self::Normal
        } else if height >= px(343.) {
            Self::OneMessageLine
        } else if height >= px(323.) {
            Self::CompactHeader
        } else if height >= px(176.) {
            Self::ScrollCard
        } else {
            // A two-row approval needs about 150pt, plus the usual 24pt of history.
            Self::RequestOnly
        }
    }

    pub(super) fn body_top_padding(self) -> f32 {
        if self == Self::RequestOnly { 4. } else { 12. }
    }

    pub(super) fn body_minimum(self) -> f32 {
        // The minimum includes the padding above the first line in short cards.
        if self == Self::Normal { 24. } else { self.body_top_padding() + 24. }
    }

    pub(super) fn compact_header(self) -> bool {
        self == Self::CompactHeader || self.scroll_card()
    }

    pub(super) fn scroll_card(self) -> bool {
        matches!(self, Self::ScrollCard | Self::RequestOnly)
    }
}

#[derive(Clone, Copy)]
enum FlowKind {
    Assistant,
    User,
    Tool,
    Other,
}

impl From<HistoryItemKind> for FlowKind {
    fn from(kind: HistoryItemKind) -> Self {
        match kind {
            HistoryItemKind::Assistant => Self::Assistant,
            HistoryItemKind::User => Self::User,
            HistoryItemKind::ToolUse | HistoryItemKind::ToolResult => Self::Tool,
            _ => Self::Other,
        }
    }
}

fn flow_gap(previous: Option<FlowKind>, next: FlowKind) -> f32 {
    use FlowKind::*;
    match (previous, next) {
        (None, _) => 16.,
        (Some(Assistant), _) | (_, Assistant) | (Some(User), Tool) => 12.,
        _ => 4.,
    }
}

/// Existing workspace operations available to a provider command. The
/// workspace owns validation, confirmation and the identity of the card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentCardAction {
    Details,
    AccountScope,
    MatouFeedback,
    AgentSettings,
    Diagnostics,
    Preferences,
    Appearance,
    Language,
    Handoff,
    ProjectInstructions,
    Branch(String, bool),
    Rename,
    Resume,
    Fork,
    Worktree,
    New,
    SwitchToTerminal,
    Close,
    OpenExternalUrl(String),
    Toast(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CardContextHud {
    pub percent: Option<f64>,
    pub used_tokens: Option<u64>,
    pub window_size: Option<u64>,
    pub project_instructions_name: Option<String>,
}

pub struct ConversationView {
    pub(crate) preferences: crate::conversation_preferences::Preferences,
    pub(crate) data_root: Option<std::path::PathBuf>,
    pub(crate) on_default_permission_changed: Option<std::rc::Rc<dyn Fn(&mut App)>>,
    pub(crate) workspace_id: Option<String>,
    pub(crate) project_folders: Vec<(String,std::path::PathBuf)>,
    requests_only: bool,
    pub agent_directory: Option<String>,
    pub agent_card_action: Option<std::rc::Rc<dyn Fn(AgentCardAction, &mut Window, &mut App)>>,
    pub launchpad: launchpad::LaunchpadState,
    pub launchpad_action: Option<launchpad::LaunchpadCallback>,
    pub(super) timeline: Timeline,
    copied_message: Option<(SharedString, Task<()>)>,
    live_rows: LiveRows,
    pub(super) provider: Option<ProviderProfile>,
    command_menu_open: bool,
    pub(crate) composer: composer::Composer,
    pub(super) skin: Arc<ResolvedSkin>,
    follow_tail: bool,
    scroll_anchor: Option<RowAnchor>,
    anchor_offset: Pixels,
    replay: ReplayTimeline,
    list: ListState,
    scrollbar_hovered: bool,
    pub(super) markdown_hscroll: crate::conversation_skin::MarkdownScrollMap,
    expanded_tools: HashSet<TimelineItemId>,
    pub(super) send_action: Option<Arc<dyn Fn(ConversationAction) -> bool>>,
    pub(super) send_command: Option<Arc<dyn Fn(WorkerCommand) -> bool>>,
    pub(super) request_controls: HashMap<TimelineItemId, RequestControls>,
    pub(super) request_in_flight: Option<TimelineItemId>,
    pub(super) pinned_request: Option<TimelineItemId>,
    request_space: Option<RequestSpace>,
    pub(super) request_scroll: ScrollHandle,
    pub(super) request_focus: Option<TimelineItemId>,
    pub(super) usage: Option<conversation_input::Usage>,
    pub(crate) hud_context: CardContextHud,
    pub(crate) context_popover_open: bool,
    pub(crate) context_ring_bounds: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    pub(super) input: ConversationInput,
    pub(super) engine: EngineState,
    pub history_open: bool,
    pub show_saved_draft: bool,
    switch_failure: Option<ConversationStateView>,
    switch_in_progress: bool,
    history_panel: HistoryPanel,
    panel_request: Option<ReplayRequest>,
    history_starts: Vec<Option<HistoryOffset>>,
    history_detail: Option<String>,
    history_pending: bool,
    history_failed: bool,
    pub history_return: Option<std::rc::Rc<dyn Fn(&mut Window, &mut App)>>,
    pub(super) retry: Option<Arc<dyn Fn() -> bool>>,
    pub(super) retrying: bool,
    pub(super) response_retry: Option<String>,
    drawer_session: Option<(u64, String)>,
    latest_worker_event: Option<(u64, u64)>,
    pub open_settings: Option<std::rc::Rc<dyn Fn(&mut Window, &mut App)>>,
    pub(super) strip: conversation_states::StripControls,
    pub(super) host_statuses: Vec<conversation_states::HostStatus>,
    pub(super) strip_commands: Option<std::rc::Rc<dyn Fn(StatusAction, &mut Window, &mut App)>>,
    pub(super) strip_locale: matou_native_core::sessions::InterfaceLocale,
    pub(super) strip_read_only: bool,
    pub(super) strip_blocked: bool,
    pub(super) backfill_failed: bool,
    pub(super) restore_status: Option<matou_native_runtime::protocol::RestoreStatus>,
    pub(super) state_surface: Option<ConversationStateView>,
    pub(super) last_error_detail: Option<String>,
    pub(super) reconnect_started_at: Option<std::time::Instant>,
    pub(super) reconnect_timed_out: bool,
    reconnect_ticker: Option<Task<()>>,
    empty_water: Option<Entity<crate::recovery_water_view::RecoveryWater>>,
}

impl ConversationView {
    pub fn new(skin: Arc<ResolvedSkin>, cx: &mut Context<Self>) -> Self {
        let list = ListState::new(0, ListAlignment::Top, px(360.));
        let view = cx.weak_entity();
        list.set_scroll_handler(move |_, _, cx| {
            let view = view.clone();
            // The list is still mutably borrowed while dispatching the scroll callback.
            cx.defer(move |cx| {
                let _ = view.update(cx, |this, cx| this.record_user_scroll(cx));
            });
        });
        Self {
            preferences: Default::default(),
            data_root: None,
            on_default_permission_changed: None,
            workspace_id:None,
            project_folders:vec![],
            requests_only:false,
            input: ConversationInput::new(&skin, cx),
            engine: EngineState::Stopped,
            history_open: false,
            show_saved_draft: false,
            switch_failure: None,
            switch_in_progress: false,
            history_panel: HistoryPanel::default(),
            panel_request: None,
            history_starts: Vec::new(),
            history_detail: None,
            history_pending: false,
            history_failed: false,
            history_return: None,
            retry: None,
            retrying: false,
            response_retry: None,
            drawer_session: None,
            latest_worker_event: None,
            open_settings: None,
            agent_directory: None,
            agent_card_action: None,
            launchpad: launchpad::LaunchpadState::default(),
            launchpad_action: None,
            strip: conversation_states::StripControls::new(cx),
            host_statuses: Vec::new(),
            strip_commands: None,
            strip_locale: Default::default(),
            strip_read_only: false,
            strip_blocked: false,
            backfill_failed: false,
            restore_status: None,
            state_surface: None,
            last_error_detail: None,
            reconnect_started_at: None,
            reconnect_timed_out: false,
            reconnect_ticker: None,
            empty_water: None,
            timeline: Timeline::default(),
            copied_message: None,
            live_rows: LiveRows::default(),
            provider: None,
            command_menu_open: false,
            composer: Default::default(),
            skin,
            follow_tail: true,
            scroll_anchor: None,
            anchor_offset: px(0.),
            replay: ReplayTimeline::default(),
            list,
            scrollbar_hovered: false,
            markdown_hscroll: Default::default(),
            expanded_tools: HashSet::new(),
            send_action: None,
            send_command: None,
            request_controls: HashMap::new(),
            request_in_flight: None,
            pinned_request: None,
            request_space: None,
            request_scroll: ScrollHandle::new(),
            request_focus: None,
            usage: None,
            hud_context: CardContextHud::default(),
            context_popover_open: false,
            context_ring_bounds: std::rc::Rc::new(std::cell::Cell::new(None)),
        }
    }

    pub fn set_card_hud(&mut self, hud: CardContextHud, cx: &mut Context<Self>) {
        if self.hud_context != hud {
            self.composer.project_instructions_name = hud.project_instructions_name.clone();
            self.hud_context = hud;
            cx.notify();
        }
    }

    pub fn dismiss_context_popover(&mut self, cx: &mut Context<Self>) {
        if self.context_popover_open {
            self.context_popover_open = false;
            cx.notify();
        }
    }

    pub(crate) fn resolved_context_hud(&self) -> Option<(f64, Option<(u64, u64)>)> {
        if let Some(percent) = self.hud_context.percent {
            let tokens = self
                .hud_context
                .used_tokens
                .zip(self.hud_context.window_size)
                .or_else(|| match self.usage {
                    Some(conversation_input::Usage::Context(used, size)) if size > 0 => {
                        Some((used, size))
                    }
                    _ => None,
                });
            return Some((percent, tokens));
        }
        if let Some(conversation_input::Usage::Context(used, size)) = self.usage
            && size > 0
        {
            return Some(((used as f64 / size as f64) * 100., Some((used, size))));
        }
        None
    }

    pub fn configure_status_strip(
        &mut self,
        locale: matou_native_core::sessions::InterfaceLocale,
        read_only: bool,
        blocked: bool,
        backfill: bool,
        host: Vec<HostStatus>,
        cx: &mut Context<Self>,
    ) {
        if (
            self.strip_locale,
            self.strip_read_only,
            self.strip_blocked,
            self.backfill_failed,
        ) != (locale, read_only, blocked, backfill)
            || self.host_statuses != host
        {
            self.strip_locale = locale;
            self.strip_read_only = read_only;
            self.strip_blocked = blocked;
            self.backfill_failed = backfill;
            self.host_statuses = host;
            self.sync_reconnect_tracking(cx);
            cx.notify();
        }
    }

    pub fn has_strip(&self) -> bool {
        self.displayed_state().is_some()
    }
    pub fn open_status_menu(&mut self, p: Point<Pixels>, w: &mut Window, c: &mut Context<Self>) {
        self.composer.close();
        self.strip.open(p, true, w, c);
        c.notify();
    }

    pub fn dismiss_status_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.strip.dismiss(window) {
            cx.notify();
        }
    }

    pub fn on_host_status_action(
        &mut self,
        action: impl Fn(StatusAction, &mut Window, &mut App) + 'static,
    ) {
        self.strip_commands = Some(std::rc::Rc::new(action));
    }

    pub fn timeline(&self) -> &Timeline {
        &self.timeline
    }

    pub fn waiting_for_decision(&self) -> bool {
        matches!(self.engine, EngineState::Ready { waiting: true, .. })
    }

    pub(super) fn configure_provider(&mut self, profile: Option<ProviderProfile>) {
        // A shell card has no provider profile. Match the isolated settings
        // fixture so its catalog passes the same owner check as a provider card.
        #[cfg(all(debug_assertions, feature = "conversation-fake"))]
        let profile = profile.or_else(|| {
            use matou_native_runtime::conversation::{ProviderId, provider::fixtures_enabled};
            if fixtures_enabled()
                && matou_native_runtime::protocol::Features::local().composer_v1
                && std::env::var("MATOU_DISABLE_LIVE_EGRESS").as_deref() == Ok("1")
                && std::env::var("MATOU_TEST_COMPOSER_CLI").as_deref() == Ok("1")
                && std::env::var("MATOU_TEST_PRIMARY_MODEL").as_deref() == Ok("codex")
            {
                return ProviderProfile::for_provider(ProviderId::Codex).ok();
            }
            None
        });
        if self.provider != profile {
            self.composer.disconnect();
            self.provider = profile;
            self.command_menu_open = false;
        }
    }

    fn observe_drawer_session(&mut self, generation: u64, session: &str, cx: &mut Context<Self>) {
        if let Some((previous, id)) = &self.drawer_session {
            if generation < *previous || (generation == *previous && session == id) { return; }
            self.dismiss_drawer(cx);
            self.composer.continuation.clear_asides();
        }
        self.drawer_session = Some((generation, session.to_owned()));
    }

    pub fn apply(&mut self, envelope: EventEnvelope, cx: &mut Context<Self>) {
        use matou_native_runtime::conversation::{ProviderId, TurnEndReason};
        if self.composer.card.as_ref().is_some_and(|id| *id != envelope.meta.card_id) {
            return;
        }
        self.expire_resume_history(&envelope);
        if !self.replay.accepts(&envelope) {
            return;
        }
        // Inspect can replay a previously delivered envelope. It still belongs
        // in the timeline, but must not reopen an old connection warning.
        let sequence = (envelope.meta.generation, envelope.meta.sequence);
        if !matches!(
            &envelope.event,
            ConversationEvent::TurnStoppedLocally { .. }
        ) && self
            .latest_worker_event
            .is_none_or(|latest| sequence > latest)
        {
            self.observe_drawer_session(envelope.meta.generation, &envelope.meta.session_id, cx);
            self.observe_setting_turn(&envelope);
            self.observe_reply(&envelope);
            if envelope.meta.provider == ProviderId::Antigravity
                && matches!(envelope.event, ConversationEvent::TurnEnded {
                    reason: TurnEndReason::Failed, detail: None, ..
                })
            {
                self.composer.feedback = Some(self.strip_locale.text(
                    "未收到完整回复，请检查模型服务后重试",
                    "No complete reply. Check the model service and try again.",
                ).into());
            }
            self.live_rows.observe_identity(&envelope.meta);
            match &envelope.event {
                ConversationEvent::ResponseRetry { turn_id, .. } => self.response_retry = Some(turn_id.clone()),
                ConversationEvent::MessageDelta { turn_id, .. } | ConversationEvent::MessageDone { turn_id, .. }
                | ConversationEvent::TurnEnded { turn_id, .. }
                    if self.response_retry.as_ref() == Some(turn_id) => self.response_retry = None,
                ConversationEvent::Ready | ConversationEvent::Error { .. } | ConversationEvent::ToolStarted { .. }
                | ConversationEvent::TurnStarted { .. } => self.response_retry = None,
                ConversationEvent::UsageUpdated {
                    input_tokens,
                    output_tokens,
                } => {
                    self.usage = Some(conversation_input::Usage::Tokens(
                        *input_tokens,
                        *output_tokens,
                    ));
                }
                ConversationEvent::ContextUsageUpdated { used, size } => {
                    self.usage = Some(conversation_input::Usage::Context(*used, *size));
                }
                _ => {}
            }
            self.latest_worker_event = Some(sequence);
            if matches!(envelope.event, ConversationEvent::Ready)
                && self.input.observe_ready(&envelope.meta)
            {
                // The last Draft may already have arrived. The editor still
                // checks snapshot, conflict, IME and pending edit ownership.
                conversation_input::sync_editor(self, cx);
            }
            if matches!(&envelope.event, ConversationEvent::Error { .. }) {
                self.state_surface = Some(if self.retrying {
                    ConversationStateView::RecoveryFailed
                } else {
                    ConversationStateView::NetworkInterrupted
                });
                self.retrying = false;
            }
        }
        let offset = self.list.logical_scroll_top();
        let incoming_request = matches!(
            &envelope.event,
            ConversationEvent::ApprovalRequested { .. }
                | ConversationEvent::QuestionRequested { .. }
        )
        .then(|| envelope.meta.clone());
        let resolution =
            if let ConversationEvent::RequestResolved { request_id, .. } = &envelope.event {
                Some((envelope.meta.generation, request_id.clone()))
            } else {
                None
            };
        if matches!(envelope.event, ConversationEvent::TurnStoppedLocally { .. }) {
            self.observe_reply(&envelope);
        }
        self.timeline.apply(envelope);
        if let Some(meta) = incoming_request
            && let Some(item) = self.timeline.items().iter().find(|item| {
                item.id.generation == meta.generation
                    && item.sequence == meta.sequence
                    && conversation_cards::request_state(&item.kind).is_some()
            })
            && let Some(request) = self.timeline.request(&item.id)
        {
            self.request_controls
                .entry(item.id.clone())
                .or_insert_with(|| RequestControls::new(&item.id, request, &self.skin, cx));
            if self
                .pinned_request
                .as_ref()
                .is_none_or(|id| self.request_is_closed(id))
                || (matches!(item.kind, TimelineKind::Question { state: RequestState::Pending, .. })
                    && !self.question_pinned())
            {
                self.open_request(item.id.clone(), cx);
            }
        }
        if let Some((generation, request)) = resolution {
            let matches_request =
                |id: &TimelineItemId| id.generation == generation && id.native_id == request;
            if self
                .request_in_flight
                .as_ref()
                .is_some_and(|id| matches_request(id) && !self.request_is_pending(id))
            {
                self.finish_request(None);
            }
            let next = self
                .pinned_request
                .as_ref()
                .filter(|id| matches_request(id) && self.request_is_closed(id))
                .and_then(|id| self.pending_requests_after(id)
                    .min_by_key(|item| !matches!(item.kind, TimelineKind::Question { .. })))
                .map(|item| item.id.clone());
            if let Some(next) = next {
                self.open_request(next, cx);
            } else if self
                .pinned_request
                .as_ref()
                .is_some_and(|id| matches_request(id) && self.request_is_closed(id))
            {
                self.pinned_request = None;
            }
        }
        self.sync_live_rows(self.replay.prefix_len(), cx);
        self.restore_scroll(offset.offset_in_item);
        cx.notify();
    }

    pub fn focus(&self) -> &FocusHandle {
        &self.input.focus
    }

    pub(super) fn has_history_binding(&self) -> bool {
        self.replay.has_history_binding()
    }

    pub fn set_skin(&mut self, skin: Arc<ResolvedSkin>, cx: &mut Context<Self>) {
        if Arc::ptr_eq(&self.skin, &skin) {
            return;
        }
        self.skin = skin;
        self.input.set_skin(&self.skin, cx);
        self.refresh_composer_editors(cx);
        for controls in self.request_controls.values() {
            controls.set_skin(&self.skin, cx);
        }
        cx.notify();
    }

    pub(crate) const RECONNECT_ESCALATION_TIMEOUT: std::time::Duration =
        std::time::Duration::from_secs(8);

    pub(crate) fn preseed_starting_if_uninitialized(&mut self, cx: &mut Context<Self>) {
        if self.engine == EngineState::Stopped
            && self.restore_status.is_none()
            && self.state_surface.is_none()
            && !self.launchpad.awaiting_choice
        {
            self.set_engine(EngineState::Starting, cx);
        }
    }

    fn is_quiet_reconnect_candidate(&self) -> bool {
        !self.strip_blocked
            && !self.retrying
            && !self.switch_in_progress
            && self.switch_failure.is_none()
            && !self.is_choose_agent_stage_visible()
            && matches!(self.engine, EngineState::Starting | EngineState::Recovering)
            && !matches!(
                self.restore_status,
                Some(
                    matou_native_runtime::protocol::RestoreStatus::Blocked(_)
                        | matou_native_runtime::protocol::RestoreStatus::Confirm { .. }
                )
            )
            && !matches!(
                self.state_surface,
                Some(
                    ConversationStateView::RecoveryFailed
                        | ConversationStateView::NetworkInterrupted
                        | ConversationStateView::UnsupportedTarget
                )
            )
            && !self.host_statuses.iter().take(1).any(|host| {
                matches!(
                    host.state,
                    ConversationStateView::ProviderRestoring
                        | ConversationStateView::PathUnavailable
                        | ConversationStateView::EgressPaused
                )
            })
    }

    pub(crate) fn quiet_reconnecting_elapsed(&self) -> Option<f32> {
        if self.reconnect_timed_out || !self.is_quiet_reconnect_candidate() {
            return None;
        }
        Some(
            self.reconnect_started_at
                .map_or(0.0, |started| started.elapsed().as_secs_f32()),
        )
    }

    fn sync_reconnect_tracking(&mut self, cx: &mut Context<Self>) {
        if !self.is_quiet_reconnect_candidate() {
            self.reconnect_started_at = None;
            self.reconnect_timed_out = false;
            self.reconnect_ticker = None;
            return;
        }
        let started = *self
            .reconnect_started_at
            .get_or_insert_with(std::time::Instant::now);
        if started.elapsed() >= Self::RECONNECT_ESCALATION_TIMEOUT {
            self.reconnect_timed_out = true;
            self.reconnect_ticker = None;
            return;
        }
        if !self.reconnect_timed_out && self.reconnect_ticker.is_none() {
            const TICK: std::time::Duration = std::time::Duration::from_millis(80);
            self.reconnect_ticker = Some(cx.spawn(async move |this, cx| {
                let mut ticks: u32 = 0;
                loop {
                    cx.background_executor().timer(TICK).await;
                    ticks = ticks.saturating_add(1);
                    let simulated_elapsed = TICK.saturating_mul(ticks);
                    let keep_going = this
                        .update(cx, |view, cx| {
                            let wall_elapsed = view
                                .reconnect_started_at
                                .map_or(std::time::Duration::ZERO, |t| t.elapsed());
                            if simulated_elapsed >= Self::RECONNECT_ESCALATION_TIMEOUT
                                || wall_elapsed >= Self::RECONNECT_ESCALATION_TIMEOUT
                            {
                                view.reconnect_timed_out = true;
                                view.reconnect_ticker = None;
                                cx.notify();
                                return false;
                            }
                            let active = view.quiet_reconnecting_elapsed().is_some();
                            if !active {
                                view.reconnect_ticker = None;
                            }
                            cx.notify();
                            active
                        })
                        .unwrap_or(false);
                    if !keep_going {
                        break;
                    }
                }
            }));
        }
    }

    fn displayed_state(&self) -> Option<ConversationStateView> {
        if self.strip_blocked {
            return None;
        }
        if let Some(host) = self.host_statuses.first()
            && matches!(host.state, ConversationStateView::ProviderRestoring | ConversationStateView::PathUnavailable | ConversationStateView::EgressPaused)
        {
            return Some(host.state);
        }
        if self.quiet_reconnecting_elapsed().is_some()
            && (self.restore_status
                == Some(matou_native_runtime::protocol::RestoreStatus::Checking)
                || (matches!(self.engine, EngineState::Starting | EngineState::Recovering)
                    && self.restore_status.is_none()
                    && self.state_surface.is_none()))
        {
            return None;
        }
        if self.restore_status.is_some() {
            return Some(ConversationStateView::RestoreUnverified);
        }
        if self.retrying || self.switch_in_progress {
            return Some(ConversationStateView::LoadingHistory);
        }
        if let Some(status) = self
            .host_statuses
            .first()
            .filter(|s| s.state != ConversationStateView::TasksStopped)
        {
            return Some(status.state);
        }
        self.engine_status()
            .or(self
                .backfill_failed
                .then_some(ConversationStateView::BackfillFailed))
            .or_else(|| self.host_statuses.first().map(|s| s.state))
    }

    fn engine_status(&self) -> Option<ConversationStateView> {
        if self.retrying || self.switch_in_progress {
            return Some(ConversationStateView::LoadingHistory);
        }
        if self.state_surface == Some(ConversationStateView::UnsupportedTarget) {
            return self.state_surface;
        }
        if let Some(failure) = self.switch_failure {
            return Some(failure);
        }
        match self.engine {
            EngineState::Starting if !self.replay.has_history_binding() => self.state_surface,
            EngineState::Starting | EngineState::Recovering | EngineState::Switching => self
                .state_surface
                .or(Some(ConversationStateView::LoadingHistory)),
            EngineState::StopUnconfirmed => Some(ConversationStateView::StopUnconfirmed),
            EngineState::RecoveryFailed => match self.state_surface {
                Some(ConversationStateView::RestoreUnverified | ConversationStateView::NetworkInterrupted) => self.state_surface,
                _ => Some(ConversationStateView::RecoveryFailed),
            },
            _ => self.state_surface,
        }
    }

    pub(super) fn set_engine(&mut self, state: EngineState, cx: &mut Context<Self>) {
        if matches!(
            state,
            EngineState::Starting | EngineState::Recovering | EngineState::Switching
        ) && self.engine != state
        {
            self.state_surface = None;
        }
        if matches!(
            state,
            EngineState::RecoveryFailed | EngineState::StopUnconfirmed
        ) {
            self.retrying = false;
        }
        if self.engine != state {
            if !matches!(state, EngineState::Ready { .. }) {
                self.input.abort_history_edit(cx);
            }
            self.composer.engine_changed(state);
        }
        self.engine = state;
        self.show_saved_draft = self.switch_failure.is_some()
            && matches!(
                state,
                EngineState::StopUnconfirmed | EngineState::RecoveryFailed
            );
        if matches!(state, EngineState::Ready { .. })
            && matches!(
                self.state_surface,
                Some(
                    ConversationStateView::NetworkInterrupted
                        | ConversationStateView::RecoveryFailed
                        | ConversationStateView::RestoreUnverified
                        | ConversationStateView::UnsupportedTarget
                )
            )
        {
            self.state_surface = None;
        }
        if matches!(state, EngineState::Ready { .. }) {
            if self.retrying {
                self.switch_failure = None;
            }
            self.retrying = false;
            self.last_error_detail = None;
        }
        self.input.sync_engine(state);
        self.reconcile_next_setting();
        self.sync_reconnect_tracking(cx);
        cx.notify();
    }

    pub(super) fn handle_worker_event(&mut self, event: WorkerEvent, cx: &mut Context<Self>) {
        match event {
            WorkerEvent::Facts(..) | WorkerEvent::SentImages(..) | WorkerEvent::QuestionSubmission(..) => {}
            WorkerEvent::Envelope(envelope) => self.apply(envelope, cx),
            WorkerEvent::State(state) => self.set_engine(state, cx),
            WorkerEvent::Receipt(receipt) => {
                self.input.receipt(receipt, self.engine, cx);
                cx.notify();
            }
            WorkerEvent::Error(error) => {
                let message = match &error {
                    ControllerError::Adapter(error) if !error.message.is_empty() => {
                        format!("没能提交答复。{}", error.message)
                    }
                    _ => "没能提交答复，请查看请求是否仍然有效。".into(),
                };
                if !self.finish_request(Some(message)) {
                    let notice = match &error {
                        ControllerError::Adapter(error) if error.code == "COMPOSER_COMMAND_UNAVAILABLE" => {
                            Some("未发送：指令当前不可用，草稿已保留")
                        }
                        ControllerError::Adapter(error) if error.code == "COMPOSER_INPUT_REJECTED" => {
                            if error.message.contains("64 KB") {
                                Some("未发送：草稿超出 64 KB 上限，草稿已保留")
                            } else if error.message.contains("slash command") {
                                Some("未发送：请检查行首斜杠指令或参数，草稿已保留")
                            } else if error.message.contains("@reference") {
                                Some("未发送：请检查未解析的 @引用、$技能或未闭合注释，草稿已保留")
                            } else {
                                Some("未发送，请检查指令或引用，草稿已保留")
                            }
                        }
                        ControllerError::Adapter(error) if error.code == "WAITING_FOR_ANSWER" => {
                            Some("请先处理待答请求，草稿已保留")
                        }
                        _ => None,
                    };
                    if !self.input.fail_send(self.engine, notice) {
                        self.last_error_detail = Some(match &error {
                            ControllerError::Adapter(e) if !e.message.trim().is_empty() => {
                                format!("{}: {}", e.code, e.message)
                            }
                            _ => error.to_string(),
                        });
                        let retrying = std::mem::take(&mut self.retrying);
                        self.state_surface = Some(match &error {
                            ControllerError::UnsupportedMode(_) => ConversationStateView::UnsupportedTarget,
                            ControllerError::Adapter(e) if e.code == "unsupported" => {
                                ConversationStateView::UnsupportedTarget
                            }
                            ControllerError::Adapter(e) if e.code == "NETWORK_INTERRUPTED" => {
                                ConversationStateView::NetworkInterrupted
                            }
                            _ if retrying || matches!(
                                self.engine,
                                EngineState::Starting | EngineState::Recovering | EngineState::RecoveryFailed
                            ) => ConversationStateView::RecoveryFailed,
                            _ => ConversationStateView::NetworkInterrupted,
                        });
                        self.sync_reconnect_tracking(cx);
                    }
                }
                cx.notify();
            }
        }
    }

    pub(super) fn handle_runtime_update(
        &mut self,
        update: ConversationUpdate,
        cx: &mut Context<Self>,
    ) {
        match update {
            ConversationUpdate::Restore(status) => {
                use matou_native_runtime::protocol::RestoreStatus::*;
                self.retrying = false;
                self.state_surface = None;
                self.restore_status = match status {
                    Restored => {
                        self.permission_reverified();
                        None
                    }
                    Blocked(_) => {
                        self.set_engine(EngineState::RecoveryFailed, cx);
                        Some(status)
                    }
                    Checking | Confirm { .. } => {
                        self.set_engine(EngineState::Recovering, cx);
                        Some(status)
                    }
                };
                self.sync_reconnect_tracking(cx);
                cx.notify();
            }
            ConversationUpdate::Composer(event) => self.receive_composer(event,cx),
            ConversationUpdate::AwaitingAgentChoice(awaiting) => {
                let was_awaiting = self.launchpad.awaiting_choice;
                self.launchpad.awaiting_choice = awaiting;
                self.launchpad.igniting = false;
                self.sync_reconnect_tracking(cx);
                if was_awaiting
                    && !awaiting
                    && let Some(request) = &self.composer.request
                {
                    let _ = request(composer::ComposerRequest::Refresh(0));
                }
            }
            ConversationUpdate::Mode(_)
            | ConversationUpdate::SwitchConfirmation { .. }
            => {}
            ConversationUpdate::SwitchFinished(_) => {
                self.switch_failure = None;
                self.switch_in_progress = false;
            }
            ConversationUpdate::SwitchStarted => {
                self.switch_in_progress = true;
                self.switch_failure = None;
                self.set_engine(EngineState::Switching, cx);
            }
            ConversationUpdate::SwitchFailed(error) => {
                self.switch_in_progress = false;
                use matou_native_runtime::conversation::switching::SwitchError;
                let state = match error {
                    SwitchError::StopUnconfirmed => Some(EngineState::StopUnconfirmed),
                    SwitchError::RecoveryFailed { .. } => Some(EngineState::RecoveryFailed),
                    _ => None,
                };
                if let Some(state) = state {
                    self.switch_failure = Some(if state == EngineState::StopUnconfirmed { ConversationStateView::SwitchStopUnconfirmed } else { ConversationStateView::SwitchRecoveryFailed });
                    self.set_engine(state, cx);
                }
            }
            ConversationUpdate::Envelope(envelope) => self.apply(envelope, cx),
            ConversationUpdate::State(state) => self.set_engine(state, cx),
            ConversationUpdate::Receipt(receipt) => {
                self.handle_worker_event(WorkerEvent::Receipt(receipt), cx)
            }
            ConversationUpdate::Draft(draft) => {
                // The GPUI editor observer may still be queued behind this frame.
                if self.input.awaiting_receipt() && self.input.authority.as_ref().is_some_and(|base|
                    base.generation == draft.generation && base.version.checked_add(1) == Some(draft.version))
                {
                    conversation_input::sync_editor(self, cx);
                }
                let previous = self.input.authority.as_ref().map(|base| base.generation.clone());
                self.input.accept_draft(draft, None, &self.skin, cx);
                if self.input.authority.as_ref().is_some_and(|current| previous.as_ref() != Some(&current.generation)) {
                    self.restore_draft_view(cx);
                }
                conversation_input::sync_editor(self, cx);
                self.sync_composer_draft(cx);
            }
            ConversationUpdate::DraftEdited { draft, accepted, request_id } => {
                self.input
                    .accept_draft(draft, Some((accepted, request_id)), &self.skin, cx);
                conversation_input::sync_editor(self, cx);
                self.sync_composer_draft(cx);
            }
            ConversationUpdate::History { page, tail } => {
                self.history_pending = false;
                if self.history_open {
                    self.receive_legacy_history(page, tail, cx);
                }
            }
            ConversationUpdate::HistoryBinding(binding) => {
                self.observe_drawer_session(binding.generation, &binding.session_id, cx);
                self.bind_history(binding, cx);
            }
            ConversationUpdate::HistoryResult { request, result } => {
                self.receive_history(request, result, cx)
            }
            // Inspect sends State then Error. Retry can return only Error.
            // Keep the local refusal out of request errors and their raw text.
            ConversationUpdate::Error { code, message }
                if matches!(code.as_str(), "CONVERSATION_RESTORE_FAILED" | "CONVERSATION_REQUEST_FAILED")
                    && message == matou_native_runtime::owner::UNVERIFIED_RESTORE_MESSAGE =>
            {
                self.last_error_detail = Some(message);
                self.state_surface = Some(ConversationStateView::RestoreUnverified);
                self.set_engine(EngineState::RecoveryFailed, cx);
            }
            ConversationUpdate::Error { code, message }
                if code == "CONVERSATION_RESTORE_FAILED"
                    || (self.retrying && code == "CONVERSATION_REQUEST_FAILED") =>
            {
                self.retrying = false;
                if !message.trim().is_empty() {
                    self.last_error_detail = Some(message);
                }
                if !matches!(
                    self.restore_status,
                    Some(matou_native_runtime::protocol::RestoreStatus::Blocked(_))
                ) {
                    self.restore_status = None;
                    self.state_surface = Some(ConversationStateView::RecoveryFailed);
                }
            }
            ConversationUpdate::Error { code, message } => {
                if !matches!(code.as_str(), "DRAFT_VERSION_MISMATCH" | "STALE_GENERATION" | "STALE_WORKER") {
                    self.handle_worker_event(
                        WorkerEvent::Error(ControllerError::Adapter(
                            matou_native_runtime::conversation::AdapterError {
                                code,
                                message,
                                retryable: false,
                            },
                        )),
                        cx,
                    );
                }
            }
        }
        cx.notify();
    }

    fn request_history(&mut self, from: Option<HistoryOffset>) {
        self.request_panel(ReplayPosition::Latest, from);
    }

    fn close_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.history_open = false;
        self.history_panel = HistoryPanel::default();
        self.panel_request = None;
        self.history_starts.clear();
        self.history_detail = None;
        self.history_pending = false;
        self.history_failed = false;
        if let Some(return_to_terminal) = self.history_return.take() {
            return_to_terminal(window, cx);
        } else {
            window.focus(&self.input.focus);
        }
        cx.notify();
    }

    pub(super) fn finish_request(&mut self, error: Option<String>) -> bool {
        let Some(id) = self.request_in_flight.take() else {
            return false;
        };
        if let Some(controls) = self.request_controls.get_mut(&id) {
            controls.finish(error);
        }
        true
    }

    fn question_pinned(&self) -> bool {
        self.pinned_request.as_ref().and_then(|id| self.timeline.item(id))
            .is_some_and(|item| matches!(item.kind, TimelineKind::Question { .. }))
    }

    fn open_request(&mut self, id: TimelineItemId, cx: &mut Context<Self>) {
        self.pinned_request = Some(id);
        self.request_focus = self
            .pinned_request
            .clone()
            .filter(|request| self.request_is_pending(request));
        self.request_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    pub fn owns_vertical_scroll_at(&self, position: Point<Pixels>, cx: &App) -> bool {
        !(self.history_open && self.send_action.is_some())
            && (self.list.viewport_bounds().contains(&position)
                || self.input.draft.read(cx).contains_position(position)
                || self.composer.owns_vertical_scroll_at(position, cx)
                || (self.pinned_request.is_some()
                    && self.request_scroll.max_offset().height > px(0.)
                    && self.request_scroll.bounds().contains(&position)))
    }

    pub fn has_unsent_empty_conversation(&self) -> bool {
        self.timeline.items().is_empty()
            && self.replay.is_empty()
            && !self.composer.has_submitted()
    }

    pub(super) fn distance_from_tail(&self) -> Pixels {
        self.list.max_offset_for_scrollbar().height + self.list.scroll_px_offset_for_scrollbar().y
    }

    #[cfg(test)]
    pub(super) fn timeline_viewport(&self) -> Bounds<Pixels> {
        self.list.viewport_bounds()
    }

    /// Rendering a pending request can happen inside the list's own layout.
    /// Use the size measured by the enclosing canvas, never reborrow the list.
    pub(super) fn request_panel_width(&self) -> f32 {
        let width = f32::from(self.live_rows.viewport.get().width);
        (width - 2. * crate::conversation_style::SCROLL_GUTTER)
            .min(crate::conversation_style::CONTENT_WIDTH)
    }

    fn request_state(&self, id: &TimelineItemId) -> Option<RequestState> {
        self.timeline
            .item(id)
            .and_then(|item| conversation_cards::request_state(&item.kind))
    }

    fn request_is_pending(&self, id: &TimelineItemId) -> bool {
        self.request_state(id) == Some(RequestState::Pending)
    }

    fn request_is_closed(&self, id: &TimelineItemId) -> bool {
        matches!(
            self.request_state(id),
            Some(
                RequestState::Acknowledged
                    | RequestState::Cancelled
                    | RequestState::Expired
                    | RequestState::DeliveryUnknown
            )
        )
    }

    fn pending_requests_after<'a>(
        &'a self,
        current: &'a TimelineItemId,
    ) -> impl Iterator<Item = &'a TimelineItem> {
        let (earlier, later) = self
            .timeline
            .items()
            .split_at(self.timeline.anchor_after(current).unwrap_or(0));
        later.iter().chain(earlier).filter(move |item| {
            &item.id != current
                && conversation_cards::request_state(&item.kind) == Some(RequestState::Pending)
        })
    }

    pub(super) fn other_pending_request(&self) -> Option<&TimelineItemId> {
        let current = self.pinned_request.as_ref()?;
        let mut pending = self.pending_requests_after(current);
        pending
            .next()
            .filter(|_| self.request_is_pending(current) || pending.next().is_some())
            .map(|item| &item.id)
    }

    pub(super) fn request_space(&self, window: &Window) -> RequestSpace {
        self.request_space
            .unwrap_or_else(|| RequestSpace::for_height(window.viewport_size().height))
    }

    fn render_pinned_request(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let current = self.pinned_request.clone()?;
        if matches!(self.timeline.item(&current)?.kind, TimelineKind::Question { .. }) {
            let panel = conversation_cards::render_question(self, &current, window, cx)?;
            let short = self.request_space(window).scroll_card();
            return Some(div().debug_selector(|| format!("conversation-pinned-{}", current.native_id))
                .flex().flex_col().items_center().min_h_0()
                .px(px(crate::conversation_style::SCROLL_GUTTER))
                .when(short, |area| area.py(px(4.)).relative()
                    .child(nested_scroll_capture(self.request_scroll.clone(), Vec::new(), true)))
                .when(!short, |area| area.pt(px(6.)).pb(px(10.)).on_scroll_wheel(stop_vertical_scroll))
                .child(panel));
        }
        let panel = conversation_cards::render_approval(self, &current, window, cx)?;
        self.request_focus = None;
        let current_pending = self.request_is_pending(&current);
        let space = self.request_space(window);
        let scroll_card = space.scroll_card();
        Some(
            div()
                .debug_selector(|| format!("conversation-pinned-{}", current.native_id))
                .relative()
                .px(px(crate::conversation_style::SCROLL_GUTTER))
                .pt(px(if scroll_card { 4. } else { 8. }))
                .pb(px(if scroll_card { 4. } else { 12. }))
                // Reserve the request header, one line of its scrollable body and
                // one action row before the multiline composer takes more space.
                .min_h_0()
                // Guarantee line-overlap wheel clamping on every pinned approval
                // so a single mouse-wheel notch can never skip unread command text.
                .child(nested_scroll_capture(self.request_scroll.clone(), Vec::new(), true))
                // When the whole card scrolls, reserve the actual height of
                // wrapped actions instead of clipping them to one row.
                .when(scroll_card, |area| area.flex_none())
                .when(current_pending && !scroll_card, |area| {
                    let header = if space.compact_header() {
                        18.
                    } else {
                        38.
                    };
                    area.min_h(px(8.
                        + 12.
                        + 2.
                        + header
                        + space.body_minimum()
                        + 64.))
                })
                .flex()
                .flex_col()
                .items_center()
                .gap(px(3.))
                .when(!scroll_card, |area| area.on_scroll_wheel(stop_vertical_scroll))
                .child(panel)
                .when_some(self.other_pending_request().cloned(), |area, id| {
                    area.child(
                        Button::new(("next-request", cx.entity_id()))
                            .debug_selector(|| "conversation-other-requests".into())
                            .small()
                            .ghost()
                            .child(conversation_skin::label(self.strip_locale.text("下一个审批", "Next approval"), self.colors().text))
                            .on_click(
                                cx.listener(move |view, _, _, cx| {
                                    view.open_request(id.clone(), cx)
                                }),
                            ),
                    )
                })
                .when(!current_pending, |area| {
                    area.child(
                        Button::new(("close-request", cx.entity_id()))
                            .debug_selector(|| "conversation-request-close".into())
                            .small()
                            .ghost()
                            .child(conversation_skin::label(self.strip_locale.text("收起请求", "Collapse request"), self.colors().text))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.pinned_request = None;
                                cx.notify();
                            })),
                    )
                }),
        )
    }

    #[cfg(test)]
    pub(super) fn follows_tail(&self) -> bool {
        self.follow_tail
    }

    pub fn set_follow_tail(&mut self, follow: bool) {
        self.follow_tail = follow;
        if follow {
            // A precise wheel can advance less than the follow threshold per event.
            // Keep its position here; incoming content restores the tail when needed.
            self.scroll_anchor = None;
        } else {
            let offset = self.list.logical_scroll_top();
            self.scroll_anchor = self.anchor_at(offset.item_ix);
            self.anchor_offset = offset.offset_in_item;
        }
    }

    fn record_user_scroll(&mut self, cx: &mut Context<Self>) {
        let top = self.list.logical_scroll_top();
        let distance = self.distance_from_tail();
        let loading_earlier_history = !self.follow_tail
            && self.replay.pending_before_autoload();
        if !loading_earlier_history {
            self.set_follow_tail(top.item_ix == self.row_count() || distance < TAIL_THRESHOLD);
        }
        self.maybe_autoload_earlier(top, cx);
        cx.notify();
    }

    fn colors(&self) -> SurfaceRolePalette {
        self.skin.surface(SurfaceRole::Document)
    }

    fn tool_glyph(
        &self,
        style: &ConversationStyle,
        status: Option<ToolStatus>,
    ) -> (&'static str, u32) {
        match status {
            Some(ToolStatus::Succeeded) => ("✓", style.secondary),
            Some(ToolStatus::Failed) => ("✕", self.colors().danger),
            Some(ToolStatus::Cancelled) => ("–", style.caption),
            None => ("…", style.tertiary),
        }
    }

    /// Shared disclosure row for live and replayed tool calls. The summary
    /// stays a 24px line; the expanded body is a separate code-surface card.
    fn tool_disclosure<F>(
        &self,
        style: &ConversationStyle,
        name: &str,
        status: Option<ToolStatus>,
        summary: &str,
        body: &conversation_cards::ToolDetails,
        expanded: bool,
        button_key: SharedString,
        details_selector: Option<String>,
        details_scroll: Option<[ScrollHandle; 2]>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_toggle: F,
    ) -> Div
    where
        F: Fn(&mut ConversationView, &mut Window, &mut Context<ConversationView>) + 'static,
    {
        let (glyph, glyph_color) = self.tool_glyph(style, status);
        let summary = summary.trim_end();
        let (summary, suffix) = summary.rsplit_once(char::is_whitespace)
            .filter(|(_, last)| last.strip_prefix('+').is_some_and(|n| {
                !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
            }))
            .map_or((summary, None), |(text, count)| (text, Some(count)));
        let on_toggle = std::rc::Rc::new(on_toggle);
        let arrow_toggle = on_toggle.clone();
        let row_key = SharedString::from(format!("{button_key}:row"));
        let body_key = SharedString::from(format!("{button_key}:body"));
        let toggle = Button::new(button_key)
            .ghost()
            .small()
            .text_size(px(12.))
            .text_color(rgba(style.tertiary))
            .child(conversation_skin::label(
                if expanded { "⌄" } else { "›" },
                style.tertiary,
            ))
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                arrow_toggle(view, window, cx)
            }));
        let toggle: AnyElement = if let Some(selector) = details_selector {
            div()
                .debug_selector(move || selector.clone().into())
                .child(toggle)
                .into_any_element()
        } else {
            toggle.into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .child(
                div()
                    .id(row_key)
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        on_toggle(view, window, cx)
                    }))
                    .h(px(style.tool_row_height))
                    .flex()
                    .items_center()
                    .min_w_0()
                    .text_size(px(13.))
                    .line_height(px(24.))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(rgba(style.secondary))
                    .debug_selector(|| "conversation-tool-summary-row".into())
                    .child(
                        div()
                            .debug_selector(|| format!("conversation-tool-icon-{glyph}"))
                            .size(px(16.))
                            .mr(px(6.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(16.))
                            .line_height(px(16.))
                            .text_color(rgba(glyph_color))
                            .child(glyph),
                    )
                    .child(
                        div()
                            .debug_selector(|| "conversation-tool-title".into())
                            .max_w(relative(0.45))
                            .truncate()
                            .child(SharedString::from(name.to_owned())),
                    )
                    .child(
                        div()
                            .debug_selector(|| "conversation-tool-separator".into())
                            .mx(px(8.))
                            .size(px(2.))
                            .flex_none()
                            .rounded_full()
                            .bg(rgba(style.caption)),
                    )
                    .child(
                        div()
                            .debug_selector(|| "conversation-tool-summary".into())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(summary.lines().collect::<Vec<_>>().join(" "))),
                    )
                    .when_some(suffix, |row, count| row.child(
                        div().debug_selector(|| "conversation-tool-count".into())
                            .flex_none().whitespace_nowrap().ml(px(4.))
                            .child(SharedString::from(count.to_owned())),
                    ))
                    .child(div().ml(px(6.)).flex_none().debug_selector(|| "conversation-tool-arrow".into()).child(toggle)),
            )
            .when(expanded, |panel| {
                let standalone = details_scroll.is_none();
                let scrolls = details_scroll.unwrap_or_else(|| {
                    window.use_keyed_state(body_key.clone(), cx, |_, _| {
                        [ScrollHandle::new(), ScrollHandle::new()]
                    }).read(cx).clone()
                });
                let mut card = div()
                    .debug_selector(|| "conversation-tool-detail-card".into())
                    .relative()
                    .ml(px(4.))
                    .my(px(4.))
                    .border(px(0.5))
                    .border_color(rgba(style.border_l1))
                    .rounded(px(RADIUS_LG))
                    .bg(rgba(style.code_bg))
                    .overflow_hidden()
                    .font_family(if cfg!(windows) { "Consolas" } else { "Menlo" })
                    .text_size(px(style.tool_detail_font))
                    .line_height(px(style.tool_detail_line))
                    .text_color(rgba(style.secondary));
                for (index, (label, text)) in [
                    ("IN", body.input.as_deref()),
                    ("OUT", body.output.as_deref()),
                ].into_iter().enumerate() {
                    let Some(text) = text else { continue };
                    if index == 1 && body.input.is_some() {
                        card = card.child(div().h(px(0.5)).bg(rgba(style.border_l2)));
                    }
                    let key = SharedString::from(format!("{body_key}:{label}"));
                    let scroll = &scrolls[index];
                    let content = replay::selectable_text(key.clone(), text, window, cx);
                    let section = div()
                        .relative()
                        .debug_selector(move || format!("conversation-tool-{label}"))
                        .flex()
                        .px(px(16.))
                        .gap(px(14.))
                        .child(div().flex_none().pt(px(12.)).text_color(rgba(style.caption)).child(label))
                        .child(
                            div().id(key)
                                .flex_1().min_w_0().max_h(px(150.))
                                .py(px(12.))
                                .overflow_y_scroll().track_scroll(scroll)
                                .when(index == 1 && status == Some(ToolStatus::Failed), |out| {
                                    out.text_color(rgba(self.colors().danger))
                                })
                                .child(div()
                                    .debug_selector(move || format!("conversation-tool-{label}-text"))
                                    .whitespace_normal()
                                    .child(content)),
                        )
                        .vertical_scrollbar(scroll);
                    card = card.child(section);
                }
                panel.child(card.when(standalone, |card| {
                    card.child(nested_scroll_capture(
                        ScrollHandle::new(), scrolls.into_iter().collect(), false,
                    ))
                }))
            })
    }

    fn render_live_tool(
        &self,
        item: &TimelineItem,
        style: &ConversationStyle,
        details_scroll: Option<[ScrollHandle; 2]>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let TimelineKind::Tool {
            name,
            status,
            detail,
            collapsed,
            ..
        } = &item.kind
        else {
            return div();
        };
        let expanded = !collapsed || self.expanded_tools.contains(&item.id);
        let id = item.id.clone();
        let summary = conversation_cards::visible_arguments(&detail.input, self.strip_locale);
        let body = if expanded {
            conversation_cards::format_tool_details(
                Some(&detail.input),
                &detail.stream,
                detail.output.as_ref(),
            )
        } else {
            conversation_cards::ToolDetails::default()
        };
        let button_key = SharedString::from(format!("{:?}:{:?}", cx.entity_id(), item.id));
        div().child(
            self.tool_disclosure(
                style,
                name,
                *status,
                &summary,
                &body,
                expanded,
                button_key,
                None,
                details_scroll,
                window,
                cx,
                move |view, _, cx| {
                    if !view.expanded_tools.remove(&id) {
                        view.expanded_tools.insert(id.clone());
                    }
                    cx.notify();
                },
            )
            .id(("conversation-tool", item.sequence)),
        )
    }

    fn photo_row(
        column: Div,
        style: ConversationStyle,
        item_key: SharedString,
        images: Vec<crate::conversation_materials::PreviewImage>,
        body: Option<impl IntoElement>,
        cx: &mut Context<Self>,
    ) -> Div {
        let tiles = images.len() > 1;
        let gallery = div().w_full().min_w_0().flex().flex_wrap().justify_end().gap(px(10.))
            .children(images.into_iter().enumerate().map(|(index, image)| {
                let size = image.thumb.size(0);
                let w = u32::from(size.width) as f32;
                let h = u32::from(size.height) as f32;
                let (w, h) = if tiles { (64., 64.) } else { (w.min(h * 4.), h.min(w * 4.)) };
                div()
                    .id(SharedString::from(format!("{item_key}:image:{index}")))
                    .cursor_pointer().flex_none()
                    .debug_selector(|| "conversation-sent-image".into())
                    .w(px(w.max(44.))).max_w_full().h(px(h.max(44.)))
                    .rounded(px(RADIUS_XL)).border(px(0.5)).border_color(rgba(style.border_l2))
                    .overflow_hidden().child(img(image.thumb.clone()).size_full()
                        .rounded(px(RADIUS_XL)).object_fit(ObjectFit::Cover))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        view.inspect_image(image.clone(), window, cx);
                    }))
            }));
        column.flex().flex_col().items_end().gap(px(8.)).child(gallery)
            .when_some(body, |col, text| col.child(user_row(div().w_full(), style, text)))
    }

    fn compaction_marker(&self, style: &ConversationStyle, unconfirmed_task: bool) -> Div {
        div()
            .border_t_1()
            .border_color(rgba(style.border_l1))
            .pt(px(8.))
            .text_size(px(12.))
            .line_height(px(20.))
            .text_color(rgba(style.tertiary))
            .child(if unconfirmed_task {
                self.strip_locale.text("会话上下文已压缩 · 任务送达未确认", "Context compacted · Follow-up unconfirmed")
            } else {
                self.strip_locale.text("会话上下文已压缩", "Context compacted")
            })
    }

    fn missing_reply_note(&self, style: &ConversationStyle) -> Div {
        div().text_size(px(12.)).text_color(rgba(style.secondary))
            .child(self.strip_locale.text("未记录回复", "No recorded reply"))
    }

    fn turn_tail_actions(
        &self,
        key: SharedString,
        timestamp_ms: Option<u64>,
        position_id: String,
        branch_unavailable: bool,
        text: String,
        style: ConversationStyle,
        cx: &mut Context<Self>,
    ) -> Div {
        let copied = self.copied_message.as_ref().is_some_and(|(id, _)| id == &key);
        let tip = if copied {
            self.strip_locale.text("已复制", "Copied")
        } else {
            self.strip_locale.text("复制原文", "Copy original text")
        };
        let time = timestamp_ms.and_then(|ms| message_time(ms, self.strip_locale));
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .text_color(rgba(style.tertiary))
            .text_size(px(13.))
            .line_height(px(24.))
            .children(self.row_action_with_state(position_id, false, branch_unavailable, cx))
            .when(!text.is_empty(), |row| {
                row.child(
                    Button::new(SharedString::from(format!("{key}:copy")))
                        .debug_selector(|| "conversation-message-copy".into())
                        .ghost()
                        .with_size(px(28.))
                        .size(px(28.))
                        .rounded(px(8.))
                        .p_0()
                        .tooltip(tip)
                        .child(
                            svg()
                                .size(px(15.))
                                .text_color(rgba(style.tertiary))
                                .path(if copied {
                                    "icons/check.svg"
                                } else {
                                    "icons/copy.svg"
                                }),
                        )
                        .on_click(cx.listener(move |view, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                            let task = cx.spawn(async move |this, cx| {
                                cx.background_executor()
                                    .timer(std::time::Duration::from_millis(1500))
                                    .await;
                                let _ = this.update(cx, |view, cx| {
                                    view.copied_message = None;
                                    cx.notify();
                                });
                            });
                            view.copied_message = Some((key.clone(), task));
                            cx.notify();
                        })),
                )
            })
            .children(time)
    }

    fn message_actions(
        &self,
        key: SharedString,
        timestamp_ms: Option<u64>,
        position: Option<(String, bool)>,
        missing_reply: bool,
        text: String,
        style: ConversationStyle,
        cx: &mut Context<Self>,
    ) -> Div {
        let copied = self.copied_message.as_ref().is_some_and(|(id, _)| id == &key);
        let tip = if copied {
            self.strip_locale.text("已复制", "Copied")
        } else {
            self.strip_locale.text("复制原文", "Copy original text")
        };
        let time = timestamp_ms.and_then(|ms| message_time(ms, self.strip_locale));
        div().flex().items_center().when(position.as_ref().is_none_or(|(_,user)|*user),|d|d.justify_end()).gap(px(8.))
            .text_color(rgba(style.tertiary)).text_size(px(13.)).line_height(px(24.))
            .when(missing_reply, |row| row.child(self.missing_reply_note(&style)))
            .children(position.and_then(|(id,user)| self.row_action(id, user, cx)))
            .children(time)
            .when(!text.is_empty(), |row| row.child(
                Button::new(SharedString::from(format!("{key}:copy")))
                    .debug_selector(|| "conversation-message-copy".into())
                    .ghost().with_size(px(28.)).size(px(28.)).rounded(px(8.)).p_0()
                    .tooltip(tip)
                    .child(svg().size(px(15.)).text_color(rgba(style.tertiary)).path(
                        if copied { "icons/check.svg" } else { "icons/copy.svg" }
                    ))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                        // A second copy replaces the old timer, including when
                        // the previous row has scrolled out of the viewport.
                        let task = cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(std::time::Duration::from_millis(1500)).await;
                            let _ = this.update(cx, |view, cx| {
                                view.copied_message = None;
                                cx.notify();
                            });
                        });
                        view.copied_message = Some((key.clone(), task));
                        cx.notify();
                    }))
            ))
    }

    fn user_message(
        &self,
        style: ConversationStyle,
        key: SharedString,
        body: &str,
        position: String,
        images: Vec<crate::conversation_materials::PreviewImage>,
        timestamp_ms: Option<u64>,
        missing_reply: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let column = message_column(&style).flex().flex_col().items_end().gap(px(6.));
        let text = (!body.is_empty()).then(||
            replay::selectable_text(key.clone(), body, window, cx).into_any_element()
        );
        let column = if images.is_empty() {
            column.when_some(text, |col, text| col.child(user_row(div().w_full(), style, text)))
        } else {
            Self::photo_row(column, style, key.clone(), images, text, cx)
        };
        column.when(self.composer.continuation.rewind.as_ref()==Some(&position), |row|
            row.rounded(px(10.)).bg(rgba(style.hover)).border_1().border_color(rgba(style.secondary))
        ).child(self.message_actions(
            key,
            timestamp_ms,
            Some((position, true)),
            missing_reply,
            body.to_owned(),
            style,
            cx,
        ))
    }

    fn question_reply(
        &self,
        column: Div,
        style: ConversationStyle,
        key: SharedString,
        reply: &conversation_cards::QuestionReply,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut content = div().flex().flex_col().gap(px(12.));
        for (index, line) in reply.pairs.iter().enumerate() {
            content = content.child(div().flex().flex_col().gap(px(4.))
                .child(div().flex().flex_col().gap(px(3.)).text_color(rgba(style.secondary))
                    .when_some(line.header.as_deref(), |row, header| row.child(
                        conversation_text(header).text_size(px(13.))
                            .debug_selector(move || format!("conversation-reply-header-{index}"))
                    ))
                    .child(conversation_text(&line.prompt)
                        .debug_selector(move || format!("conversation-reply-prompt-{index}"))))
                .child(conversation_text(line.answer.as_deref().unwrap_or(self.strip_locale.text("已跳过", "Skipped")))
                    .debug_selector(move || format!("conversation-reply-answer-{index}"))));
        }
        let text = reply.text(self.strip_locale);
        // A nested flex column has no intrinsic width in the list's first pass.
        // Size to the longest line, then let the same user bubble cap wrap it.
        let font = window.text_style().font();
        let mut width = px(0.);
        for line in text.lines() {
            if line.chars().take(96).count() == 96 {
                width = px(style.user_max_width);
                break;
            }
            let run = TextRun {
                len: line.len(), font: font.clone(), color: rgba(style.text).into(),
                background_color: None, underline: None, strikethrough: None,
            };
            let measured = window.text_system()
                .shape_line(line.to_owned().into(), px(style.user_text_size), &[run], None);
            width = width.max(measured.width);
        }
        let width = (width + px(2. * style.user_padding_x + 1.)).min(px(style.user_max_width));
        column.debug_selector(|| "conversation-question-reply".into())
            .flex().flex_col().items_end().gap(px(6.))
            // Resolve the card's share before measuring the wrapped rows.
            // A percentage max-width applied after a fixed width leaves
            // the height measured at the wider, unwrapped size.
            .child(div().w(relative(style.user_max_ratio)).max_w(width)
                .child(user_bubble(style).w_full().child(content)))
            .child(self.message_actions(key, reply.timestamp_ms, None, false, reply.clipboard_text(self.strip_locale), style, cx))
    }

    fn render_row(
        &self,
        item: &TimelineItem,
        assistant_action_bar: Option<turn_fold::ActionBarMeta>,
        is_latest_turn: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let style = ConversationStyle::resolve(&self.skin);
        let row = message_row(&style);
        if matches!(
            item.kind,
            TimelineKind::Approval { .. } | TimelineKind::Question { .. }
        ) && self.pinned_request.as_ref() == Some(&item.id)
        {
            return row.child(message_column(&style).h(px(0.)));
        }
        let item_key = SharedString::from(format!("{:?}:{:?}", cx.entity_id(), item.id));
        let column = message_column(&style);
        let row = row.debug_selector(|| format!("conversation-timeline-row-{}", item.sequence));
        row.child(match &item.kind {
            TimelineKind::UserText { text, unanswered, .. } => {
                let (body, images) = self.sent_content(item.id.generation, &item.id.native_id, text)
                    .unwrap_or_else(|| (text.clone(), Vec::new()));
                self.user_message(style, item_key, &body, format!("live:{}:{}",item.id.generation,item.sequence), images, item.observed_at_ms, *unanswered, window, cx)
            }
            TimelineKind::AssistantText { text, streaming } => {
                let hover_group = SharedString::from(format!("{item_key}:assistant-group"));
                let copied = self
                    .copied_message
                    .as_ref()
                    .is_some_and(|(id, _)| id == &item_key);
                assistant_row(
                    column,
                    style,
                    div()
                        .id(SharedString::from(format!("{item_key}:assistant-wrap")))
                        .group(hover_group.clone())
                        .debug_selector(|| {
                            format!("conversation-assistant-{}", item.sequence)
                        })
                        .w_full()
                        .min_w_0()
                        .child(conversation_skin::assistant_markdown(
                            item_key.clone(),
                            text,
                            &self.skin,
                            Some(&self.markdown_hscroll),
                            Some(self.markdown_link_handler(cx)),
                            window,
                            cx,
                        ))
                        .when(!*streaming && !text.trim().is_empty(), |r| {
                            r.when_some(assistant_action_bar, |r, meta| {
                                let rest_opacity = if copied {
                                    1.
                                } else if is_latest_turn {
                                    0.72
                                } else {
                                    0.
                                };
                                r.child(
                                    self.turn_tail_actions(
                                        item_key,
                                        item.observed_at_ms,
                                        format!("live:{}:{}", item.id.generation, item.sequence),
                                        meta.branch_unavailable,
                                        text.clone(),
                                        style,
                                        cx,
                                    )
                                    .opacity(rest_opacity)
                                    .group_hover(hover_group, |bar| bar.opacity(1.)),
                                )
                            })
                        }),
                )
            }
            TimelineKind::Tool { .. } => {
                column.child(self.render_live_tool(item, &style, None, window, cx))
            }
            TimelineKind::BackgroundTask { task_id, status } => column.child(
                div()
                    .text_size(px(12.))
                    .line_height(px(20.))
                    .text_color(rgba(style.tertiary))
                    .child(conversation_text(&format!(
                        "后台任务 {task_id} · {}",
                        tool_status(*status)
                    ))),
            ),
            TimelineKind::CompactionBoundary => column.child(self.compaction_marker(&style, false)),
            TimelineKind::Question { state, .. } => {
                let Some(reply) = self.request_controls.get(&item.id)
                    .and_then(|controls| controls.reply.as_ref())
                    .filter(|_| matches!(state, RequestState::Acknowledged | RequestState::DeliveryUnknown)) else {
                    return div().h_0();
                };
                // Some transports (including DSH) deliver the user's selection
                // without an acknowledgement. Keep their local answer visible.
                self.question_reply(column, style, item_key, reply, window, cx)
                    .when(*state == RequestState::DeliveryUnknown, |row| row.child(
                        div().text_size(px(11.)).text_color(rgba(style.tertiary))
                            .child(self.strip_locale.text("送达未确认", "Delivery unconfirmed"))))
            }
            TimelineKind::Approval { .. } => column.children(
                conversation_cards::render_approval(self, &item.id, window, cx),
            ),
        })
    }

    pub(super) fn markdown_link_handler(
        &self,
        cx: &Context<Self>,
    ) -> conversation_skin::MarkdownLinkHandler {
        let view = cx.weak_entity();
        std::rc::Rc::new(move |target, window, cx| {
            let _ = view.update(cx, |this, cx| {
                this.open_markdown_link(&target, window, cx);
            });
        })
    }

    pub(crate) fn open_markdown_link(
        &mut self,
        raw_target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::markdown_links::{ResolvedMarkdownLink, resolve_markdown_link};
        use std::path::Path;

        let cwd = self.agent_directory.as_deref().map(Path::new);
        match resolve_markdown_link(raw_target, cwd) {
            ResolvedMarkdownLink::WebUrl(url) => {
                if let Some(action) = self.agent_card_action.clone() {
                    action(AgentCardAction::OpenExternalUrl(url), window, cx);
                } else {
                    cx.open_url(&url);
                }
            }
            ResolvedMarkdownLink::DrawerFile {
                root,
                relative,
                line,
            } => {
                self.open_file_in_drawer(root, relative, line, cx);
            }
            ResolvedMarkdownLink::SystemPath(path) => {
                cx.open_with_system(&path);
            }
            ResolvedMarkdownLink::MissingPath(path) => {
                let name = path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy();
                let msg = match self.strip_locale {
                    matou_native_core::sessions::InterfaceLocale::Chinese => {
                        format!("文件不存在或已移动：{name}")
                    }
                    matou_native_core::sessions::InterfaceLocale::English => {
                        format!("File not found or moved: {name}")
                    }
                };
                if let Some(action) = self.agent_card_action.clone() {
                    action(AgentCardAction::Toast(msg), window, cx);
                }
            }
            ResolvedMarkdownLink::Unsupported(_) => {
                let msg = self
                    .strip_locale
                    .text("暂不支持打开此类链接。", "This link type is not supported.")
                    .to_owned();
                if let Some(action) = self.agent_card_action.clone() {
                    action(AgentCardAction::Toast(msg), window, cx);
                }
            }
        }
    }
}

#[cfg(feature = "conversation-fake")]
impl ConversationView {
    fn can_run_fixture_command(&self) -> bool {
        matches!(self.engine, EngineState::Ready { idle: true, .. })
            && !self.input.awaiting_receipt()
            && self.request_in_flight.is_none()
    }

    pub(super) fn render_fixture_commands(
        &self,
        colors: SurfaceRolePalette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let profile = self.provider?;
        if self.shows_composer_tools() {
            return None;
        }
        let commands = profile.fixture_commands();
        let ready = self.can_run_fixture_command();
        let open = self.command_menu_open && ready;
        Some(
            div()
                .flex()
                .flex_col()
                .items_start()
                .min_w_0()
                .child(
                    Button::new(("conversation-commands", cx.entity_id()))
                        .debug_selector(|| "conversation-command-menu".into())
                        .small()
                        .ghost()
                        .disabled(!ready)
                        .child("命令")
                        .on_click(cx.listener(|view, _, _, cx| {
                            if view.can_run_fixture_command() {
                                view.command_menu_open = !view.command_menu_open;
                                cx.notify();
                            }
                        })),
                )
                .when(open, |menu| {
                    menu.child(framed_panel(colors).mb(px(4.)).children(
                        commands.into_iter().enumerate().map(|(index, command)| {
                            let text = format!("/{}", command.name);
                            Button::new(("conversation-fixture-command", index))
                                .debug_selector(|| "conversation-fixture-command".into())
                                .small()
                                .ghost()
                                .child(format!("{text} · {}", command.description))
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if !view.can_run_fixture_command() {
                                        return;
                                    }
                                    let sent = view.send_command.as_ref().is_some_and(|send| {
                                        send(WorkerCommand::Send(SendInput {
                                            text: text.clone(),
                                            attachments: Vec::new(),
                                            intent: SendIntent::NewTurn,
                                        }))
                                    });
                                    view.command_menu_open = false;
                                    if !sent {
                                        view.handle_worker_event(
                                            WorkerEvent::Error(ControllerError::WorkerGone),
                                            cx,
                                        );
                                    }
                                    cx.notify();
                                }))
                        }),
                    ))
                }),
        )
    }
}

impl Render for ConversationView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.colors();
        conversation_skin::mount(&self.skin, cx);
        if self.requests_only {
            return div().w_full().flex().flex_col().min_h_0()
                .children(self.render_pinned_request(window,cx)).into_any_element();
        }
        let current = self.displayed_state();
        let attempt = if let Some(host) = self
            .host_statuses
            .first()
            .filter(|host| Some(host.state) == current)
        {
            host.revision
        } else {
            self.latest_worker_event.map(|(generation, _)| generation)
        };
        self.continuation_focus(window, cx);
        self.sync_composer_focus(window,cx);
        self.strip.sync(current, attempt, window);
        let launchpad_visible = self.is_empty_launchpad_visible();
        let show_empty_water = self.row_count() == 0
            && !self.history_open
            && !launchpad_visible
            && !self.is_choose_agent_stage_visible()
            && !self.strip_blocked
            && self.pinned_request.is_none()
            && (self.quiet_reconnecting_elapsed().is_some()
                || matches!(current, Some(ConversationStateView::ProviderRestoring)));
        let empty_water_overlay = if show_empty_water {
            let water = self
                .empty_water
                .get_or_insert_with(|| {
                    #[cfg(target_os = "macos")]
                    let reduced = crate::macos::reduced_motion();
                    #[cfg(not(target_os = "macos"))]
                    let reduced = false;
                    cx.new(|cx| {
                        crate::recovery_water_view::RecoveryWater::new(
                            0,
                            self.skin.palette.terminal,
                            reduced,
                            cx,
                        )
                        .with_skin(&self.skin, px(0.))
                    })
                })
                .clone();
            water.update(cx, |w, cx| w.set_skin(&self.skin, px(0.), cx));
            Some(
                div()
                    .absolute()
                    .inset_0()
                    .overflow_hidden()
                    .debug_selector(|| "conversation-empty-water".into())
                    .child(water),
            )
        } else {
            if let Some(water) = self.empty_water.take() {
                water.update(cx, |w, cx| w.unmount(window, cx));
            }
            None
        };
        let use_center_recovery = !show_empty_water
            && current.is_some()
            && !launchpad_visible
            && self.row_count() == 0
            && !self.history_open;
        let centered_recovery = if use_center_recovery {
            current.map(|winner| conversation_states::render_centered(winner, colors, self, window, cx))
        } else {
            None
        };
        let state = if launchpad_visible || use_center_recovery || show_empty_water {
            None
        } else {
            current.map(|winner| conversation_states::render_inline(winner, colors, self, window, cx))
        };
        if self.history_open && self.send_action.is_some() {
            return self
                .render_history(colors, cx)
                .children(state)
                .into_any_element();
        }
        let view = cx.weak_entity();
        let pending = self
            .pinned_request
            .as_ref()
            .is_some_and(|id| self.request_is_pending(id));
        let space = self.request_space(window);
        let measured = cx.weak_entity();
        let question = self.question_pinned();
        let mut request = self.render_pinned_request(window, cx);
        let takeover = question && request.is_some();
        let scrollbar_list = self.list.clone();
        let live_viewport = self.live_rows.viewport.clone();
        let card_id = cx.entity_id();
        let resize_target = self.scroll_target(self.anchor_offset);
        let resize_list = self.list.clone();
        let thumb_color = conversation_skin::ComponentTheme::global(cx).scrollbar_thumb;
        let style = ConversationStyle::resolve(&self.skin);
        conversation_surface(&self.skin, style.background)
            .relative()
            .id(("conversation-body", cx.entity_id()))
            .when(pending && space.scroll_card(), |card| {
                card.overflow_y_scroll()
            })
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let next = RequestSpace::for_height(bounds.size.height);
                        if next != space {
                            let measured = measured.clone();
                            cx.defer(move |cx| {
                                let _ = measured.update(cx, |view, cx| {
                                    view.request_space = Some(next);
                                    cx.notify();
                                });
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .text_color(rgba(style.text))
            .text_size(px(style.body_size))
            .line_height(px(style.body_line_height))
            .when(self.history_open, |view| {
                view.child(
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .px(px(10.))
                        .pt(px(6.))
                        .child("会话历史")
                        .child(
                            Button::new(("conversation-history-return", cx.entity_id()))
                                .small()
                                .ghost()
                                .child(conversation_skin::label("返回", colors.text))
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.close_history(window, cx);
                                })),
                        ),
                )
            })
            .child(
                div()
                    .relative()
                    .when(
                        self.row_count() == 0
                            && current.is_none()
                            && request.is_none()
                            && !self.history_open,
                        |well| {
                            let input = self.input.focus.clone();
                            well.on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_, _, window, _| {
                                    window.focus(&input);
                                }),
                            )
                        },
                    )
                    // Let the column stretch the viewport across the card. A percentage
                    // width can resolve to zero while measuring a wrapped composer.
                    .flex_1()
                    .min_h(px(if pending && space == RequestSpace::RequestOnly {
                        4.
                    } else if space.scroll_card() || (pending && space != RequestSpace::Normal) {
                        24.
                    } else {
                        48.
                    }))
                    .min_w_0()
                    // The list has already handled this wheel in the bubble phase.
                    // Keep the surrounding horizontal scroller from using it again,
                    // and allow upward wheel gestures to autoload earlier history
                    // even when heavy tool folding leaves the loaded rows shorter
                    // than the viewport height.
                    .on_scroll_wheel(cx.listener(|view, event: &ScrollWheelEvent, window, cx| {
                        stop_vertical_scroll(event, window, cx);
                        if event.delta.pixel_delta(px(20.)).y > px(0.) {
                            view.autoload_earlier_on_upward_wheel(cx);
                        }
                    }))
                    .child(
                        canvas(
                            move |bounds, _, cx| {
                                let previous = live_viewport.replace(bounds.size);
                                // Buttons and menus were built with the previous list width.
                                // Refresh after layout even when no stream or mouse event follows.
                                if previous.width != bounds.size.width {
                                    cx.defer(move |cx| cx.notify(card_id));
                                }
                                // Enlarging the window can temporarily fit every
                                // message. Keep the user's original reading position
                                // when it shrinks again, or the tail if following.
                                if previous != bounds.size
                                    && let Some(target) = resize_target
                                {
                                    resize_list.scroll_to(target);
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .child(
                        list(self.list.clone(), move |index, window, cx| {
                            view.update(cx, |view, cx| {
                                conversation_skin::mount(&view.skin, cx);
                                view.render_list_row(index, window, cx).into_any_element()
                            })
                            .unwrap_or_else(|_| div().into_any_element())
                        })
                        .flex_1()
                        .size_full()
                        .min_h_0(),
                    )
                    .when(
                        launchpad_visible && request.is_none(),
                        |well| {
                            let measured = f32::from(self.live_rows.viewport.get().width);
                            let width = if measured > 0. {
                                measured
                            } else {
                                f32::from(self.list.viewport_bounds().size.width)
                            };
                            well.child(self.render_empty_launchpad(style, width, window, cx))
                        },
                    )
                    .when(
                        !launchpad_visible && request.is_none(),
                        |well| {
                            well.children(empty_water_overlay)
                                .children(centered_recovery)
                        },
                    )
                    .child(
                        div()
                            .id(("conversation-scrollbar-edge", cx.entity_id()))
                            .debug_selector(|| "conversation-list-scrollbar".into())
                            .absolute()
                            .top_0()
                            .right_0()
                            .bottom_0()
                            .w(px(16.))
                            .opacity(if self.scrollbar_hovered { 1. } else { 0.6 })
                            .on_hover(cx.listener(|view, hovered, _, cx| {
                                view.scrollbar_hovered = *hovered;
                                cx.notify();
                            }))
                            .child(
                                div().absolute().size_full().opacity(0.).child(
                                    Scrollbar::vertical(&self.list)
                                        .id(("conversation-list-scrollbar", cx.entity_id()))
                                        .scrollbar_show(ScrollbarShow::Always),
                                ),
                            )
                            .child(
                                canvas(
                                    move |edge, _, _| scrollbar_thumb_bounds(edge, &scrollbar_list),
                                    move |_, thumb, window, _| {
                                        if let Some(thumb) = thumb {
                                            window.paint_quad(fill(thumb, thumb_color).corner_radii(px(2.5)));
                                        }
                                    },
                                )
                                .absolute()
                                .size_full(),
                            ),
                    ),
            )
            .when(!takeover, |area| area.children(request.take()))
            .children(state)
            .children(request)
            .when(
                !takeover && !self.is_choose_agent_stage_visible(),
                |area| area.child(conversation_input::render(self, window, cx)),
            )
            .when(cfg!(test) && !self.has_drawer_host(), |card|
                card.children(self.render_right_drawer(String::new(), window, cx)))
            .children(self.image_viewer(cx))
            .children(self.feedback_dialog(window, cx))
            .into_any_element()
    }
}

fn nested_scroll_capture(
    scroll: ScrollHandle,
    details: Vec<ScrollHandle>,
    pinned_request: bool,
) -> impl IntoElement {
    // GPUI's outer scrollable can receive bubbling wheels before its row's
    // children. At a tool's edge release the wheel to the list. At the edge
    // of an approval or question keep the decision buttons under the cursor.
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                    return;
                }
                let delta = event.delta.pixel_delta(px(20.));
                if delta.y.is_zero() || delta.x.abs() > delta.y.abs() {
                    return;
                }
                let inside = scroll.bounds().contains(&event.position);
                // Only pinned decisions need a line of overlap between
                // notches. Tool lists must preserve a full trackpad fling.
                let distance = if pinned_request {
                    let step = (scroll.bounds().size.height - px(24.)).max(px(8.));
                    delta.y.clamp(-step, step)
                } else {
                    delta.y
                };
                if details
                    .iter()
                    .find(|detail| detail.bounds().contains(&event.position))
                    .is_some_and(|detail| move_nested_scroll(detail, delta.y))
                    || (inside && move_nested_scroll(&scroll, distance))
                {
                    window.refresh();
                    cx.stop_propagation();
                } else if pinned_request && inside && scroll.max_offset().height > px(0.) {
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .inset_0()
}

fn move_nested_scroll(scroll: &ScrollHandle, delta: Pixels) -> bool {
    let offset = scroll.offset();
    let next = (offset.y + delta).clamp(-scroll.max_offset().height, px(0.));
    if next == offset.y {
        return false;
    }
    scroll.set_offset(point(offset.x, next));
    true
}

// The inner scrollable has already handled the event in the bubble phase.
fn stop_vertical_scroll(event: &ScrollWheelEvent, _: &mut Window, cx: &mut App) {
    let delta = event.delta.pixel_delta(px(16.));
    if !event.modifiers.shift
        && !event.modifiers.control
        && !event.modifiers.platform
        && delta.y.abs() > delta.x.abs()
    {
        cx.stop_propagation();
    }
}

/// Keep the painted thumb centered on the component's vertical drag target.
/// Its minimum length is 48pt, including a 4pt inset at each end.
fn scrollbar_thumb_bounds(edge: Bounds<Pixels>, list: &ListState) -> Option<Bounds<Pixels>> {
    let height = edge.size.height;
    let overflow = list.max_offset_for_scrollbar().height;
    if overflow <= px(0.) || height <= px(8.) {
        return None;
    }
    let length = (height * (height / (height + overflow))).max(px(48.)).min(height);
    let fraction = (-list.scroll_px_offset_for_scrollbar().y / overflow).clamp(0., 1.);
    Some(Bounds::new(
        point(edge.center().x - px(2.5), edge.top() + (height - length) * fraction + px(4.)),
        size(px(5.), length - px(8.)),
    ))
}

fn conversation_surface(skin: &ResolvedSkin, background: u32) -> Div {
    div()
        .size_full()
        .min_w_0()
        .min_h_0()
        .flex()
        .flex_col()
        .rounded_b(crate::workspace::session_card_radius(skin))
        .bg(rgba(background))
}

pub(super) fn message_row(style: &ConversationStyle) -> Div {
    div()
        .w_full()
        .min_w_0()
        .px(px(style.scroll_gutter))
        .flex()
        .justify_center()
}

pub(super) fn message_column(style: &ConversationStyle) -> Div {
    div()
        .flex_1()
        .w_full()
        .max_w(px(style.content_width))
        .min_w_0()
        .overflow_hidden()
}

/// A literal marker in typed text stays put. Only remove the exact ranges
/// identified by real image blocks whose previews are available.
fn photo_body(text: &str, offsets: impl Iterator<Item = usize>) -> Option<String> {
    let mut body = String::new();
    let mut start = 0;
    for offset in offsets {
        body.push_str(text.get(start..offset)?);
        text.get(offset..)?.strip_prefix("[图片]")?;
        start = offset + "[图片]".len();
    }
    body.push_str(text.get(start..)?);
    Some(body)
}

fn message_time(ms: u64, locale: matou_native_core::sessions::InterfaceLocale) -> Option<String> {
    use crate::terminal_surface::session_history_seam::local_time::local_date_time_with_year;
    use matou_native_core::sessions::InterfaceLocale;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?;
    let (year, date, time) = local_date_time_with_year(ms);
    let year = year?;
    let (current, today, _) = local_date_time_with_year(now.as_millis() as u64);
    if current == Some(year) && today == date {
        return Some(time);
    }
    let (month, day) = date.split_once('/')?;
    let month = month.trim_start_matches('0');
    let day = day.trim_start_matches('0');
    Some(match (locale, current == Some(year)) {
        (InterfaceLocale::Chinese, true) => format!("{month}月{day}日 {time}"),
        (InterfaceLocale::Chinese, false) => format!("{year}年{month}月{day}日 {time}"),
        (InterfaceLocale::English, true) => format!("{month}/{day} {time}"),
        (InterfaceLocale::English, false) => format!("{year}-{month}-{day} {time}"),
    })
}

fn user_bubble(style: ConversationStyle) -> Div {
    div()
        .debug_selector(|| "conversation-user-bubble".into())
        .max_w(px(style.user_max_width))
        .min_w_0()
        .rounded(px(style.user_bubble_radius))
        .bg(rgba(style.user_bubble))
        .px(px(style.user_padding_x))
        .py(px(style.user_padding_y))
        .text_size(px(style.user_text_size))
        .line_height(px(style.user_line_height))
        .text_color(rgba(style.text))
        .whitespace_normal()
}

fn user_row(row: Div, style: ConversationStyle, text: impl IntoElement) -> Div {
    row.flex().justify_end().child(
        div()
            .w(relative(style.user_max_ratio))
            .min_w_0()
            .flex()
            .justify_end()
            .child(
                user_bubble(style).child(text),
            ),
    )
}

fn assistant_row(row: Div, style: ConversationStyle, text: impl IntoElement) -> Div {
    row.flex()
        .flex_col()
        .text_size(px(style.body_size))
        .line_height(px(style.body_line_height))
        .text_color(rgba(style.text))
        .child(text)
}

pub(super) fn framed_panel(colors: SurfaceRolePalette) -> Div {
    div()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(8.))
        .p(px(12.))
        .rounded(px(RADIUS_LG))
        .border_1()
        .border_color(rgba(colors.border))
        .bg(rgba(colors.surface_elevated))
}

pub(super) fn conversation_text(text: &str) -> Div {
    div()
        .min_w_0()
        .overflow_hidden()
        .child(SharedString::from(text.to_owned()))
}

fn tool_status(status: Option<ToolStatus>) -> &'static str {
    match status {
        None => "运行中",
        Some(ToolStatus::Succeeded) => "已完成",
        Some(ToolStatus::Failed) => "未完成",
        Some(ToolStatus::Cancelled) => "已取消",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        conversation_wiring::{ConversationMode, ConversationWiring},
        runtime_bridge::RuntimeCommands,
        skin_engine::resolve_builtin_skin,
        theme_tokens::AppTheme,
    };
    use gpui::*;
    use matou_native_runtime::conversation::{
        ConversationEvent, EngineState, EventEnvelope, EventMeta, ProviderId,
        history::{HistoryItem, HistoryItemKind, HistoryOffset, HistoryPage},
        switching::SwitchError,
    };
    use matou_native_runtime::protocol::{ConversationDraft, ConversationUpdate};
    use std::sync::{Arc, Mutex};

    const READY: EngineState = EngineState::Ready {
        idle: true,
        root_running: false,
        waiting: false,
        background_tasks: 0,
    };

    fn event(sequence: u64, event: ConversationEvent) -> EventEnvelope {
        EventEnvelope {
            meta: EventMeta {
                provider: ProviderId::Codex,
                card_id: "view-test-card".into(),
                session_id: "view-test-session".into(),
                generation: 1,
                sequence,
            },
            event,
        }
    }

    #[::core::prelude::v1::test]
    fn switch_failures_select_the_switch_surface_and_ready_restores_input() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx)
        });

        host.update(&mut cx, |view, _, cx| {
            for (error, expected_surface) in [
                (
                    SwitchError::StopUnconfirmed,
                    ConversationStateView::SwitchStopUnconfirmed,
                ),
                (
                    SwitchError::RecoveryFailed {
                        old_engine: "old".into(),
                        new_engine: "new".into(),
                    },
                    ConversationStateView::SwitchRecoveryFailed,
                ),
            ] {
                view.handle_runtime_update(ConversationUpdate::SwitchFailed(error), cx);
                assert_eq!(view.displayed_state(), Some(expected_surface));
                assert!(view.show_saved_draft);

                view.input.draft.update(cx, |editor, _| {
                    editor.text = "切换失败后保留的草稿".into();
                });
                view.set_engine(READY, cx);
                assert_eq!(view.displayed_state(), Some(expected_surface), "an unrelated worker Ready must not clear a switch failure");
                assert!(!view.show_saved_draft);
                assert_eq!(view.input.state, conversation_input::InputState::Idle);
            }
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn retry_replaces_an_old_failure_without_clearing_another_source_or_card() {
        let mut app = TestAppContext::single();
        let first = app.add_window(|_, cx| {
            ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx)
        });
        let second = app.add_window(|_, cx| {
            ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx)
        });
        let failure = event(
            1,
            ConversationEvent::Error {
                code: "connection".into(),
                message: "offline".into(),
                retryable: true,
            },
        );
        first
            .update(&mut app, |view, _, cx| {
                view.backfill_failed = true;
                view.apply(failure.clone(), cx);
                assert_eq!(
                    view.displayed_state(),
                    Some(ConversationStateView::NetworkInterrupted)
                );
                view.set_engine(EngineState::Recovering, cx);
                assert_eq!(
                    view.displayed_state(),
                    Some(ConversationStateView::LoadingHistory)
                );
                view.strip_blocked = true;
                assert_eq!(view.displayed_state(), None);
                view.strip_blocked = false;
            })
            .unwrap();
        second
            .update(&mut app, |view, _, cx| view.set_engine(READY, cx))
            .unwrap();
        first
            .update(&mut app, |view, _, cx| {
                assert_eq!(
                    view.displayed_state(),
                    Some(ConversationStateView::LoadingHistory)
                );
                view.set_engine(READY, cx);
                view.apply(failure, cx);
                assert_eq!(
                    view.displayed_state(),
                    Some(ConversationStateView::BackfillFailed)
                );
                view.handle_runtime_update(
                    ConversationUpdate::Error {
                        code: "NETWORK_INTERRUPTED".into(),
                        message: "new disconnect".into(),
                    },
                    cx,
                );
                assert_eq!(
                    view.displayed_state(),
                    Some(ConversationStateView::NetworkInterrupted)
                );
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn unverified_restore_requires_exact_error_pair_and_stays_on_its_card() {
        use ConversationStateView::{NetworkInterrupted, RecoveryFailed, RestoreUnverified};
        use matou_native_runtime::owner::UNVERIFIED_RESTORE_MESSAGE as refusal;
        let mut app = TestAppContext::single();
        let mut card = || {
            app.add_window(|_, cx| ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx))
        };
        let first = card();
        let other = card();
        let error = |code: &str, message: &str| ConversationUpdate::Error {
            code: code.into(),
            message: message.into(),
        };
        first
            .update(&mut app, |view, _, cx| {
                view.handle_runtime_update(ConversationUpdate::State(EngineState::RecoveryFailed), cx);
                view.handle_runtime_update(error("CONVERSATION_RESTORE_FAILED", refusal), cx);
                assert_eq!(view.displayed_state(), Some(RestoreUnverified));
            })
            .unwrap();
        other
            .update(&mut app, |view, _, cx| {
                view.handle_runtime_update(error("NETWORK_INTERRUPTED", refusal), cx);
                assert_eq!(view.displayed_state(), Some(NetworkInterrupted));
            })
            .unwrap();
        first
            .update(&mut app, |view, _, cx| {
                assert_eq!(view.displayed_state(), Some(RestoreUnverified));
                view.handle_runtime_update(
                    error("CONVERSATION_RESTORE_FAILED", &format!("{refusal} private")),
                    cx,
                );
                assert_eq!(view.displayed_state(), Some(RecoveryFailed));
                view.retrying = true;
                view.handle_runtime_update(error("CONVERSATION_REQUEST_FAILED", refusal), cx);
                assert_eq!(view.displayed_state(), Some(RestoreUnverified));
                view.retrying = true;
                view.handle_runtime_update(error("NETWORK_INTERRUPTED", "offline"), cx);
                assert_eq!(view.displayed_state(), Some(NetworkInterrupted));
                view.handle_runtime_update(error("CONVERSATION_REQUEST_FAILED", refusal), cx);
                view.handle_runtime_update(ConversationUpdate::State(READY), cx);
                assert_eq!(view.displayed_state(), None);
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn network_error_surface_is_cleared_by_a_following_ready_state() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx)
        });

        host.update(&mut cx, |view, _, cx| {
            view.handle_runtime_update(
                ConversationUpdate::Error {
                    code: "NETWORK_INTERRUPTED".into(),
                    message: "连接中断".into(),
                },
                cx,
            );
            assert_eq!(
                view.state_surface,
                Some(ConversationStateView::NetworkInterrupted)
            );

            view.handle_runtime_update(ConversationUpdate::State(READY), cx);
            assert_eq!(view.state_surface, None);
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn conversation_mode_mount_accepts_draft_and_state_updates() {
        struct MountedConversation(Entity<ConversationView>);

        impl Render for MountedConversation {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut Context<Self>,
            ) -> impl IntoElement {
                self.0.clone()
            }
        }

        let card = "switch-complete-card";
        let (runtime, _drain) = RuntimeCommands::recording_for_test();
        let mut wiring = ConversationWiring::default();
        wiring.update_mode(card, ConversationMode::Conversation);
        assert_eq!(wiring.mode(card), ConversationMode::Conversation);
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            MountedConversation(wiring.mount(
                &runtime,
                0,
                card,
                None,
                resolve_builtin_skin(AppTheme::Light, 0),
                cx,
            ))
        });

        assert!(wiring.visible_view(card).is_some());
        host.update(&mut cx, |root, _, cx| {
            wiring.apply(
                card,
                ConversationUpdate::Draft(ConversationDraft {
                    view: Default::default(),
                    text: "切换完成后的草稿".into(),
                    version: 1,
                    generation: "generation-1".into(),
                }),
                cx,
            );
            wiring.apply(card, ConversationUpdate::State(READY), cx);
            let view = root.0.read(cx);
            assert_eq!(view.engine, READY);
            assert_eq!(view.input.draft.read(cx).text, "切换完成后的草稿");
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn overflowing_transcript_has_a_visible_thumb_and_highlights_the_right_edge() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            for n in 1..=40 {
                view.apply(
                    event(
                        n,
                        ConversationEvent::MessageDelta {
                            turn_id: "turn".into(),
                            item_id: n.to_string(),
                            text: "测试滚动范围".into(),
                        },
                    ),
                    cx,
                );
            }
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(440.), px(400.)));
        visual.update(|window, cx| window.draw(cx).clear());
        let edge = visual.debug_bounds("conversation-list-scrollbar").unwrap();
        let before = host
            .update(&mut cx, |view, _, cx| {
                let viewport = view.timeline_viewport();
                assert_eq!(edge.top_right(), viewport.top_right());
                assert_eq!(edge.bottom_right(), viewport.bottom_right());
                assert_eq!(edge.size.width, px(16.));
                let thumb = scrollbar_thumb_bounds(edge, &view.list).unwrap();
                assert_eq!(thumb.size.width, px(5.));
                assert_eq!(thumb.center().x, edge.center().x);
                assert!(view.list.max_offset_for_scrollbar().height > px(0.));
                assert!(
                    conversation_skin::ComponentTheme::global(cx)
                        .scrollbar_thumb
                        .a
                        > 0.
                );
                assert!(!view.scrollbar_hovered);
                view.list.scroll_px_offset_for_scrollbar().y
            })
            .unwrap();
        let target = point(edge.center().x, edge.top() + px(12.));
        visual.simulate_mouse_move(target, None, Modifiers::none());
        host.update(&mut cx, |view, _, cx| {
            assert!(view.scrollbar_hovered);
            assert!(
                conversation_skin::ComponentTheme::global(cx)
                    .scrollbar_thumb_hover
                    .a
                    > 0.
            );
        })
        .unwrap();
        // A click on the track also proves the component prepared an active vertical axis.
        visual.simulate_click(target, Modifiers::none());
        host.update(&mut cx, |view, _, _| {
            assert!(view.list.scroll_px_offset_for_scrollbar().y > before)
        })
        .unwrap();
        visual.simulate_mouse_move(
            point(edge.left() - px(8.), target.y),
            None,
            Modifiers::none(),
        );
        host.update(&mut cx, |view, _, _| assert!(!view.scrollbar_hovered))
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn conversation_view_follows_real_scroll_and_keeps_its_history_anchor() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx)
        });
        let mut window = VisualTestContext::from_window(host.into(), &cx);
        window.simulate_resize(size(px(320.), px(300.)));
        host.update(&mut cx, |view, _, cx| {
            for sequence in 1..=18 {
                view.apply(event(sequence, ConversationEvent::MessageDelta {
                    turn_id: "turn".into(),
                    item_id: sequence.to_string(),
                    text: "整理现有会话历史，并检查这条较长的中文消息能否在狭窄卡片内自然换行。".into(),
                }), cx);
            }
        }).unwrap();

        window.update(|window, cx| window.draw(cx).clear());
        window.simulate_resize(size(px(320.), px(228.)));
        window.update(|window, cx| window.draw(cx).clear());
        host.update(&mut cx, |view, _, _| {
            assert!(view.distance_from_tail() < px(1.), "a smaller window hid the latest answer");
        }).unwrap();
        window.simulate_resize(size(px(320.), px(300.)));
        window.update(|window, cx| window.draw(cx).clear());
        let scroll = |y| ScrollWheelEvent {
            position: point(px(140.), px(120.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(y))),
            ..Default::default()
        };
        window.simulate_event(scroll(180.));

        let anchor = host
            .update(&mut cx, |view, _, cx| {
                assert!(!view.follow_tail);
                let anchor = view
                    .scroll_anchor
                    .clone()
                    .expect("history anchor after scrolling up");
                view.apply(
                    event(
                        19,
                        ConversationEvent::MessageDelta {
                            turn_id: "turn".into(),
                            item_id: "18".into(),
                            text: "接着检查下一段输出。".repeat(5),
                        },
                    ),
                    cx,
                );
                assert_eq!(view.timeline().items().len(), 18);
                assert_eq!(view.scroll_anchor.as_ref(), Some(&anchor));
                anchor
            })
            .unwrap();

        for height in [2600., 300.] {
            window.simulate_resize(size(px(320.), px(height)));
            window.update(|window, cx| window.draw(cx).clear());
        }
        host.update(&mut cx, |view, _, _| {
            let top = view.list.logical_scroll_top();
            assert_eq!(view.anchor_at(top.item_ix).as_ref(), Some(&anchor));
            assert!((top.offset_in_item - view.anchor_offset).abs() < px(1.));
        }).unwrap();

        host.update(&mut cx, |view, _, cx| {
            use matou_native_runtime::conversation::{ApprovalOption, ApprovalOptionKind};
            view.apply(
                event(
                    20,
                    ConversationEvent::ApprovalRequested {
                        tool_id: None,
                        request_id: "approval-while-reading".into(),
                        tool: "检查报告".into(),
                        input: serde_json::json!({}),
                        options: vec![ApprovalOption {
                            id: "allow".into(),
                            label: "允许".into(),
                            kind: ApprovalOptionKind::Allow,
                        }],
                        supports_updated_input: false,
                    },
                ),
                cx,
            );
        })
        .unwrap();
        window.update(|window, cx| window.draw(cx).clear());
        host.update(&mut cx, |view, _, _| {
            assert_eq!(view.scroll_anchor.as_ref(), Some(&anchor));
            let row = view.anchor_index(&anchor).unwrap();
            let bounds = view.list.bounds_for_item(row).unwrap();
            assert!(
                bounds.size.height >= px(36.),
                "a message row keeps the 12px assistant gap on a narrow card"
            );
        })
        .unwrap();
        window.simulate_event(ScrollWheelEvent {
            position: point(px(140.), px(22.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(-2000.))),
            ..Default::default()
        });

        host.update(&mut cx, |view, _, _| {
            assert!(view.follow_tail);
            assert_eq!(view.scroll_anchor, None);
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn user_bubble_caps_at_the_reference_share_of_the_centered_column() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx)
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(900.), px(640.)));
        host.update(&mut cx, |view, _, cx| {
            view.apply(
                event(
                    1,
                    ConversationEvent::MessageDone {
                        turn_id: "turn".into(),
                        item_id: "user-1".into(),
                        role: matou_native_runtime::conversation::MessageRole::User,
                        text: "这是一条足够长的用户消息，用来确认气泡不会超过消息列的百分之七十点二。".repeat(3),
                    },
                ),
                cx,
            );
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        let bubble = visual.debug_bounds("conversation-user-bubble").unwrap();
        assert!(bubble.size.width <= px(526.));
        assert!(bubble.size.width >= px(500.));
        assert!(bubble.right() <= px(900.));
    }

    #[::core::prelude::v1::test]
    fn narrow_user_bubble_uses_the_82_percent_column_cap() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx)
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(440.), px(640.)));
        host.update(&mut cx, |view, _, cx| {
            view.apply(
                event(
                    1,
                    ConversationEvent::MessageDone {
                        turn_id: "turn".into(),
                        item_id: "user-narrow".into(),
                        role: matou_native_runtime::conversation::MessageRole::User,
                        text: "窄列里的长消息应当使用实际可用宽度的百分之八十二，而不是固定百分之七十点二。".repeat(3),
                    },
                ),
                cx,
            );
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        let bubble = visual.debug_bounds("conversation-user-bubble").unwrap();
        // Column = 440 - 2 * 32 = 376; 82% = 308.32.
        assert!((bubble.size.width - px(308.32)).abs() <= px(4.));
    }

    #[::core::prelude::v1::test]
    fn conversation_has_card_bottom_corners_and_starts_at_the_top_when_connected() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let skin = resolve_builtin_skin(AppTheme::Light, 0);
            let radius = Some(crate::workspace::session_card_radius(&skin).into());
            let mut surface = conversation_surface(&skin, 0xffffffff);
            assert_eq!(surface.style().corner_radii.bottom_left, radius);
            assert_eq!(surface.style().corner_radii.bottom_right, radius);
            let mut view = ConversationView::new(skin, cx);
            view.send_action = Some(Arc::new(|_| true));
            view.apply(
                event(
                    1,
                    ConversationEvent::MessageDelta {
                        turn_id: "turn".into(),
                        item_id: "short".into(),
                        text: "Lead\n\n- First\n- Second\n\nEnd".into(),
                    },
                ),
                cx,
            );
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(440.), px(640.)));
        visual.update(|window, cx| window.draw(cx).clear());
        let first = visual.debug_bounds("conversation-md-block-0").unwrap();
        let item1 = visual.debug_bounds("conversation-md-item-6").unwrap();
        let item2 = visual.debug_bounds("conversation-md-item-14").unwrap();
        let end = visual.debug_bounds("conversation-md-block-24").unwrap();
        assert_eq!(first.top(), px(16.));
        assert_eq!(first.left(), px(32.));
        assert_eq!(item1.top() - first.bottom(), px(16.));
        assert_eq!(item2.top() - item1.bottom(), px(6.));
        assert_eq!(end.top() - item2.bottom(), px(16.));
        host.update(&mut cx, |view, _, cx| {
            view.record_user_scroll(cx);
            assert!(view.follow_tail);
        })
        .unwrap();
        assert_eq!(flow_gap(Some(FlowKind::Tool), FlowKind::Tool), 4.);
        assert_eq!(flow_gap(Some(FlowKind::User), FlowKind::Tool), 12.);
        assert_eq!(flow_gap(Some(FlowKind::Tool), FlowKind::Assistant), 12.);
        assert_eq!(flow_gap(Some(FlowKind::Assistant), FlowKind::User), 12.);
    }

    #[::core::prelude::v1::test]
    fn assistant_paragraph_baselines_are_forty_points_apart() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx)
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        host.update(&mut cx, |view, _, cx| {
            view.apply(
                event(
                    1,
                    ConversationEvent::MessageDelta {
                        turn_id: "turn".into(),
                        item_id: "answer".into(),
                        text: "First paragraph.\n\nSecond paragraph.".into(),
                    },
                ),
                cx,
            );
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        let bounds = visual.debug_bounds("conversation-assistant-1").unwrap();
        // Two single-line paragraphs have identical font metrics. Subtract the last line.
        assert_eq!(bounds.size.height - px(24.), px(40.));
    }

    #[::core::prelude::v1::test]
    fn composer_edges_sit_sixteen_points_outside_the_message_column() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx)
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(900.), px(640.)));
        host.update(&mut cx, |view, _, cx| {
            view.apply(
                event(
                    1,
                    ConversationEvent::MessageDone {
                        turn_id: "turn".into(),
                        item_id: "user-edges".into(),
                        role: matou_native_runtime::conversation::MessageRole::User,
                        text: "对齐线".into(),
                    },
                ),
                cx,
            );
            view.apply(
                event(
                    2,
                    ConversationEvent::MessageDelta {
                        turn_id: "turn".into(),
                        item_id: "assistant-edges".into(),
                        text: "正文列".into(),
                    },
                ),
                cx,
            );
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        let text = visual.debug_bounds("conversation-assistant-2").unwrap();
        let card = visual.debug_bounds("conversation-input-card").unwrap();
        assert_eq!(card.left(), text.left() - px(16.));
        assert_eq!(card.right(), text.right() + px(16.));
    }

    #[::core::prelude::v1::test]
    fn tool_summary_uses_one_status_glyph_and_leaves_the_rest_for_arguments() {
        for (status, selector) in [
            (None, "conversation-tool-icon-…"),
            (Some(ToolStatus::Succeeded), "conversation-tool-icon-✓"),
            (Some(ToolStatus::Failed), "conversation-tool-icon-✕"),
            (Some(ToolStatus::Cancelled), "conversation-tool-icon-–"),
        ] {
            let mut cx = TestAppContext::single();
            let host = cx.add_window(|_, cx| {
                let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
                view.apply(
                    event(
                        1,
                        ConversationEvent::ToolStarted {
                            activity: None,
                            tool_id: "read".into(),
                            item_id: "tool".into(),
                            name: "Read".into(),
                            input: serde_json::json!({"path": "very-long-name/".repeat(20)}),
                        },
                    ),
                    cx,
                );
                if let Some(status) = status {
                    view.apply(event(2, ConversationEvent::ToolEnded {
                        tool_id: "read".into(), status, output: None,
                    }), cx);
                }
                view
            });
            let mut visual = VisualTestContext::from_window(host.into(), &cx);
            visual.simulate_resize(size(px(350.), px(350.)));
            visual.update(|window, cx| window.draw(cx).clear());
            let head = visual.debug_bounds("conversation-process-head-1").unwrap();
            visual.simulate_click(head.center(), Modifiers::none());
            visual.update(|window, cx| window.draw(cx).clear());
            let row = visual.debug_bounds("conversation-tool-summary-row").unwrap();
            let icon = visual.debug_bounds(selector).unwrap();
            let title = visual.debug_bounds("conversation-tool-title").unwrap();
            let dot = visual.debug_bounds("conversation-tool-separator").unwrap();
            let summary = visual.debug_bounds("conversation-tool-summary").unwrap();

            assert_eq!(row.size.height, px(24.));
            assert_eq!(icon.size, size(px(16.), px(16.)));
            assert_eq!(icon.left(), row.left());
            assert_eq!(title.left() - icon.right(), px(6.));
            assert_eq!(dot.left() - title.right(), px(8.));
            assert_eq!(dot.size, size(px(2.), px(2.)));
            // Arguments immediately follow the dot. A status label here would consume width.
            assert_eq!(summary.left() - dot.right(), px(8.));
            assert_eq!(summary.size.height, px(24.));
            assert!(summary.right() < row.right());
        }
    }

    #[::core::prelude::v1::test]
    fn conversation_view_updates_the_same_tool_row_in_a_window() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx)
        });
        host.update(&mut cx, |view, _, cx| {
            view.apply(
                event(
                    1,
                    ConversationEvent::ToolStarted {
                        activity: None,
                        tool_id: "review".into(),
                        item_id: "review-tool".into(),
                        name: "检查文件".into(),
                        input: serde_json::json!({"path": "工作目录/完整报告.md"}),
                    },
                ),
                cx,
            );
            let id = view.timeline().items()[0].id.clone();
            view.apply(
                event(
                    2,
                    ConversationEvent::ToolEnded {
                        tool_id: "review".into(),
                        status: matou_native_runtime::conversation::ToolStatus::Succeeded,
                        output: Some(serde_json::json!("完成")),
                    },
                ),
                cx,
            );
            let items = view.timeline().items();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].id, id);
            assert!(matches!(
                items[0].kind,
                TimelineKind::Tool {
                    status: Some(matou_native_runtime::conversation::ToolStatus::Succeeded),
                    ..
                }
            ));
        })
        .unwrap();
        VisualTestContext::from_window(host.into(), &cx)
            .update(|window, cx| window.draw(cx).clear());
    }

    #[::core::prelude::v1::test]
    fn conversation_history_replaces_the_timeline_and_returns_to_the_composer() {
        let actions = Arc::new(Mutex::new(Vec::new()));
        let recorded = actions.clone();
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_action = Some(Arc::new(move |action| {
                recorded.lock().unwrap().push(action);
                true
            }));
            view.set_engine(
                EngineState::Ready {
                    idle: true,
                    root_running: false,
                    waiting: false,
                    background_tasks: 0,
                },
                cx,
            );
            view.handle_runtime_update(
                ConversationUpdate::Draft(ConversationDraft {
                    view: Default::default(),
                    text: "历史页测试草稿".into(),
                    version: 1,
                    generation: "generation".into(),
                }),
                cx,
            );
            view.history_open = true;
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(360.), px(360.)));

        visual.update(|window, cx| window.draw(cx).clear());
        assert!(actions.lock().unwrap().iter().any(|action| matches!(
            action,
            matou_native_runtime::protocol::ConversationAction::ReadHistory {
                from: None,
                through: None,
                request: Some(request),
            } if matches!(request.scope, matou_native_runtime::conversation::history::ReplayScope::Panel)
        )));
        host.update(&mut cx, |view, _, cx| {
            view.handle_runtime_update(
                ConversationUpdate::History {
                    page: HistoryPage {
                        items: vec![HistoryItem {
                            id: "history-1".into(),
                            offset: HistoryOffset::default(),
                            kind: HistoryItemKind::Assistant,
                            payload: serde_json::json!("已加载的历史消息"),
                        }],
                        next_offset: HistoryOffset::at_byte(1),
                        gaps: Vec::new(),
                    },
                    tail: HistoryOffset::at_byte(1),
                },
                cx,
            );
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        host.update(&mut cx, |view, _, _| {
            assert!(view.history_open);
            assert!(!view.history_pending);
            assert_eq!(view.history_panel.entries.rows.len(), 1);
            assert_eq!(view.history_panel.entries.rows[0].first().id, "history-1");
        })
        .unwrap();
        assert!(
            visual.debug_bounds("conversation-input").is_none(),
            "history must replace the timeline and composer instead of stacking over it"
        );

        let back = visual.debug_bounds("conversation-history-return").unwrap();
        visual.simulate_click(back.center(), Modifiers::default());
        visual.update(|window, cx| window.draw(cx).clear());
        host.update(&mut cx, |view, window, _| {
            assert!(view.input.focus.is_focused(window));
            assert!(!view.history_open);
            assert!(view.history_panel.tail().is_none());
        })
        .unwrap();
        let input = visual
            .debug_bounds("conversation-input")
            .expect("returning from history restores the composer");
        let send = visual
            .debug_bounds("conversation-send")
            .expect("a ready draft keeps the send button visible");
        assert!(send.bottom() <= input.bottom());
    }

    #[::core::prelude::v1::test]
    fn history_gap_keeps_a_small_header_return_and_fixed_bottom_strip() {
        use matou_native_runtime::conversation::history::{HistoryGap, HistoryGapKind};
        let mut app = TestAppContext::single();
        let host = app.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Dark, 0), cx);
            view.history_open = true;
            view.send_action = Some(Arc::new(|_| true));
            view.engine = EngineState::RecoveryFailed;
            view.history_starts.push(None);
            view.receive_legacy_history(
                HistoryPage {
                    items: vec![],
                    next_offset: HistoryOffset::default(),
                    gaps: vec![HistoryGap {
                        start: HistoryOffset::default(),
                        end: HistoryOffset::default(),
                        kind: HistoryGapKind::MissingTranscript,
                    }],
                },
                HistoryOffset::default(),
                cx,
            );
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &app);
        visual.simulate_resize(size(px(360.), px(360.)));
        let mut prev_strip_height = None::<Pixels>;
        for expanded in [false, true] {
            visual.update(|w, c| w.draw(c).clear());
            let back = visual.debug_bounds("conversation-history-return").unwrap();
            let content = visual.debug_bounds("conversation-history-content").unwrap();
            let strip = visual.debug_bounds("card-status-strip").unwrap();
            assert_eq!(back.size.height, px(24.));
            assert!(back.size.width < px(90.) && back.bottom() <= content.top());
            assert_eq!(strip.size.width, px(336.));
            if let Some(prev_h) = prev_strip_height {
                assert!(strip.size.height >= prev_h, "expanded={expanded} {strip:?}");
            } else {
                assert!(strip.size.height >= px(32.), "{strip:?}");
            }
            prev_strip_height = Some(strip.size.height);
            assert_eq!(strip.bottom(), px(352.));
            assert!(content.bottom() <= strip.top());
            host.update(&mut app, |v, _, c| {
                v.strip.expanded = true;
                c.notify();
            })
            .unwrap();
        }
        host.update(&mut app, |v, _, c| {
            v.set_engine(
                EngineState::Ready {
                    idle: true,
                    waiting: false,
                    root_running: false,
                    background_tasks: 0,
                },
                c,
            );
            assert!(v.displayed_state().is_none());
        })
        .unwrap();
        visual.update(|w, c| w.draw(c).clear());
        assert_eq!(
            visual
                .debug_bounds("conversation-history-content")
                .unwrap()
                .bottom(),
            px(360.)
        );
    }

    #[::core::prelude::v1::test]
    fn history_recovery_more_menu_leaves_eight_points_at_the_window_edge() {
        let mut app = TestAppContext::single();
        let host = app.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Dark, 0), cx);
            view.history_open = true;
            view.send_action = Some(Arc::new(|_| true));
            view.retry = Some(Arc::new(|| true));
            view.engine = EngineState::RecoveryFailed;
            view.last_error_detail = Some("Provider recovery failed".into());
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &app);
        visual.simulate_resize(size(px(520.), px(780.)));
        visual.update(|w, cx| w.draw(cx).clear());
        let strip = visual.debug_bounds("card-status-strip").unwrap();
        let toggle = visual.debug_bounds("card-status-details-toggle").unwrap();
        assert!(strip.right() <= px(520.) && toggle.right() <= strip.right(), "{strip:?}");
        visual.simulate_click(toggle.center(), Modifiers::none());
        visual.update(|w, cx| w.draw(cx).clear());
        let details = visual.debug_bounds("card-status-details").unwrap();
        assert!(details.right() <= strip.right() && details.bottom() <= px(780.), "{details:?}");
    }

    #[::core::prelude::v1::test]
    fn empty_history_page_has_content_area_without_scroll_placeholder() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_action = Some(Arc::new(|_| true));
            view.engine = EngineState::Ready {
                idle: true,
                root_running: false,
                waiting: false,
                background_tasks: 0,
            };
            view.history_open = true;
            view.history_starts.push(None);
            view.handle_runtime_update(
                ConversationUpdate::History {
                    page: HistoryPage {
                        items: Vec::new(),
                        next_offset: HistoryOffset::default(),
                        gaps: Vec::new(),
                    },
                    tail: HistoryOffset::default(),
                },
                cx,
            );
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(360.), px(320.)));
        visual.update(|window, cx| window.draw(cx).clear());
        assert!(visual.debug_bounds("conversation-input").is_none());
        host.update(&mut cx, |view, _, _| {
            assert!(view.history_open);
            assert!(!view.history_pending);
            assert!(!view.history_failed);
            assert!(view.history_panel.entries.rows.is_empty());
            assert!(!view.history_panel.gap);
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn conversation_tail_follow_scrolls_new_rows_but_manual_scroll_keeps_anchor() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx)
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(360.), px(320.)));
        host.update(&mut cx, |view, _, cx| {
            for sequence in 1..=24 {
                view.apply(
                    event(
                        sequence,
                        ConversationEvent::MessageDelta {
                            turn_id: "tail".into(),
                            item_id: format!("item-{sequence}"),
                            text: format!("消息 {sequence}：{}", "内容 ".repeat(8)),
                        },
                    ),
                    cx,
                );
            }
            assert!(view.follows_tail());
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        host.update(&mut cx, |view, _, _| {
            assert!(view.list.max_offset_for_scrollbar().height > px(0.));
            assert_eq!(
                view.list
                    .bounds_for_item(view.row_count() - 1)
                    .unwrap()
                    .bottom(),
                view.list.viewport_bounds().bottom()
            );
        })
        .unwrap();

        host.update(&mut cx, |view, _, cx| {
            view.apply(
                event(
                    25,
                    ConversationEvent::MessageDelta {
                        turn_id: "tail".into(),
                        item_id: "item-25".into(),
                        text: "尾部追加的消息".repeat(8),
                    },
                ),
                cx,
            );
            assert!(view.follows_tail());
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        host.update(&mut cx, |view, _, _| {
            assert_eq!(
                view.list
                    .bounds_for_item(view.row_count() - 1)
                    .unwrap()
                    .bottom(),
                view.list.viewport_bounds().bottom()
            );
        })
        .unwrap();

        visual.simulate_event(ScrollWheelEvent {
            position: point(px(150.), px(100.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(180.))),
            ..Default::default()
        });
        let anchor = host
            .update(&mut cx, |view, _, cx| {
                assert!(!view.follows_tail());
                let anchor = view
                    .scroll_anchor
                    .clone()
                    .expect("manual scroll has an anchor");
                view.apply(
                    event(
                        26,
                        ConversationEvent::MessageDelta {
                            turn_id: "tail".into(),
                            item_id: "item-26".into(),
                            text: "后来追加的消息".repeat(8),
                        },
                    ),
                    cx,
                );
                assert_eq!(view.scroll_anchor.as_ref(), Some(&anchor));
                anchor
            })
            .unwrap();
        assert!(matches!(anchor, RowAnchor::Live(id) if !id.native_id.is_empty()));

        visual.simulate_event(ScrollWheelEvent {
            position: point(px(150.), px(20.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(-4000.))),
            ..Default::default()
        });
        host.update(&mut cx, |view, _, _| {
            assert!(view.follows_tail());
            assert_eq!(view.scroll_anchor, None);
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn conversation_view_keeps_composer_controls_inside_short_and_extreme_viewports() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_action = Some(Arc::new(|_| true));
            view.engine = EngineState::Ready {
                idle: true,
                root_running: false,
                waiting: false,
                background_tasks: 0,
            };
            view.handle_runtime_update(
                ConversationUpdate::Draft(ConversationDraft {
                    view: Default::default(),
                    text: "短窗口草稿".into(),
                    version: 1,
                    generation: "generation".into(),
                }),
                cx,
            );
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(360.), px(360.)));
        visual.update(|window, cx| window.draw(cx).clear());
        let input = visual.debug_bounds("conversation-input").unwrap();
        let send = visual.debug_bounds("conversation-send").unwrap();
        assert!(input.size.height > px(0.) && send.size.height > px(0.));
        assert!(input.origin.y >= px(0.) && send.bottom() <= input.bottom());

        // The smallest detached window has 160pt available below its header.
        visual.simulate_resize(size(px(360.), px(160.)));
        visual.update(|window, cx| window.draw(cx).clear());
        let hint = visual.debug_bounds("conversation-input-hint").unwrap();
        assert!(hint.bottom() <= px(160.) && hint.size.height >= px(14.), "{hint:?}");

        // A very small viewport is a no-panic/layout smoke check. The normal
        // short-window contract is asserted at 360px above.
        visual.simulate_resize(size(px(360.), px(120.)));
        visual.update(|window, cx| window.draw(cx).clear());
        let tiny_input = visual
            .debug_bounds("conversation-input")
            .expect("composer remains mounted at an extreme height");
        assert!(tiny_input.size.height > px(0.));
    }

    #[::core::prelude::v1::test]
    fn quiet_reconnecting_renders_inline_pill_preserves_zero_layout_jump_and_escalates_after_timeout()
    {
        use matou_native_runtime::{
            conversation::history::ReplayBinding,
            protocol::{RestoreReason, RestoreStatus},
        };

        let redraw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear();
            });
        };

        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 1), cx);
            view.send_action = Some(Arc::new(|_| true));
            view.retry = Some(Arc::new(|| true));
            view.preseed_starting_if_uninitialized(cx);
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(480.), px(420.)));
        redraw(&mut visual);

        // Frame 0: pre-seeded Starting shows inline reconnecting pill with no status banner above composer.
        assert!(visual.debug_bounds("card-status-strip").is_none());
        assert!(visual.debug_bounds("restore-panel").is_none());
        let pill_frame0 = visual
            .debug_bounds("conversation-reconnecting-pill")
            .expect("Scheme B reconnecting pill renders on frame 0");
        assert_eq!(pill_frame0.size.height, px(34.));
        assert!(visual.debug_bounds("conversation-send").is_none());

        // Millisecond 1: Inspect binds local history (generation = 0) + RestoreStatus::Checking.
        let snapshot_id = "eager-local-snapshot-1".to_owned();
        host.update(&mut visual, |view, _, cx| {
            view.handle_runtime_update(
                ConversationUpdate::HistoryBinding(ReplayBinding {
                    snapshot: snapshot_id.clone(),
                    provider: ProviderId::Claude,
                    session_id: "aa000000-0000-4000-8000-000000000001".into(),
                    generation: 0,
                    read_on_mount: false,
                }),
                cx,
            );
            view.handle_runtime_update(ConversationUpdate::Restore(RestoreStatus::Checking), cx);
            view.handle_runtime_update(
                ConversationUpdate::Draft(ConversationDraft {
                    view: Default::default(),
                    text: String::new(),
                    version: 0,
                    generation: "g0".into(),
                }),
                cx,
            );
            assert_eq!(view.displayed_state(), None);
        })
        .unwrap();
        redraw(&mut visual);
        assert!(visual.debug_bounds("card-status-strip").is_none());
        assert!(visual.debug_bounds("restore-panel").is_none());
        assert!(visual.debug_bounds("conversation-placeholder").is_some());
        let composer_while_connecting = visual
            .debug_bounds("conversation-input-card")
            .expect("composer card mounted");

        // User types a draft while reconnecting — draft stays editable.
        host.update(&mut visual, |view, window, cx| {
            view.input.draft.update(cx, |editor, cx| {
                editor.replace_text_in_range(None, "连接期间先写好的草稿", window, cx);
            });
            assert_eq!(view.input.draft.read(cx).text, "连接期间先写好的草稿");
            cx.notify();
        })
        .unwrap();
        redraw(&mut visual);

        // Ready arrives: inline pill morphs in-place into the 34x34 send button with 0.0px composer jump.
        host.update(&mut visual, |view, _, cx| {
            view.handle_runtime_update(
                ConversationUpdate::HistoryBinding(ReplayBinding {
                    snapshot: snapshot_id.clone(),
                    provider: ProviderId::Claude,
                    session_id: "aa000000-0000-4000-8000-000000000001".into(),
                    generation: 1,
                    read_on_mount: false,
                }),
                cx,
            );
            view.handle_runtime_update(ConversationUpdate::Restore(RestoreStatus::Restored), cx);
            view.set_engine(READY, cx);
            assert!(view.quiet_reconnecting_elapsed().is_none());
            assert_eq!(view.displayed_state(), None);
        })
        .unwrap();
        redraw(&mut visual);
        assert!(visual.debug_bounds("card-status-strip").is_none());
        let send_bounds = visual
            .debug_bounds("conversation-send")
            .expect("send button replaces reconnecting pill on Ready");
        assert_eq!(send_bounds.size.height, px(34.));
        let composer_when_ready = visual.debug_bounds("conversation-input-card").unwrap();
        assert_eq!(
            composer_while_connecting.origin.y, composer_when_ready.origin.y,
            "composer top Y must shift by 0px when Ready arrives"
        );
        assert_eq!(
            composer_while_connecting.size.height, composer_when_ready.size.height,
            "composer height must shift by 0px when Ready arrives"
        );

        // Verify the 80ms timer task flips reconnect_timed_out after 8s simulated clock advance.
        host.update(&mut visual, |view, _, cx| {
            view.handle_runtime_update(ConversationUpdate::Restore(RestoreStatus::Checking), cx);
            assert!(view.quiet_reconnecting_elapsed().is_some());
        })
        .unwrap();
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(9));
        redraw(&mut visual);
        host.update(&mut visual, |view, _, _| {
            assert!(view.reconnect_timed_out);
            assert_eq!(
                view.displayed_state(),
                Some(ConversationStateView::RestoreUnverified)
            );
        })
        .unwrap();

        // Verify on a clean first-draw frame buffer (GPUI Frame::clear retains historical debug_bounds keys)
        // that non-empty draft omits placeholder and >8s timeout omits pill & escalates to rescue strip.
        let timeout_host = cx.add_window(|window, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 1), cx);
            view.retry = Some(Arc::new(|| true));
            view.reconnect_started_at =
                Some(std::time::Instant::now() - std::time::Duration::from_secs(9));
            view.handle_runtime_update(ConversationUpdate::Restore(RestoreStatus::Checking), cx);
            view.input.draft.update(cx, |editor, cx| {
                editor.replace_text_in_range(None, "连接期间草稿", window, cx);
            });
            view
        });
        let mut timeout_visual = VisualTestContext::from_window(timeout_host.into(), &cx);
        timeout_visual.simulate_resize(size(px(480.), px(420.)));
        redraw(&mut timeout_visual);
        assert!(
            timeout_visual
                .debug_bounds("conversation-placeholder")
                .is_none(),
            "non-empty draft must not paint placeholder"
        );
        assert!(
            timeout_visual
                .debug_bounds("conversation-reconnecting-pill")
                .is_none(),
            ">8s timeout must hide inline reconnecting pill"
        );
        assert!(
            timeout_visual.debug_bounds("restore-panel").is_some(),
            ">8s reconnection escalates to rescue strip"
        );

        // Immediate real failure (e.g. Blocked) surfaces rescue strip immediately without waiting 8s.
        host.update(&mut visual, |view, _, cx| {
            view.handle_runtime_update(
                ConversationUpdate::Restore(RestoreStatus::Blocked(
                    RestoreReason::IdentityMismatch,
                )),
                cx,
            );
            assert!(view.quiet_reconnecting_elapsed().is_none());
        })
        .unwrap();
        redraw(&mut visual);
        assert!(visual.debug_bounds("restore-panel").is_some());
    }

    #[::core::prelude::v1::test]
    fn empty_card_shows_water_while_populated_card_reconnects_silently() {
        use matou_native_runtime::{
            conversation::{MessageRole, continuation::Update},
            protocol::ComposerUpdate,
        };

        let redraw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear();
            });
        };

        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 1), cx);
            view.send_action = Some(Arc::new(|_| true));
            view.preseed_starting_if_uninitialized(cx);
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(480.), px(420.)));
        redraw(&mut visual);

        // Empty card while Starting mounts native water ripple instead of blank preparing card.
        assert!(
            visual.debug_bounds("conversation-empty-water").is_some(),
            "empty card in Starting must mount recovery water"
        );
        host.update(&mut visual, |view, _, _| {
            assert_eq!(view.displayed_state(), None);
            assert!(view.empty_water.is_some());
        })
        .unwrap();

        // Reach Ready and append a real message turn -> water unmounts cleanly.
        host.update(&mut visual, |view, _, cx| {
            view.set_engine(READY, cx);
            view.handle_runtime_update(
                ConversationUpdate::Envelope(EventEnvelope {
                    meta: EventMeta {
                        card_id: "card-1".into(),
                        provider: ProviderId::Antigravity,
                        session_id: "sess-1".into(),
                        generation: 1,
                        sequence: 1,
                    },
                    event: ConversationEvent::MessageDone {
                        turn_id: "t1".into(),
                        item_id: "m1".into(),
                        role: MessageRole::Assistant,
                        text: "已有历史消息".into(),
                    },
                }),
                cx,
            );
            assert_eq!(view.row_count(), 1);
        })
        .unwrap();
        redraw(&mut visual);
        host.update(&mut visual, |view, _, _| {
            assert!(view.empty_water.is_none());
        })
        .unwrap();

        // Reconnecting (e.g. Antigravity bypassPermissions switch) keeps visible rows,
        // does NOT mount water, does NOT show "正在准备会话", and activates quiet reconnect pill.
        host.update(&mut visual, |view, _, cx| {
            view.handle_runtime_update(
                ConversationUpdate::Composer(ComposerUpdate::Continuation(Update::Reconnected)),
                cx,
            );
            assert_eq!(view.row_count(), 1, "existing messages must stay visible during reconnect");
            assert!(view.replay.disconnected);
            assert!(view.quiet_reconnecting_elapsed().is_some());
            assert_eq!(
                view.displayed_state(),
                None,
                "Recovering with quiet reconnect must not show Preparing Session card"
            );
        })
        .unwrap();
        redraw(&mut visual);
        host.update(&mut visual, |view, _, _| {
            assert!(
                view.empty_water.is_none(),
                "populated card reconnecting must stay seamless without water overlay"
            );
        })
        .unwrap();
    }
}

#[cfg(all(test, unix, feature = "conversation-fake"))]
#[path = "conversation_provider_matrix_tests.rs"]
mod provider_matrix_tests;
