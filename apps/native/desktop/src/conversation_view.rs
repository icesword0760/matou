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
    conversation::history::{HistoryItemKind, HistoryOffset, HistoryPage},
    protocol::{ConversationAction, ConversationUpdate},
};

use crate::{
    conversation_cards::{self, RequestControls},
    conversation_input::{self, ConversationInput},
    conversation_skin,
    conversation_states::{self, ConversationStateView},
    skin_engine::{ResolvedSkin, SurfaceRole, SurfaceRolePalette},
};

const TAIL_THRESHOLD: Pixels = px(24.);

pub struct ConversationView {
    pub(super) timeline: Timeline,
    pub(super) provider: Option<ProviderProfile>,
    command_menu_open: bool,
    pub(super) skin: Arc<ResolvedSkin>,
    follow_tail: bool,
    scroll_anchor: Option<TimelineItemId>,
    list: ListState,
    expanded_tools: HashSet<TimelineItemId>,
    pub(super) send_action: Option<Arc<dyn Fn(ConversationAction) -> bool>>,
    pub(super) send_command: Option<Arc<dyn Fn(WorkerCommand) -> bool>>,
    pub(super) request_controls: HashMap<TimelineItemId, RequestControls>,
    pub(super) request_in_flight: Option<TimelineItemId>,
    pinned_request: Option<TimelineItemId>,
    pub(super) request_scroll: ScrollHandle,
    pub(super) request_focus: Option<TimelineItemId>,
    pub(super) input: ConversationInput,
    pub(super) engine: EngineState,
    pub history_open: bool,
    pub show_saved_draft: bool,
    switch_failed: bool,
    history_page: Option<HistoryPage>,
    history_tail: Option<HistoryOffset>,
    history_starts: Vec<Option<HistoryOffset>>,
    history_detail: Option<String>,
    history_pending: bool,
    history_failed: bool,
    pub history_return: Option<std::rc::Rc<dyn Fn(&mut Window, &mut App)>>,
    pub(super) retry: Option<Arc<dyn Fn()>>,
    pub(super) retrying: bool,
    pub(super) ignore_error_after_retry: bool,
    pub open_settings: Option<std::rc::Rc<dyn Fn(&mut Window, &mut App)>>,
    pub(super) state_surface: Option<ConversationStateView>,
}

impl ConversationView {
    pub fn new(skin: Arc<ResolvedSkin>, cx: &mut Context<Self>) -> Self {
        let list = ListState::new(0, ListAlignment::Bottom, px(360.));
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
            switch_failed: false,
            history_page: None,
            history_tail: None,
            history_starts: Vec::new(),
            history_detail: None,
            history_pending: false,
            history_failed: false,
            history_return: None,
            retry: None,
            retrying: false,
            ignore_error_after_retry: false,
            open_settings: None,
            state_surface: None,
            timeline: Timeline::default(),
            provider: None,
            command_menu_open: false,
            skin,
            follow_tail: true,
            scroll_anchor: None,
            list,
            expanded_tools: HashSet::new(),
            send_action: None,
            send_command: None,
            request_controls: HashMap::new(),
            request_in_flight: None,
            pinned_request: None,
            request_scroll: ScrollHandle::new(),
            request_focus: None,
        }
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
        if matches!(&envelope.event, ConversationEvent::Error { .. })
            && self.ignore_error_after_retry
        {
            self.ignore_error_after_retry = false;
            return;
        }
        if matches!(&envelope.event, ConversationEvent::Error { .. }) {
            self.state_surface = Some(if self.retrying {
                ConversationStateView::RecoveryFailed
            } else {
                ConversationStateView::NetworkInterrupted
            });
        }
        let old_len = self.timeline.items().len();
        let previous_last = self.timeline.items().last().map(|item| item.id.clone());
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
        let new_len = self.timeline.items().len();
        if new_len != old_len {
            if previous_last
                .as_ref()
                .is_none_or(|id| self.timeline.anchor_after(id) == Some(old_len))
            {
                self.list.splice(old_len..old_len, new_len - old_len);
            } else {
                self.list.reset(new_len);
            }
        }

