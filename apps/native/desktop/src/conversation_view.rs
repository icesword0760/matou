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
        HistoryItemKind, HistoryOffset, HistoryPage, ReplayPage, ReplayPosition, ReplayRequest,
    },
    protocol::{ConversationAction, ConversationUpdate},
};

use crate::{
    conversation_cards::{self, RequestControls},
    conversation_input::{self, ConversationInput},
    conversation_skin,
    conversation_states,
    conversation_style::{ConversationStyle, RADIUS_LG},
    skin_engine::{ResolvedSkin, SurfaceRole, SurfaceRolePalette},
};

pub use crate::card_status_strip::{ConversationStateView, HostStatus, StatusAction};

mod history_process_group;
mod process_group;
mod process_group_view;
use process_group_view::LiveRows;
mod replay;
use replay::{HistorySurface, ReplayTimeline, RowAnchor};

const TAIL_THRESHOLD: Pixels = px(24.);

// Height of the card content (not the whole window). The thresholds are the
// combined minimums of the timeline, request, one-line strip and composer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RequestSpace {
    Normal,
    OneMessageLine,
    CompactHeader,
    ScrollCard,
}

impl RequestSpace {
    fn for_height(height: Pixels) -> Self {
        if height >= px(355.) {
            Self::Normal
        } else if height >= px(343.) {
            Self::OneMessageLine
        } else if height >= px(323.) {
            Self::CompactHeader
        } else {
            Self::ScrollCard
        }
    }

    pub(super) fn body_minimum(self) -> f32 {
        // In a short card the viewport includes the body's 12pt top padding.
        if self == Self::Normal { 24. } else { 36. }
    }