        if self.follow_tail {
            self.list.scroll_to(ListOffset {
                item_ix: new_len,
                offset_in_item: px(0.),
            });
        } else if let Some(index) = self
            .scroll_anchor
            .as_ref()
            .and_then(|id| self.timeline.anchor_after(id))
        {
            self.list.scroll_to(ListOffset {
                item_ix: index - 1,
                offset_in_item: offset.offset_in_item,
            });
        }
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
        if self.history_open {
            return None;
        }
        match self.engine {
            EngineState::Stopping => self.state_surface,
            EngineState::Starting | EngineState::Recovering | EngineState::Switching => self
                .state_surface
                .or(Some(ConversationStateView::LoadingHistory)),
            EngineState::StopUnconfirmed if self.switch_failed => {
                Some(ConversationStateView::SwitchStopUnconfirmed)
            }
            EngineState::RecoveryFailed if self.switch_failed => {
                Some(ConversationStateView::SwitchRecoveryFailed)
            }
            EngineState::StopUnconfirmed => Some(ConversationStateView::StopUnconfirmed),
            EngineState::RecoveryFailed => Some(ConversationStateView::RecoveryFailed),
            _ => self.state_surface.or_else(|| {
                self.timeline
                    .items()
                    .is_empty()
                    .then_some(ConversationStateView::Empty)
            }),
        }
    }

    pub(super) fn set_engine(&mut self, state: EngineState, cx: &mut Context<Self>) {
        self.engine = state;
        self.show_saved_draft = self.switch_failed
            && matches!(
                state,
                EngineState::StopUnconfirmed | EngineState::RecoveryFailed
            );
        if matches!(state, EngineState::Ready { .. })
            && self.state_surface == Some(ConversationStateView::NetworkInterrupted)
        {
            self.state_surface = None;
        }
        if matches!(state, EngineState::Ready { .. }) {
            if self.retrying {
                self.ignore_error_after_retry = true;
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
                        self.state_surface =
                            Some(if matches!(error, ControllerError::UnsupportedMode(_)) {
                                ConversationStateView::UnsupportedTarget
                            } else if matches!(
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
            | ConversationUpdate::SwitchFinished(_) => {}
            ConversationUpdate::SwitchStarted => {
                self.switch_failed = false;
                self.set_engine(EngineState::Switching, cx);
            }
            ConversationUpdate::SwitchFailed(error) => {
                use matou_native_runtime::conversation::switching::SwitchError;
                let state = match error {
                    SwitchError::StopUnconfirmed => Some(EngineState::StopUnconfirmed),
                    SwitchError::RecoveryFailed { .. } => Some(EngineState::RecoveryFailed),
                    _ => None,
                };
                if let Some(state) = state {
                    self.switch_failed = true;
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
            ConversationUpdate::HistoryBinding(_) | ConversationUpdate::HistoryResult { .. } => {}
            ConversationUpdate::Error { code, message } => {
                if self.ignore_error_after_retry {
                    self.ignore_error_after_retry = false;
                    return cx.notify();
                }
                if self.history_pending {
                    self.history_pending = false;
                    self.history_failed = true;
                } else if !matches!(code.as_str(), "DRAFT_VERSION_MISMATCH" | "STALE_GENERATION") {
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
        self.history_detail = None;
        self.history_pending = self.send_action.as_ref().is_some_and(|send| {
            send(ConversationAction::ReadHistory {
                from,
                through: self.history_tail,
                request: None,
            })
        });
        self.history_failed = !self.history_pending;
    }

    fn close_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.history_open = false;
        self.history_page = None;
        self.history_tail = None;
        self.history_starts.clear();
        self.history_detail = None;
        self.history_pending = false;
        self.history_failed = false;
        if let Some(return_to_terminal) = self.history_return.take() {
            return_to_terminal(window, cx);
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
        let back = button("conversation-history-return", "返回")
            .on_click(cx.listener(|view, _, window, cx| view.close_history(window, cx)));
        let previous = button("conversation-history-previous", "上一页")
            .disabled(self.history_pending || self.history_starts.len() < 2)
            .on_click(cx.listener(|view, _, _, cx| {
                if view.history_starts.len() > 1 {
                    view.history_starts.pop();
                    let from = *view.history_starts.last().unwrap();
                    view.request_history(from);
                    cx.notify();
                }
            }));
        let following = button("conversation-history-next", "下一页")
            .disabled(self.history_pending || next.is_none())
            .on_click(cx.listener(move |view, _, _, cx| {
                if let Some(next) = next {
                    view.history_starts.push(Some(next));
                    view.request_history(Some(next));
                    cx.notify();
                }
            }));
        let earliest = button("conversation-history-start", "从头查看")
            .disabled(self.history_pending)
            .on_click(cx.listener(|view, _, _, cx| {
                let from = Some(HistoryOffset::default());
                view.history_starts.push(from);
                view.request_history(from);
                cx.notify();
            }));
        let rows = self.history_page.as_ref().map(|page| {
            let mut items = page.items.iter().collect::<Vec<_>>();
            if recent {
                items.reverse();
            }
            items
                .into_iter()
                .map(|item| {
                    let label = match item.kind {
                        HistoryItemKind::User => "用户",
                        HistoryItemKind::Assistant => "助手",
                        HistoryItemKind::ToolUse => "工具调用",
                        HistoryItemKind::ToolResult => "工具结果",
                        HistoryItemKind::Approval => "审批",
                        HistoryItemKind::Compaction => "对话已压缩",
                        HistoryItemKind::CompactionSummary => "压缩摘要",
                    };
                    let row = framed_panel(colors)
                        .child(conversation_text(label).text_color(rgba(colors.muted)));
                    let key: SharedString = format!("conversation-history:{}", item.id).into();
                    if let Some(text) = item.payload.as_str() {
                        return if item.kind == HistoryItemKind::Assistant {
                            row.child(
                                TextView::markdown(key, text.to_owned(), window, cx)
                                    .style(conversation_skin::markdown_style(&self.skin, cx))
                                    .w_full()
                                    .min_w_0(),
                            )
                        } else {
                            row.child(conversation_text(text))
                        };
                    }
                    let summary = item.payload["name"]
                        .as_str()
                        .or_else(|| item.payload["content"].as_str())
                        .or_else(|| {
                            let decision = &item.payload["decision"];
                            if decision == "allow" || decision.get("Allow").is_some() {
                                Some("已允许")
                            } else if decision == "deny" || decision.get("Deny").is_some() {
                                Some("已拒绝")
                            } else {
                                None
                            }
                        });
                    let expanded = self.history_detail.as_deref() == Some(item.id.as_str());
                    let item_id = item.id.clone();
                    row.children(summary.map(conversation_text))
                        .child(
                            Button::new(key)
                                .small()
                                .ghost()
                                .child(if expanded {
                                    "收起详情"
                                } else {
                                    "查看详情"
                                })
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.history_detail = if view.history_detail.as_deref()
                                        == Some(item_id.as_str())
                                    {
                                        None
                                    } else {
                                        Some(item_id.clone())
                                    };
                                    cx.notify();
                                })),
                        )
                        .when(expanded, |row| {
                            row.child(conversation_text(
                                &serde_json::to_string_pretty(&item.payload).unwrap_or_default(),
                            ))
                        })
                })
                .collect::<Vec<_>>()
        });
        let history_retry = Button::new(("conversation-history-retry", cx.entity_id()))
            .small()
            .outline()
            .text_color(rgba(colors.text))
            .child(conversation_skin::label("重试", colors.text))
            .on_click(cx.listener(|view, _, _, cx| {
                let from = view.history_starts.last().copied().flatten();
                view.request_history(from);
                cx.notify();
            }));
        let live_blank_session = self.timeline.items().is_empty()
            && matches!(self.engine, EngineState::Ready { .. });
        let content = div()
            .id(("conversation-history-page", cx.entity_id()))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(10.))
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
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(conversation_text("完整历史暂不可回填"))
                        .child(history_retry)
                        .child(
                            Button::new(("conversation-history-return-empty", cx.entity_id()))
                                .small()
                                .outline()
                                .text_color(rgba(colors.text))
                                .child(conversation_skin::label("返回会话界面", colors.text))
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.close_history(window, cx)
                                })),
                        ),
                )
            } else if self.history_pending {
                Some(conversation_text("正在读取会话记录…"))
            } else {
                None
            })
            .children(self.history_page.as_ref().map(|page| {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .when(!page.gaps.is_empty() && !live_blank_session, |panel| {
                        panel.child(
                            conversation_text("完整历史暂不可回填")
                                .text_color(rgba(colors.muted)),
                        )
                    })
                    .when(
                        page.items.is_empty() && (page.gaps.is_empty() || live_blank_session),
                        |panel| panel.child(conversation_text("暂无历史记录")),
                    )
                    .when(
                        page.items.is_empty() && !page.gaps.is_empty() && !live_blank_session,
                        |panel| {
                            panel.child(
                                Button::new((
                                    "conversation-history-return-gap",
                                    cx.entity_id(),
                                ))
                                .small()
                                .outline()
                                .text_color(rgba(colors.text))
                                .child(conversation_skin::label(
                                    "返回会话界面",
                                    colors.text,
                                ))
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.close_history(window, cx)
                                })),
                            )
                        },
                    )
                    .children(rows.into_iter().flatten())
            }));
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgba(colors.background))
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

    fn render_pinned_request(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let current = self.pinned_request.clone()?;
        let colors = self.colors();
        let (panel, _) = conversation_cards::render(self, &current, colors, window, cx)?;
        let current_pending = self.request_is_pending(&current);
        Some(
            div()
                .debug_selector(|| format!("conversation-pinned-{}", current.native_id))
                .px(px(9.))
                .pb(px(7.))
                .flex_none()
                .min_h_0()
                // Keep at least two message lines visible in a short window.
                // The request surface scrolls inside this cap.
                .max_h(relative(0.36))
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    div()
                        .id(("conversation-request-scroll", cx.entity_id()))
                        .track_scroll(&self.request_scroll)
                        .overflow_y_scroll()
                        .min_h_0()
                        .child(panel),
                )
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
            self.scroll_anchor = None;
            self.list.scroll_to(ListOffset {
                item_ix: self.timeline.items().len(),
                offset_in_item: px(0.),
            });
        } else {
            let offset = self.list.logical_scroll_top();
            self.scroll_anchor = self
                .timeline
                .items()
                .get(offset.item_ix)
                .map(|item| item.id.clone());
        }
    }

    fn record_user_scroll(&mut self, cx: &mut Context<Self>) {
        let top = self.list.logical_scroll_top();
        let distance = self.list.max_offset_for_scrollbar().height
            + self.list.scroll_px_offset_for_scrollbar().y;
        self.set_follow_tail(
            top.item_ix == self.timeline.items().len() || distance < TAIL_THRESHOLD,
        );
        cx.notify();
    }

    fn colors(&self) -> SurfaceRolePalette {
        self.skin.surface(SurfaceRole::Document)
    }

    fn render_row(&self, item: &TimelineItem, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let colors = self.colors();
        let row = div()
            .debug_selector(|| format!("conversation-timeline-row-{}", item.sequence))
            .min_w_0()
            .w_full()
            .px(px(12.))
            .py(px(6.));
        if matches!(
            item.kind,
            TimelineKind::Approval { .. } | TimelineKind::Question { .. }
        ) && self.pinned_request.as_ref() == Some(&item.id)
        {
            return row.h(px(0.));
        }
        let item_key = SharedString::from(format!("{:?}:{:?}", cx.entity_id(), item.id));
        match &item.kind {
            TimelineKind::UserText { text } => row.flex().justify_end().child(
                div()
                    .max_w(relative(0.9))
                    .min_w_0()
                    .rounded(px(colors.radius_md))
                    .bg(rgba(colors.accent_soft))
                    .px(px(10.))
                    .py(px(8.))
                    .child(conversation_text(text)),
            ),
            TimelineKind::AssistantText { text, streaming } => row
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgba(colors.muted))
                        .child(if *streaming {
                            "助手 · 正在回复"
                        } else {
                            "助手"
                        }),
                )
                .child(
                    TextView::markdown(item_key, text.clone(), window, cx)
                        .style(conversation_skin::markdown_style(&self.skin, cx))
                        .w_full()
                        .min_w_0(),
                ),
            TimelineKind::Tool {
                name,
                status,
                detail,
                collapsed,
                ..
            } => {
                let expanded = !collapsed || self.expanded_tools.contains(&item.id);
                let id = item.id.clone();
                row.child(
                    framed_panel(colors)
                        .child(
                            div()
                                .flex()
                                .gap(px(6.))
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(conversation_text(name)),
                                )
                                .child(
                                    Button::new(item_key)
                                        .ghost()
                                        .small()
                                        .child(conversation_skin::label(
                                            if expanded { "收起" } else { "详情" },
                                            colors.text,
                                        ))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if !this.expanded_tools.remove(&id) {
                                                this.expanded_tools.insert(id.clone());
                                            }
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgba(colors.muted))
                                .child(tool_status(*status)),
                        )
                        .when(!expanded, |panel| {
                            panel.child(
                                div()
                                    .min_w_0()
                                    .text_size(px(11.))
                                    .text_color(rgba(colors.muted))
                                    .text_ellipsis()
                                    .child(conversation_cards::describe_arguments(&detail.input)),
                            )
                        })
                        .when(expanded, |panel| {
                            panel.child(
                                div()
                                    .max_h(px(180.))
                                    .overflow_y_scrollbar()
                                    .font_family(if cfg!(windows) { "Consolas" } else { "Menlo" })
                                    .text_size(px(11.))
                                    .whitespace_normal()
                                    .children(
                                        conversation_cards::format_tool_details(
                                            &detail.input,
                                            &detail.stream,
                                            detail.output.as_ref(),
                                        )
                                        .lines()
                                        .map(|line| div().child(line.to_owned())),
                                    ),
                            )
                        }),
                )
            }
            TimelineKind::BackgroundTask { task_id, status } => row.child(
                div()
                    .text_size(px(11.))
                    .text_color(rgba(colors.muted))
                    .child(conversation_text(&format!(
                        "后台任务 {task_id} · {}",
                        tool_status(*status)
                    ))),
            ),
            TimelineKind::CompactionBoundary => row.child(
                div()
                    .border_t_1()
                    .border_color(rgba(colors.border))
                    .pt(px(6.))
                    .text_size(px(11.))
                    .text_color(rgba(colors.muted))
                    .child("会话上下文已整理"),
            ),
            TimelineKind::Approval { state, .. } | TimelineKind::Question { state, .. } => {
                let id = item.id.clone();
                let title = if matches!(item.kind, TimelineKind::Approval { .. }) {
                    "审批"
                } else {
                    "问题"
                };
                row.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(11.))
                                .text_color(rgba(colors.muted))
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
                                .child(conversation_skin::label("打开", colors.text))
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.open_request(id.clone(), cx)
                                })),
                        ),
                )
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

    fn render_fixture_commands(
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
        if self.history_open && self.send_action.is_some() {
            return self.render_history(colors, window, cx);
        }
        let view = cx.weak_entity();
        let request = self.render_pinned_request(window, cx);
        let state = self
            .displayed_state()
            .map(|state| conversation_states::render(state, colors, self, cx));
        div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .text_color(rgba(colors.text))
            .bg(rgba(colors.background))
            .text_size(px(13.))
            .line_height(px(20.))
            .children(state)
            .when(self.send_action.is_some(), |panel| {
                let row = div()
                    .flex()
                    .justify_between()
                    .items_start()
                    .gap(px(6.))
                    .px(px(10.))
                    .h(px(38.))
                    .flex_none()
                    .items_center()
                    .bg(rgba(colors.background))
                    .border_b_1()
                    .border_color(rgba(colors.border));
                #[cfg(feature = "conversation-fake")]
                let row = row.children(self.render_fixture_commands(colors, cx));
                let history = Button::new(("conversation-history-open", cx.entity_id()))
                    .small()
                    .outline()
                    .text_color(rgba(colors.text))
                    .child(conversation_skin::label("会话历史", colors.text))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.history_open = true;
                        cx.notify();
                    }));
                panel.child(row.child(div().ml_auto().child(history)))
            })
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
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.history_open = false;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .size_full()
                    .min_h_0()
                    .min_w_0()
                    .child(
                        list(self.list.clone(), move |index, window, cx| {
                            view.update(cx, |view, cx| {
                                conversation_skin::mount(&view.skin, cx);
                                view.timeline
                                    .items()
                                    .get(index)
                                    .map(|item| {
                                        view.render_row(item, window, cx).into_any_element()
                                    })
                                    .unwrap_or_else(|| div().into_any_element())
                            })
                            .unwrap_or_else(|_| div().into_any_element())
                        })
                        .flex_1()
                        .size_full()
                        .min_h_0(),
                    )
                    .child(
                        Scrollbar::vertical(&self.list)
                            .id(("conversation-list-scrollbar", cx.entity_id()))
                            .scrollbar_show(ScrollbarShow::Always),
                    ),
            )
            .children(request)
            .child(conversation_input::render(self, colors, cx))
    }
}

pub(super) fn framed_panel(colors: SurfaceRolePalette) -> Div {
    div()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(6.))
        .p(px(9.))
        .rounded(px(colors.radius_md))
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
                assert!(!view.show_saved_draft);
                assert_eq!(view.input.state, conversation_input::InputState::Idle);
            }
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
            let row = view.timeline().anchor_after(&anchor).unwrap() - 1;
            let bounds = view.list.bounds_for_item(row).unwrap();
            assert!(
                bounds.size.height > px(42.),
                "wrapped message should span more than one line"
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
                request: None,
            }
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

        host.update(&mut cx, |view, window, cx| view.close_history(window, cx))
            .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        host.update(&mut cx, |view, _, _| {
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
                view.list.logical_scroll_top().item_ix,
                view.timeline.items().len()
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
            assert_eq!(view.list.logical_scroll_top().item_ix, view.timeline.items().len());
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
        assert!(!anchor.native_id.is_empty());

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