    pub(super) fn compact_header(self) -> bool {
        matches!(self, Self::CompactHeader | Self::ScrollCard)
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

pub struct ConversationView {
    pub(super) timeline: Timeline,
    live_rows: LiveRows,
    pub(super) provider: Option<ProviderProfile>,
    command_menu_open: bool,
    pub(super) skin: Arc<ResolvedSkin>,
    follow_tail: bool,
    scroll_anchor: Option<RowAnchor>,
    replay: ReplayTimeline,
    list: ListState,
    scrollbar_hovered: bool,
    expanded_tools: HashSet<TimelineItemId>,
    pub(super) send_action: Option<Arc<dyn Fn(ConversationAction) -> bool>>,
    pub(super) send_command: Option<Arc<dyn Fn(WorkerCommand) -> bool>>,
    pub(super) request_controls: HashMap<TimelineItemId, RequestControls>,
    pub(super) request_in_flight: Option<TimelineItemId>,
    pinned_request: Option<TimelineItemId>,
    request_space: Option<RequestSpace>,
    pub(super) request_scroll: ScrollHandle,
    pub(super) request_focus: Option<TimelineItemId>,
    pub(super) usage: Option<(u64, u64)>,
    pub(super) input: ConversationInput,
    pub(super) engine: EngineState,
    pub history_open: bool,
    pub show_saved_draft: bool,
    switch_failure: Option<ConversationStateView>,
    switch_in_progress: bool,
    history_page: Option<HistoryPage>,
    panel_replay: Option<ReplayPage>,
    panel_request: Option<ReplayRequest>,
    history_tail: Option<HistoryOffset>,
    history_starts: Vec<Option<HistoryOffset>>,
    history_detail: Option<String>,
    history_pending: bool,
    history_failed: bool,
    pub history_return: Option<std::rc::Rc<dyn Fn(&mut Window, &mut App)>>,
    pub(super) retry: Option<Arc<dyn Fn() -> bool>>,
    pub(super) retrying: bool,
    latest_worker_event: Option<(u64, u64)>,
    pub open_settings: Option<std::rc::Rc<dyn Fn(&mut Window, &mut App)>>,
    pub(super) strip: conversation_states::StripControls,
    pub(super) host_statuses: Vec<conversation_states::HostStatus>,
    pub(super) strip_commands: Option<std::rc::Rc<dyn Fn(StatusAction, &mut Window, &mut App)>>,
    pub(super) strip_locale: matou_native_core::sessions::InterfaceLocale,
    pub(super) strip_read_only: bool,
    pub(super) strip_blocked: bool,
    pub(super) backfill_failed: bool,
    pub(super) state_surface: Option<ConversationStateView>,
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
            input: ConversationInput::new(&skin, cx),
            engine: EngineState::Stopped,
            history_open: false,
            show_saved_draft: false,
            switch_failure: None,
            switch_in_progress: false,
            history_page: None,
            panel_replay: None,
            panel_request: None,
            history_tail: None,
            history_starts: Vec::new(),
            history_detail: None,
            history_pending: false,
            history_failed: false,
            history_return: None,
            retry: None,
            retrying: false,
            latest_worker_event: None,
            open_settings: None,
            strip: conversation_states::StripControls::new(cx),
            host_statuses: Vec::new(),
            strip_commands: None,
            strip_locale: Default::default(),
            strip_read_only: false,
            strip_blocked: false,
            backfill_failed: false,
            state_surface: None,
            timeline: Timeline::default(),
            live_rows: LiveRows::default(),
            provider: None,
            command_menu_open: false,
            skin,
            follow_tail: true,
            scroll_anchor: None,
            replay: ReplayTimeline::default(),
            list,
            scrollbar_hovered: false,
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
        }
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
            cx.notify();
        }
    }

    pub fn has_strip(&self) -> bool {
        self.displayed_state().is_some()
    }
    pub fn open_status_menu(&mut self, p: Point<Pixels>, w: &mut Window, c: &mut Context<Self>) {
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

    pub(super) fn configure_provider(&mut self, profile: Option<ProviderProfile>) {
        if self.provider != profile {
            self.provider = profile;
            self.command_menu_open = false;
        }
    }

    pub fn apply(&mut self, envelope: EventEnvelope, cx: &mut Context<Self>) {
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
            self.live_rows.observe_identity(&envelope.meta);
            self.latest_worker_event = Some(sequence);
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
        if let ConversationEvent::UsageUpdated {
            input_tokens,
            output_tokens,
        } = &envelope.event
        {
            self.usage = Some((*input_tokens, *output_tokens));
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
                .or_insert_with(|| RequestControls::new(request, &self.skin, cx));
            if self
                .pinned_request
                .as_ref()
                .is_none_or(|id| self.request_is_closed(id))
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
                .and_then(|id| self.pending_requests_after(id).next())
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

    pub fn set_skin(&mut self, skin: Arc<ResolvedSkin>, cx: &mut Context<Self>) {
        if Arc::ptr_eq(&self.skin, &skin) {
            return;
        }
        self.skin = skin;
        self.input.set_skin(&self.skin, cx);
        for controls in self.request_controls.values() {
            controls.set_skin(&self.skin, cx);
        }
        cx.notify();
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
            EngineState::Starting | EngineState::Recovering | EngineState::Switching => self
                .state_surface
                .or(Some(ConversationStateView::LoadingHistory)),
            EngineState::StopUnconfirmed => Some(ConversationStateView::StopUnconfirmed),
            EngineState::RecoveryFailed => Some(ConversationStateView::RecoveryFailed),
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
        }
        self.input.sync_engine(state);
        cx.notify();
    }

    pub(super) fn handle_worker_event(&mut self, event: WorkerEvent, cx: &mut Context<Self>) {
        match event {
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
                        ControllerError::Adapter(error) if error.code == "WAITING_FOR_ANSWER" => {
                            Some("请先处理待答请求，草稿已保留")
                        }
                        _ => None,
                    };
                    if !self.input.fail_send(self.engine, notice) {
                        let retrying = std::mem::take(&mut self.retrying);
                        self.state_surface =
                            Some(if matches!(error, ControllerError::UnsupportedMode(_)) || matches!(&error, ControllerError::Adapter(e) if e.code == "unsupported") {
                                ConversationStateView::UnsupportedTarget
                            } else if retrying || matches!(
                                self.engine,
                                EngineState::Starting | EngineState::Recovering
                            ) {
                                ConversationStateView::RecoveryFailed
                            } else {
                                ConversationStateView::NetworkInterrupted
                            });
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
                self.input.accept_draft(draft, None, &self.skin, cx);
                conversation_input::sync_editor(self, cx);
            }
            ConversationUpdate::DraftEdited { draft, accepted } => {
                self.input
                    .accept_draft(draft, Some(accepted), &self.skin, cx);
                conversation_input::sync_editor(self, cx);
            }
            ConversationUpdate::History { page, tail } => {
                self.history_pending = false;
                if self.history_open {
                    self.history_tail = Some(tail);
                    self.history_page = Some(page);
                }
            }
            ConversationUpdate::HistoryBinding(binding) => self.bind_history(binding, cx),
            ConversationUpdate::HistoryResult { request, result } => {
                self.receive_history(request, result, cx)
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
        self.history_page = None;
        self.panel_replay = None;
        self.panel_request = None;
        self.history_tail = None;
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

    fn render_history(
        &mut self,
        colors: SurfaceRolePalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.history_starts.is_empty() {
            self.history_starts.push(None);
            self.request_history(None);
        }
        let recent = self.history_starts.last() == Some(&None);
        let next = self
            .history_page
            .as_ref()
            .zip(self.history_tail)
            .and_then(|(page, tail)| (page.next_offset < tail).then_some(page.next_offset));
        let button = |id, label| {
            Button::new((id, cx.entity_id()))
                .small()
                .outline()
                .text_color(rgba(colors.text))
                .child(conversation_skin::label(label, colors.text))
        };
        let back = button("conversation-history-return", self.strip_locale.text("返回", "Back"))
            .flex_none()
            .h(px(24.))
            .debug_selector(|| "conversation-history-return".into())
            .on_click(cx.listener(|view, _, window, cx| view.close_history(window, cx)));
        let earlier = self
            .panel_replay
            .as_ref()
            .and_then(|page| page.earlier.clone());
        let later = self
            .panel_replay
            .as_ref()
            .and_then(|page| page.later.clone());
        let oldest = self
            .panel_replay
            .as_ref()
            .and_then(|page| page.oldest.clone());
        let common_panel = self.panel_replay.is_some();
        let previous = button("conversation-history-previous", "上一页")
            .disabled(
                self.history_pending
                    || if common_panel {
                        earlier.is_none()
                    } else {
                        self.history_starts.len() < 2
                    },
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                if let Some(cursor) = earlier.clone() {
                    view.request_panel(ReplayPosition::Before(cursor), None);
                } else if view.history_starts.len() > 1 {
                    view.history_starts.pop();
                    let from = *view.history_starts.last().unwrap();
                    view.request_history(from);
                }
                cx.notify();
            }));
        let following = button("conversation-history-next", "下一页")
            .disabled(
                self.history_pending
                    || if common_panel {
                        later.is_none()
                    } else {
                        next.is_none()
                    },
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                if let Some(cursor) = later.clone() {
                    view.request_panel(ReplayPosition::From(cursor), None);
                } else if let Some(next) = next {
                    view.history_starts.push(Some(next));
                    view.request_history(Some(next));
                }
                cx.notify();
            }));
        let earliest = button("conversation-history-start", "从头查看")
            .disabled(self.history_pending || (common_panel && oldest.is_none()))
            .on_click(cx.listener(move |view, _, _, cx| {
                if let Some(cursor) = oldest.clone() {
                    view.request_panel(ReplayPosition::From(cursor), None);
                } else {
                    let from = Some(HistoryOffset::default());
                    view.history_starts.push(from);
                    view.request_history(from);
                }
                cx.notify();
            }));
        let history_style = ConversationStyle::resolve(&self.skin);
        let rows = self.history_page.as_ref().map(|page| {
            let mut items = page.items.iter().collect::<Vec<_>>();
            if recent {
                items.reverse();
            }
            let mut previous = None;
            items
                .into_iter()
                .map(|item| {
                    let content = self.render_history_row(
                        HistorySurface::Panel,
                        item.kind,
                        &item.id,
                        &item.payload,
                        window,
                        cx,
                    );
                    div()
                        .flex()
                        .justify_center()
                        .mt(px(flow_gap(
                            previous.replace(item.kind.into()),
                            item.kind.into(),
                        )))
                        .child(message_column(&history_style).child(content))
                })
                .collect::<Vec<_>>()
        });
        let replay_rows = self.panel_replay.as_ref().map(|page| {
            let mut previous = None;
            page.rows
                .iter()
                .map(|row| {
                    let content = self.render_history_row(
                        HistorySurface::Panel,
                        row.kind,
                        &row.id,
                        &row.payload,
                        window,
                        cx,
                    );
                    div()
                        .flex()
                        .justify_center()
                        .mt(px(flow_gap(
                            previous.replace(row.kind.into()),
                            row.kind.into(),
                        )))
                        .child(message_column(&history_style).child(content))
                })
                .collect::<Vec<_>>()
        });
        let history_retry = Button::new(("conversation-history-retry", cx.entity_id()))
            .small()
            .outline()
            .text_color(rgba(colors.text))
            .child(conversation_skin::label("重试", colors.text))
            .on_click(cx.listener(|view, _, _, cx| {
                view.retry_panel();
                cx.notify();
            }));
        let live_blank_session =
            self.timeline.items().is_empty() && matches!(self.engine, EngineState::Ready { .. });
        let content = div()
            .id(("conversation-history-page", cx.entity_id()))
            .debug_selector(|| "conversation-history-content".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(crate::conversation_style::SCROLL_GUTTER))
            .children(
                self.show_saved_draft
                    .then(|| self.input.draft.read(cx).text.clone())
                    .filter(|text| !text.is_empty())
                    .map(|text| {
                        framed_panel(colors)
                            .child(conversation_text("未发送的草稿").text_color(rgba(colors.muted)))
                            .child(conversation_text(&text))
                    }),
            )
            .children(if self.history_failed {
                Some(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.))
                        .child(conversation_text("完整历史暂不可回填"))
                        .child(history_retry),
                )
            } else if self.history_pending {
                Some(conversation_text("正在读取会话记录…"))
            } else {
                None
            })
            .children(self.panel_replay.as_ref().map(|page| {
                div()
                    .flex()
                    .flex_col()
                    .pb(px(16.))
                    .when(page.gap.is_some() && !self.history_failed, |panel| {
                        panel.child(
                            conversation_text("完整历史暂不可回填").text_color(rgba(colors.muted)),
                        )
                    })
                    .when(page.rows.is_empty() && page.gap.is_none(), |panel| {
                        panel.child(conversation_text("暂无历史记录"))
                    })
                    .children(replay_rows.into_iter().flatten())
            }))
            .children(self.history_page.as_ref().map(|page| {
                div()
                    .flex()
                    .flex_col()
                    .pb(px(16.))
                    .when(!page.gaps.is_empty() && !live_blank_session, |panel| {
                        panel.child(
                            conversation_text("完整历史暂不可回填").text_color(rgba(colors.muted)),
                        )
                    })
                    .when(
                        page.items.is_empty() && (page.gaps.is_empty() || live_blank_session),
                        |panel| panel.child(conversation_text("暂无历史记录")),
                    )
                    .children(rows.into_iter().flatten())
            }));
        conversation_surface(&self.skin, colors.background)
            .text_color(rgba(colors.text))
            .text_size(px(13.))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .h(px(42.))
                    .items_center()
                    .justify_between()
                    .px(px(10.))
                    .bg(rgba(colors.background))
                    .border_b_1()
                    .border_color(rgba(colors.border))
                    .child("会话历史")
                    .child(if recent {
                        div().flex().child(earliest).child(back)
                    } else {
                        div().flex().child(previous).child(following).child(back)
                    }),
            )
            .child(content)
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

    fn open_request(&mut self, id: TimelineItemId, cx: &mut Context<Self>) {
        self.pinned_request = Some(id);
        self.request_focus = self
            .pinned_request
            .clone()
            .filter(|request| self.request_is_pending(request));
        self.request_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    pub fn owns_vertical_scroll_at(&self, position: Point<Pixels>) -> bool {
        !(self.history_open && self.send_action.is_some())
            && (self.list.viewport_bounds().contains(&position)
                || (self.pinned_request.is_some()
                    && self.request_scroll.max_offset().height > px(0.)
                    && self.request_scroll.bounds().contains(&position)))
    }

    pub(super) fn distance_from_tail(&self) -> Pixels {
        self.list.max_offset_for_scrollbar().height + self.list.scroll_px_offset_for_scrollbar().y
    }

    #[cfg(test)]
    pub(super) fn timeline_viewport(&self) -> Bounds<Pixels> {
        self.list.viewport_bounds()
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
        let colors = self.colors();
        let panel = conversation_cards::render(self, &current, colors, window, cx)?;
        let current_pending = self.request_is_pending(&current);
        Some(
            div()
                .debug_selector(|| format!("conversation-pinned-{}", current.native_id))
                .px(px(crate::conversation_style::SCROLL_GUTTER))
                .pt(px(8.))
                .pb(px(12.))
                // Reserve the request header, one line of its scrollable body and
                // one action row before the multiline composer takes more space.
                .min_h_0()
                .when(current_pending, |area| {
                    let header = if self.request_space(window).compact_header() {
                        18.
                    } else {
                        38.
                    };
                    area.min_h(px(8.
                        + 12.
                        + 2.
                        + header
                        + self.request_space(window).body_minimum()
                        + 64.))
                })
                .flex()
                .flex_col()
                .items_center()
                .gap(px(3.))
                .on_scroll_wheel(stop_vertical_scroll)
                .child(panel)
                .when_some(self.other_pending_request().cloned(), |area, id| {
                    area.child(
                        Button::new(("next-request", cx.entity_id()))
                            .debug_selector(|| "conversation-other-requests".into())
                            .small()
                            .ghost()
                            .child(conversation_skin::label("其他待答请求", self.colors().text))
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
                            .child(conversation_skin::label("收起请求", self.colors().text))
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
        }
    }

    fn record_user_scroll(&mut self, cx: &mut Context<Self>) {
        let top = self.list.logical_scroll_top();
        let distance = self.distance_from_tail();
        self.set_follow_tail(top.item_ix == self.row_count() || distance < TAIL_THRESHOLD);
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
        body: &str,
        expanded: bool,
        button_key: SharedString,
        details_selector: Option<String>,
        details_scroll: Option<ScrollHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_toggle: F,
    ) -> Div
    where
        F: Fn(&mut ConversationView, &mut Window, &mut Context<ConversationView>) + 'static,
    {
        let (glyph, glyph_color) = self.tool_glyph(style, status);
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
                    .on_click(cx.listener(move |view, _, window, cx| on_toggle(view, window, cx)))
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
                            .flex_none()
                            .child(conversation_text(name)),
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
                            .mr(px(6.))
                            .truncate()
                            .child(SharedString::from(summary.lines().collect::<Vec<_>>().join(" "))),
                    )
                    .child(toggle),
            )
            .when(expanded, |panel| {
                let detail = div()
                    .debug_selector(|| "conversation-tool-detail-card".into())
                    .ml(px(22.))
                    .mt(px(4.))
                    .mb(px(2.))
                    .max_h(px(260.))
                    .border(px(0.5))
                    .border_color(rgba(style.border_l1))
                    .rounded(px(RADIUS_LG))
                    .bg(rgba(style.code_bg))
                    .px(px(16.))
                    .py(px(12.))
                    .font_family(if cfg!(windows) { "Consolas" } else { "Menlo" })
                    .text_size(px(style.tool_detail_font))
                    .line_height(px(style.tool_detail_line))
                    .text_color(rgba(style.secondary))
                    .whitespace_normal();
                let content = replay::selectable_text(body_key.clone(), body, window, cx);
                if let Some(scroll) = details_scroll {
                    panel.child(
                        detail
                            .id(body_key)
                            .relative()
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .child(content)
                            .vertical_scrollbar(&scroll),
                    )
                } else {
                    panel.child(detail.overflow_y_scrollbar().child(content))
                }
            })
    }

    fn render_live_tool(
        &self,
        item: &TimelineItem,
        style: &ConversationStyle,
        details_scroll: Option<ScrollHandle>,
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
        let summary = conversation_cards::describe_arguments(&detail.input);
        let body = if expanded {
            conversation_cards::format_tool_details(
                &detail.input,
                &detail.stream,
                detail.output.as_ref(),
            )
        } else {
            String::new()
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

    fn render_row(&self, item: &TimelineItem, window: &mut Window, cx: &mut Context<Self>) -> Div {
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
            TimelineKind::UserText { text } => {
                user_row(column, style, conversation_text(text))
            }
            TimelineKind::AssistantText { text, .. } => assistant_row(
                column,
                style,
                div()
                    .debug_selector(|| {
                        format!("conversation-assistant-{}", item.sequence)
                    })
                    .w_full()
                    .min_w_0()
                    .child(conversation_skin::assistant_markdown(
                        item_key, text, &self.skin, window, cx,
                    )),
            ),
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
            TimelineKind::CompactionBoundary => column.child(
                div()
                    .border_t_1()
                    .border_color(rgba(style.border_l1))
                    .pt(px(8.))
                    .text_size(px(12.))
                    .line_height(px(20.))
                    .text_color(rgba(style.tertiary))
                    .child("会话上下文已整理"),
            ),
            TimelineKind::Approval { state, .. } | TimelineKind::Question { state, .. } => {
                let id = item.id.clone();
                let title = if matches!(item.kind, TimelineKind::Approval { .. }) {
                    "审批"
                } else {
                    "问题"
                };
                column.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(12.))
                                .line_height(px(20.))
                                .text_color(rgba(style.tertiary))
                                .child(format!(
                                    "{title} · {}",
                                    conversation_cards::request_status_for(
                                        *state,
                                        self.request_controls.get(&item.id),
                                    )
                                )),
                        )
                        .child(
                            Button::new(item_key)
                                .small()
                                .ghost()
                                .text_color(rgba(style.text))
                                .child(conversation_skin::label("打开", style.text))
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.open_request(id.clone(), cx)
                                })),
                        ),
                )
            }
        })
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
        self.strip.sync(current, attempt, window);
        let mut statuses: Vec<_> = self.host_statuses.iter().map(|s| s.state).collect();
        for state in self.engine_status().into_iter().chain(
            self.backfill_failed
                .then_some(ConversationStateView::BackfillFailed),
        ) {
            if !statuses.contains(&state) {
                statuses.push(state);
            }
        }
        self.strip.validate_inspection(&statuses);
        let state = current.map(|winner| {
            let state = self.strip.inspected.unwrap_or(winner);
            conversation_states::render(state, statuses, colors, self, window, cx)
        });
        if self.history_open && self.send_action.is_some() {
            return self
                .render_history(colors, window, cx)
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
        let request = self.render_pinned_request(window, cx);
        let scrollbar_list = self.list.clone();
        let live_viewport = self.live_rows.viewport.clone();
        let thumb_color = conversation_skin::ComponentTheme::global(cx).scrollbar_thumb;
        let style = ConversationStyle::resolve(&self.skin);
        conversation_surface(&self.skin, style.background)
            .relative()
            .id(("conversation-body", cx.entity_id()))
            .when(pending && space == RequestSpace::ScrollCard, |card| {
                card.overflow_y_scroll()
            })
            .child(
                canvas(
                    move |bounds, window, _| {
                        let next = RequestSpace::for_height(bounds.size.height);
                        if next != space {
                            let measured = measured.clone();
                            window.on_next_frame(move |_, cx| {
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
                            well.on_mouse_down(MouseButton::Left, move |_, window, _| {
                                window.focus(&input)
                            })
                        },
                    )
                    // Let the column stretch the viewport across the card. A percentage
                    // width can resolve to zero while measuring a wrapped composer.
                    .flex_1()
                    .min_h(px(if pending && space != RequestSpace::Normal {
                        24.
                    } else {
                        48.
                    }))
                    .min_w_0()
                    // The list has already handled this wheel in the bubble phase.
                    // Keep the surrounding horizontal scroller from using it again.
                    .on_scroll_wheel(stop_vertical_scroll)
                    .child(
                        canvas(
                            move |bounds, _, _| live_viewport.set(bounds.size),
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
            .children(request)
            .children(state)
            .child(conversation_input::render(self, cx))
            .into_any_element()
    }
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

fn user_row(row: Div, style: ConversationStyle, text: impl IntoElement) -> Div {
    row.flex().justify_end().child(
        div()
            .w(relative(style.user_max_ratio))
            .min_w_0()
            .flex()
            .justify_end()
            .child(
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
                    .child(text),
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
            assert_eq!(view.history_page.as_ref().unwrap().items.len(), 1);
            assert_eq!(view.history_page.as_ref().unwrap().items[0].id, "history-1");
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
            assert!(view.history_page.is_none());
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
            view.history_page = Some(HistoryPage {
                items: vec![],
                next_offset: HistoryOffset::default(),
                gaps: vec![HistoryGap {
                    start: HistoryOffset::default(),
                    end: HistoryOffset::default(),
                    kind: HistoryGapKind::MissingTranscript,
                }],
            });
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &app);
        visual.simulate_resize(size(px(360.), px(360.)));
        for height in [32., 44.] {
            visual.update(|w, c| w.draw(c).clear());
            let back = visual.debug_bounds("conversation-history-return").unwrap();
            let content = visual.debug_bounds("conversation-history-content").unwrap();
            let strip = visual.debug_bounds("card-status-strip").unwrap();
            assert_eq!(back.size.height, px(24.));
            assert!(back.size.width < px(90.) && back.bottom() <= content.top());
            assert_eq!(strip.size, size(px(360.), px(height)));
            assert_eq!(strip.bottom(), px(360.));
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
            assert!(
                view.history_page
                    .as_ref()
                    .is_some_and(|page| page.items.is_empty())
            );
            assert!(
                view.history_page
                    .as_ref()
                    .is_some_and(|page| page.gaps.is_empty())
            );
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

        // A very small viewport is a no-panic/layout smoke check. The normal
        // short-window contract is asserted at 360px above.
        visual.simulate_resize(size(px(360.), px(120.)));
        visual.update(|window, cx| window.draw(cx).clear());
        let tiny_input = visual
            .debug_bounds("conversation-input")
            .expect("composer remains mounted at an extreme height");
        assert!(tiny_input.size.height > px(0.));
    }
}

#[cfg(all(test, unix, feature = "conversation-fake"))]
#[path = "conversation_provider_matrix_tests.rs"]
mod provider_matrix_tests;
