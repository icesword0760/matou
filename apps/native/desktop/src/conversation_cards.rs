use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Sizable, Icon, IconName,
    button::{Button, ButtonCustomVariant, ButtonVariants},
    scroll::{Scrollbar, ScrollbarShow},
};
use matou_native_core::sessions::InterfaceLocale;
use matou_native_runtime::conversation::{
    history::{AnsweredQuestion, HistoryRow},
    ApprovalDecision, ApprovalOption, ApprovalOptionKind, EventMeta, Question, QuestionAnswer,
    RequestKind, RequestState, TimelineItemId, TimelineKind, TimelineRequest, WorkerCommand,
};
use serde_json::Value;

use crate::{
    conversation_skin,
    conversation_style::ConversationStyle,
    conversation_view::{ConversationView, RequestSpace, conversation_text},
    rename_input::RenameInput,
};

const CLICK_GUARD: Duration = Duration::from_millis(500);

struct ApprovalCard<'a> {
    request_id: &'a str,
    meta: &'a EventMeta,
    tool: &'a str,
    input: &'a Value,
    options: &'a [ApprovalOption],
    state: RequestState,
    submitting_since: Option<Instant>,
}

pub(super) struct QuestionReply {
    pub pairs: Vec<AnsweredQuestion>,
    pub timestamp_ms: Option<u64>,
}

impl QuestionReply {
    pub(super) fn from_history(row: &HistoryRow) -> Option<Self> {
        let pairs: Vec<AnsweredQuestion> =
            serde_json::from_value(row.payload.get("questionReply")?.clone()).ok()?;
        (!pairs.is_empty()).then_some(Self { pairs, timestamp_ms: row.timestamp_ms })
    }

    pub(super) fn text(&self, locale: InterfaceLocale) -> String {
        self.pairs.iter().map(|line| {
            let header = line.header.as_ref().map_or(String::new(), |label| format!("{label}\n"));
            let answer = line.answer.as_deref().unwrap_or(locale.text("已跳过", "Skipped"));
            format!("{header}{}\n{answer}", line.prompt)
        })
            .collect::<Vec<_>>().join("\n\n")
    }

    pub(super) fn clipboard_text(&self, locale: InterfaceLocale) -> String {
        self.pairs.iter().map(|line| {
            let header = line.header.as_ref().map_or(String::new(), |label| format!("{label} — "));
            let answer = line.answer.as_ref().map_or_else(
                || locale.text("已跳过", "Skipped").to_owned(),
                |answer| format!("{}{answer}", locale.text("回答：", "Answer: ")),
            );
            format!("{header}{}\n{answer}", line.prompt)
        }).collect::<Vec<_>>().join("\n\n")
    }

    fn new(questions: &[Question], answers: &[QuestionAnswer]) -> Option<Self> {
        let pairs = AnsweredQuestion::from_response(questions, answers)?;
        let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default().as_millis() as u64;
        Some(Self { pairs, timestamp_ms: Some(millis) })
    }
}

#[derive(Default)]
pub(super) struct RequestControls {
    blocked_skip: bool,
    focus_choice: Option<usize>,
    page: usize,
    minimized: bool,
    expanded: bool,
    expanded_description: Option<usize>,
    pub(super) reply: Option<QuestionReply>,
    answers: HashMap<String, Vec<String>>,
    free_text: HashMap<String, Entity<RenameInput>>,
    editor: Option<Entity<RenameInput>>,
    edit_focus: Option<FocusHandle>,
    last_submit: Option<Instant>,
    submitting_since: Option<Instant>,
    error: Option<String>,
    submitted_decision: Option<ApprovalOptionKind>,
}

impl RequestControls {
    pub(super) fn new(
        request_id: &TimelineItemId,
        request: &TimelineRequest,
        skin: &crate::skin_engine::ResolvedSkin,
        cx: &mut Context<ConversationView>,
    ) -> Self {
        let mut controls = Self::default();
        if let RequestKind::Question { questions } = &request.kind {
            for question in questions.iter().filter(|question| question.allow_free_text) {
                let editor = cx.new(|cx| {
                    let focus = cx.focus_handle().tab_stop(true);
                    let mut editor = RenameInput::instructions(String::new(), focus, cx);
                    editor.set_inline_document_layout(px(0.));
                    editor.set_document_typography(px(14.), px(24.));
                    editor.set_composer_skin(skin);
                    editor
                });
                let request_id = request_id.clone();
                let key = question.id.clone();
                let single = !question.multiple;
                cx.observe(&editor, move |view, editor, cx| {
                    // A typed answer replaces a radio choice only after the IME commits.
                    let field = editor.read(cx);
                    if single && !field.composing() && !field.text.trim().is_empty()
                        && let Some(controls) = view.request_controls.get_mut(&request_id)
                    {
                        controls.answers.remove(&key);
                    }
                    cx.notify();
                }).detach();
                controls.free_text.insert(question.id.clone(), editor);
            }
        }
        controls
    }

    pub(super) fn set_skin(&self, skin: &crate::skin_engine::ResolvedSkin, cx: &mut App) {
        for editor in self.free_text.values() {
            editor.update(cx, |editor, cx| {
                editor.set_composer_skin(skin);
                cx.notify();
            });
        }
        if let Some(editor) = &self.editor {
            editor.update(cx, |editor, cx| {
                editor.set_popover_skin(skin);
                cx.notify();
            });
        }
    }

    pub(super) fn finish(&mut self, error: Option<String>) {
        self.submitting_since = None;
        if error.is_some() {
            self.reply = None;
            self.submitted_decision = None;
        }
        self.error = error;
    }

    fn can_submit(&self, now: Instant) -> bool {
        self.submitting_since.is_none()
            && self
                .last_submit
                .is_none_or(|at| now.saturating_duration_since(at) >= CLICK_GUARD)
    }

    fn begin_submission(&mut self, now: Instant) {
        self.last_submit = Some(now);
        self.submitting_since = Some(now);
        self.error = None;
    }
}

#[derive(Clone)]
pub(super) enum RequestAction {
    Option(String),
    Edit,
    Select { question: String, option: String },
    Page(usize),
    Skip,
    ToggleCard,
    TogglePrompt,
    ToggleDescription { page: usize, index: usize },
    Answer,
    CancelQuestion,
}

fn localized_approval_label(option: &ApprovalOption, locale: InterfaceLocale) -> String {
    match option.label.trim().to_ascii_lowercase().as_str() {
        "允许一次" | "allow" | "allow once" => locale.text("允许一次", "Allow once"),
        "本次会话内允许" | "本会话允许" | "allow for this session" =>
            locale.text("本次会话内允许", "Allow for this session"),
        "deny" | "reject" | "拒绝" => locale.text("拒绝", "Deny"),
        "cancel" | "cancel the turn" | "拒绝并结束回合" => locale.text("拒绝并结束回合", "Deny and end turn"),
        "取消" => locale.text("取消", "Cancel"),
        "本会话自动接受编辑" => locale.text("本会话自动接受编辑", "Allow edits this session"),
        "为此资源保存允许规则" => locale.text("为此资源保存允许规则", "Save allow rule"),
        "允许并添加目录" => locale.text("允许并添加目录", "Allow and add folder"),
        "始终允许" | "always allow" | "allow always" => locale.text("始终允许", "Always allow"),
        _ => &option.label,
    }.to_owned()
}

impl ApprovalCard<'_> {
    fn command(&self, option: &str, updated_input: Option<Value>) -> Option<WorkerCommand> {
        if self.state != RequestState::Pending || self.submitting_since.is_some() {
            return None;
        }
        let choice = self.options.iter().find(|choice| choice.id == option)?;
        let decision = match choice.kind {
            ApprovalOptionKind::Allow => ApprovalDecision::Allow {
                option_id: choice.id.clone(),
                updated_input,
            },
            ApprovalOptionKind::Deny => ApprovalDecision::Deny {
                option_id: Some(choice.id.clone()),
                message: None,
            },
            ApprovalOptionKind::Cancel => ApprovalDecision::Cancel,
        };
        Some(WorkerCommand::AnswerApproval {
            meta: self.meta.clone(),
            request_id: self.request_id.to_owned(),
            decision,
        })
    }
}

impl RequestControls {
    fn response(&self, questions: &[Question], cx: &App) -> Option<Vec<QuestionAnswer>> {
        questions
            .iter()
            .map(|question| {
                let free_text = self
                    .free_text
                    .get(&question.id)
                    .map(|editor| editor.read(cx).text.trim())
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned);
                let selected_option_ids = if !question.multiple && free_text.is_some() {
                    Vec::new()
                } else {
                    self.answers.get(&question.id).cloned().unwrap_or_default()
                };
                (!question.required || !selected_option_ids.is_empty() || free_text.is_some()).then(
                    || QuestionAnswer {
                        question_id: question.id.clone(),
                        selected_option_ids,
                        free_text,
                    },
                )
            })
            .collect()
    }

    fn answered(&self, question: &Question, cx: &App) -> bool {
        self.answers
            .get(&question.id)
            .is_some_and(|options| !options.is_empty())
            || self
                .free_text
                .get(&question.id)
                .is_some_and(|editor| !editor.read(cx).text.trim().is_empty())
    }
}

fn update_selection(answers: &mut HashMap<String, Vec<String>>, question: &Question, option: &str) {
    let selected = answers.entry(question.id.clone()).or_default();
    if question.multiple && let Some(index) = selected.iter().position(|value| value == option) {
        selected.remove(index);
    } else {
        if !question.multiple {
            selected.clear();
        }
        selected.push(option.to_owned());
    }
}

fn activation_key(key: &str) -> bool {
    matches!(key, "enter" | "space")
}

fn safe_focus_suffix(kind: &RequestKind) -> Option<String> {
    match kind {
        RequestKind::Approval { options, .. } => options
            .iter()
            .enumerate()
            .find(|(_, option)| option.kind != ApprovalOptionKind::Allow)
            .or_else(|| options.iter().enumerate().next())
            .map(|(index, _)| format!("option-{index}")),
        RequestKind::Question { .. } => None,
    }
}

pub(super) fn request_state(kind: &TimelineKind) -> Option<RequestState> {
    match kind {
        TimelineKind::Approval { state, .. } | TimelineKind::Question { state, .. } => Some(*state),
        _ => None,
    }
}

fn request_status(state: RequestState, locale: InterfaceLocale) -> &'static str {
    match state {
        RequestState::Pending => locale.text("等待处理", "Pending"),
        RequestState::Responding => locale.text("正在提交", "Submitting"),
        RequestState::Acknowledged => locale.text("已收到答复", "Reply received"),
        RequestState::Cancelled => locale.text("已取消，本次请求已结束", "Request cancelled"),
        RequestState::Expired => locale.text("请求已失效。会话已结束或等待超时。", "Request expired. The session ended or timed out."),
        RequestState::DeliveryUnknown => locale.text(
            "答复送达未确认。请查看后续会话进展。",
            "Delivery of your reply is unconfirmed. Check the conversation for updates.",
        ),
    }
}

fn approval_result(
    state: RequestState,
    decision: Option<ApprovalOptionKind>,
    locale: InterfaceLocale,
) -> Option<&'static str> {
    Some(match state {
        RequestState::Acknowledged => match decision {
            Some(ApprovalOptionKind::Allow) => locale.text("已允许", "Allowed"),
            Some(ApprovalOptionKind::Deny) => locale.text("已拒绝", "Denied"),
            Some(ApprovalOptionKind::Cancel) => locale.text("已取消", "Cancelled"),
            None => locale.text("已回答", "Answered"),
        },
        RequestState::Cancelled => locale.text("已取消", "Cancelled"),
        RequestState::Expired => locale.text("请求已失效", "Expired"),
        RequestState::Pending | RequestState::Responding | RequestState::DeliveryUnknown => return None,
    })
}

pub(super) fn act(
    view: &mut ConversationView,
    id: &TimelineItemId,
    action: RequestAction,
    window: &mut Window,
    cx: &mut Context<ConversationView>,
) {
    let Some(item) = view.timeline.item(id) else {
        return;
    };
    if request_state(&item.kind) != Some(RequestState::Pending) || view.request_in_flight.is_some()
    {
        return;
    }
    let Some(request) = view.timeline.request(id) else {
        return;
    };
    let Some(controls) = view.request_controls.get_mut(id) else {
        return;
    };

    if controls.free_text.values().any(|editor| editor.read(cx).composing()) {
        return;
    }
    let now = Instant::now();
    let submitted_decision = match (&request.kind, &action) {
        (RequestKind::Approval { options, .. }, RequestAction::Option(id)) => {
            options.iter().find(|choice| choice.id == *id).map(|choice| choice.kind)
        }
        _ => None,
    };
    let command = match (&request.kind, action) {
        (RequestKind::Approval { input, .. }, RequestAction::Edit)
            if request.supports_updated_input =>
        {
            let focus = cx.focus_handle().tab_stop(true);
            let text = serde_json::to_string_pretty(input).unwrap_or_else(|_| input.to_string());
            let editor = cx.new(|cx| {
                let mut editor = RenameInput::instructions(text, focus.clone(), cx);
                editor.set_inline_document_layout(px(6.));
                editor.set_popover_skin(&view.skin);
                editor
            });
            controls.edit_focus = window.focused(cx);
            controls.editor = Some(editor);
            controls.error = None;
            window.defer(cx, move |window, _| window.focus(&focus));
            cx.notify();
            return;
        }
        (
            RequestKind::Approval {
                tool,
                input,
                options,
            },
            RequestAction::Option(option),
        ) => {
            if !controls.can_submit(now) {
                return;
            }
            let card = ApprovalCard {
                request_id: &id.native_id,
                meta: &request.meta,
                tool,
                input,
                options,
                state: RequestState::Pending,
                submitting_since: controls.submitting_since,
            };
            let updated = if options
                .iter()
                .any(|choice| choice.id == option && choice.kind == ApprovalOptionKind::Allow)
                && let Some(editor) = &controls.editor
            {
                match serde_json::from_str(&editor.read(cx).text) {
                    Ok(value) => Some(value),
                    Err(_) => {
                        controls.error = Some(view.strip_locale.text("参数格式有误，请输入有效的 JSON。", "Enter valid JSON for the arguments.").into());
                        cx.notify();
                        return;
                    }
                }
            } else {
                None
            };
            card.command(&option, updated)
        }
        (RequestKind::Question { questions }, action @ (RequestAction::Page(_) | RequestAction::Skip
            | RequestAction::ToggleCard | RequestAction::TogglePrompt)) => {
            let Some(question) = questions.get(controls.page) else { return };
            match action {
                RequestAction::Skip if question.required && !controls.answered(question, cx) => {
                    controls.blocked_skip = true;
                }
                RequestAction::ToggleCard => controls.minimized = !controls.minimized,
                RequestAction::TogglePrompt => controls.expanded = !controls.expanded,
                _ => {
                    let page = if let RequestAction::Page(page) = action {
                        page
                    } else {
                        if !question.required {
                            controls.answers.remove(&question.id);
                            if let Some(editor) = controls.free_text.get(&question.id) {
                                editor.update(cx, |editor, cx| editor.clear(cx));
                            }
                        }
                        (controls.page + 1).min(questions.len() - 1)
                    };
                    if page >= questions.len() { return }
                    controls.blocked_skip = false;
                    controls.page = page;
                    controls.expanded = false;
                    controls.expanded_description = None;
                }
            }
            view.request_scroll.set_offset(point(px(0.), px(0.)));
            view.request_focus = Some(id.clone());
            cx.notify();
            return;
        }
        (RequestKind::Question { questions }, RequestAction::ToggleDescription { page, index }) => {
            if page == controls.page
                && questions.get(page).and_then(|q| q.options.get(index))
                    .is_some_and(|o| o.description.is_some())
            {
                controls.expanded_description = (controls.expanded_description != Some(index)).then_some(index);
                cx.notify();
            }
            return;
        }
        (RequestKind::Question { questions }, RequestAction::Select { question, option }) => {
            if let Some(question) = questions.get(controls.page)
                .filter(|item| item.id == question && item.options.iter().any(|o| o.id == option))
            {
                update_selection(&mut controls.answers, question, &option);
                if !question.multiple {
                    if let Some(editor) = controls.free_text.get(&question.id)
                        && !editor.read(cx).text.is_empty()
                    {
                        editor.update(cx, |editor, cx| editor.clear(cx));
                    }
                    let next = controls.page + 1;
                    if next < questions.len() {
                        act(view, id, RequestAction::Page(next), window, cx);
                        return;
                    }
                }
            }
            cx.notify();
            return;
        }
        (RequestKind::Question { questions }, RequestAction::Answer) => {
            if !controls.can_submit(now) {
                return;
            }
            if let Some(missing) = questions.iter().position(|q| q.required && !controls.answered(q, cx)) {
                controls.page = missing;
                controls.blocked_skip = true;
                controls.expanded = false;
                controls.expanded_description = None;
                view.request_scroll.set_offset(point(px(0.), px(0.)));
                view.request_focus = Some(id.clone());
                cx.notify();
                return;
            }
            controls.response(questions, cx).map(|answers| WorkerCommand::AnswerQuestion {
                meta: request.meta.clone(),
                request_id: id.native_id.clone(),
                answers,
            })
        }
        (RequestKind::Question { .. }, RequestAction::CancelQuestion)
            if request.cancel_supported && controls.can_submit(now) =>
        {
            Some(WorkerCommand::CancelQuestion {
                meta: request.meta.clone(),
                request_id: id.native_id.clone(),
            })
        }
        _ => None,
    };
    if let Some(command) = command {
        if view.input.awaiting_receipt() {
            return;
        }
        let reply = match (&request.kind, &command) {
            (RequestKind::Question { questions }, WorkerCommand::AnswerQuestion { answers, .. }) =>
                QuestionReply::new(questions, answers),
            _ => None,
        };
        if view.send_command.as_ref().is_some_and(|send| send(command)) {
            if matches!(request.kind, RequestKind::Question { .. }) {
                // Keep focus in this seat while waiting for the normal draft to return.
                window.focus(&view.input.focus);
            }
            controls.reply = reply;
            controls.submitted_decision = submitted_decision;
            controls.begin_submission(now);
            view.request_in_flight = Some(id.clone());
        } else {
            controls.submitted_decision = None;
            controls.error = Some(view.strip_locale.text("会话已断开。请检查会话状态后再试。", "Session disconnected. Check its status and try again.").into());
        }
        cx.notify();
    }
}

fn question_marker(style: &ConversationStyle, multiple: bool, selected: bool, number: Option<usize>) -> Div {
    let mark = div().flex_none().size(px(20.)).mt(px(2.))
        .flex().items_center().justify_center().rounded(px(4.));
    if multiple {
        mark.child(div().size(px(16.)).flex().items_center().justify_center().rounded(px(4.))
            .border_1().border_color(rgba(style.border_l3))
            .when(selected, |square| square.bg(rgba(style.text))
                .child(Icon::new(IconName::Check).size(px(13.)).text_color(rgba(style.input_bg)))))
    } else {
        mark.bg(rgba(if selected { style.text } else { style.question_badge }))
            .text_color(rgba(if selected { style.input_bg } else { style.secondary }))
            .text_size(px(12.)).line_height(px(16.))
            .when_some(number, |badge, n| badge.child(n.to_string()))
            .when(number.is_none(), |badge| badge.child(
                svg().path("icons/pencil.svg").size(px(13.)).text_color(rgba(style.secondary))))
    }
}

// Only a focused option accepts shortcuts. The answer editor keeps its
// digits, cursor movement and IME events. Choosing never submits a form.
fn choice_key(
    view: &mut ConversationView,
    id: &TimelineItemId,
    choice: &str,
    first_row: usize,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<ConversationView>,
) {
    let modifiers = event.keystroke.modifiers;
    if modifiers.shift || modifiers.control || modifiers.alt || modifiers.platform { return; }
    let Some(request) = view.timeline.request(id) else { return };
    let RequestKind::Question { questions } = &request.kind else { return };
    let Some(controls) = view.request_controls.get_mut(id) else { return };
    let Some(question) = questions.get(controls.page) else { return };
    let Some(index) = question.options.iter().position(|o| o.id == choice) else { return };
    let key = event.keystroke.key.as_str();
    let target = match key {
        "up" => index.saturating_sub(1),
        "down" => (index + 1).min(question.options.len() - 1),
        digit if !question.multiple && matches!(digit.as_bytes(), [b'1'..=b'9']) =>
            usize::from(digit.as_bytes()[0] - b'1'),
        _ => return,
    };
    let Some(option) = question.options.get(target) else { return };
    cx.stop_propagation();
    if event.is_held { return; }
    let select = !matches!(key, "up" | "down");
    if !select || controls.page + 1 == questions.len() {
        controls.focus_choice = Some(target);
        view.request_scroll.scroll_to_item(first_row + target);
        cx.notify();
    }
    if select {
        let command = RequestAction::Select { question: question.id.clone(), option: option.id.clone() };
        act(view, id, command, window, cx);
    }
}

pub(super) fn render_question(
    view: &mut ConversationView,
    id: &TimelineItemId,
    window: &mut Window,
    cx: &mut Context<ConversationView>,
) -> Option<Stateful<Div>> {
    let locale = view.strip_locale;
    let width = view.request_panel_width();
    let short = view.request_space(window).scroll_card();
    let request = view.timeline.request(id)?;
    let RequestKind::Question { questions } = &request.kind else { return None };
    let controls = view.request_controls.get_mut(id)?;
    let page = controls.page;
    let question = questions.get(page)?;
    let style = ConversationStyle::resolve(&view.skin);
    let enabled = view.request_in_flight.is_none() && !view.input.awaiting_receipt()
        && matches!(view.timeline.item(id)?.kind, TimelineKind::Question { state: RequestState::Pending, .. });
    let key = format!("{:?}:{id:?}", cx.entity_id());
    let narrow = if width > 0. { width <= 720. } else { window.viewport_size().width <= px(720.) };
    let text_system = window.text_system().clone();
    let font = window.text_style().font();
    let chevron = |expanded| {
        Icon::new(IconName::ChevronDown).size(px(14.)).text_color(rgba(style.secondary))
            .rotate(radians(if expanded { std::f32::consts::PI } else { 0. }))
    };
    let minimized = controls.minimized;
    let focus_requested = view.request_focus.as_ref() == Some(id);
    if focus_requested {
        view.request_focus = None;
    }
    if controls.blocked_skip && controls.answered(question, cx) {
        controls.blocked_skip = false;
    }
    let focus_choice = controls.focus_choice.take().or_else(|| focus_requested.then_some(0));
    let first_row = usize::from(!short || controls.expanded);
    let last = page + 1 == questions.len();
    let answered = controls.answered(question, cx);
    let progress = if last { RequestAction::Answer } else { RequestAction::Page(page + 1) };
    let can_progress = enabled && (answered || (!question.required && last));
    let editor = controls.free_text.get(&question.id);
    let frozen = editor.filter(|_| !enabled).map(|e| e.read(cx).text.clone());
    let mut action = |suffix: &str, command: RequestAction, available: bool| {
        let name: SharedString = format!("{key}:{suffix}").into();
        let target = id.clone();
        let key_target = id.clone();
        let key_command = command.clone();
        let button = div().id(name.clone()).debug_selector(|| format!("conversation-request-{suffix}"))
            .flex().items_center().justify_center().rounded(px(8.))
            .text_size(px(13.)).line_height(px(20.));
        if !available {
            return button.opacity(0.42);
        }
        let focus = window.use_keyed_state(name, cx, |_, cx| cx.focus_handle().tab_stop(true))
            .read(cx).clone();
        if (focus_requested && minimized && suffix == "minimize")
            || (!minimized && focus_choice.is_some_and(|i| suffix == format!("question-{page}-{i}"))) {
            window.focus(&focus);
        }
        // An opaque shadow behind a transparent row paints over the whole row.
        // Reserve the ring even when focus moves, so labels and hit targets stay put.
        button.track_focus(&focus).cursor_pointer()
            .border_1().border_color(rgba(0))
            .hover(|s| s.bg(rgba(if suffix == "answer" { style.secondary } else { style.question_hover })))
            .focus(|s| s.border_color(rgba(style.secondary)))
            .on_key_down(cx.listener(move |view, e: &KeyDownEvent, window, cx| {
                if activation_key(&e.keystroke.key) {
                    cx.stop_propagation();
                    if !e.is_held {
                        act(view, &key_target, key_command.clone(), window, cx);
                    }
                } else if let RequestAction::Select { option, .. } = &key_command {
                    choice_key(view, &key_target, option, first_row, e, window, cx);
                }
            }))
            // Keyboard activation is handled on key-down. GPUI also synthesizes a
            // click on key-up, by which time the next page may have taken focus.
            .on_click(cx.listener(move |view, click: &ClickEvent, window, cx| {
                if matches!(click, ClickEvent::Mouse(_)) {
                    act(view, &target, command.clone(), window, cx);
                }
            }))
    };
    // Keep controls fixed and allow the prompt and answers to scroll as one.
    // At the smallest detached size, put the prompt in the header itself.
    let compact_header = short || minimized;
    let header = div().debug_selector(|| "conversation-question-header".into())
        .flex_none().flex().items_start().gap(px(4.))
        .pt(px(if short { 6. } else if narrow { 10. } else { 20. }))
        .pl(px(if narrow { 18. } else { 24. })).pr(px(if narrow { 12. } else { 16. }))
        .child(div().flex_1().min_w_0()
            .when(!short && !minimized, |block| block.when_some(question.distinct_header(), |block, label| {
                block.child(div().debug_selector(|| "conversation-question-category".into())
                    .truncate().text_size(px(11.)).line_height(px(16.))
                    .text_color(rgba(style.tertiary)).child(label.replace(['\n', '\r'], " ")))
            }))
            .when(compact_header, |block| block.child(
                action("prompt", RequestAction::TogglePrompt, enabled && !minimized)
                    .w_full().h(px(24.)).opacity(1.).justify_start()
                    .text_size(px(15.)).line_height(px(21.)).font_weight(FontWeight::MEDIUM)
                    .child(div().flex_1().min_w_0().truncate().child(question.prompt.replace('\n', " ")))
                    .when(!minimized, |row| row.child(chevron(controls.expanded)))
            )))
        .child(action("minimize", RequestAction::ToggleCard, enabled)
            .size(px(24.)).rounded_full()
            // On short cards the neighboring chevron already opens the prompt.
            .child(if short && !minimized {
                svg().path("icons/window-minimize.svg").size(px(13.)).text_color(rgba(style.secondary)).into_any_element()
            } else {
                chevron(minimized).into_any_element()
            })
            .tooltip(move |w,cx| gpui_component::tooltip::Tooltip::new(if minimized {
                locale.text("展开问题卡片", "Expand questions")
            } else {
                locale.text("收起问题卡片", "Minimize questions")
            }).build(w,cx)))
        .when(request.cancel_supported, |row| row.child(
            action("close", RequestAction::CancelQuestion, enabled)
                .size(px(24.)).rounded_full()
                .tooltip(move |w,cx| gpui_component::tooltip::Tooltip::new(
                    locale.text("放弃整组问题", "Dismiss all questions")).build(w,cx))
                .child(svg().path("icons/window-close.svg").size(px(15.)).text_color(rgba(style.tertiary)))
        ));
    let card = div().id(SharedString::from(key.clone())).track_focus(&view.input.focus)
        .debug_selector(|| "conversation-question-card".into())
        .w_full().max_w(px(style.content_width)).min_w_0().min_h_0()
        .flex().flex_col().overflow_hidden().pb(px(if short { 6. } else { 10. }))
        .rounded(px(crate::conversation_style::RADIUS_XL))
        .bg(rgba(style.input_bg)).shadow(style.question_shadow(view.skin.settings_is_dark())).text_color(rgba(style.text))
        .child(header);
    if minimized {
        return Some(card.pb(px(14.)));
    }
    let mut body = div().id(SharedString::from(format!("{key}:scroll")))
        .debug_selector(|| "conversation-request-body".into())
        .min_h_0().track_scroll(&view.request_scroll).overflow_y_scroll();
    let run = |text: &str, weight: FontWeight| TextRun {
        len: text.len(), font: Font { weight, ..font.clone() }, color: rgba(style.text).into(),
        background_color: None, underline: None, strikethrough: None,
    };
    // Shape the full string and clip only its viewport. A clamped layout in
    // the text cache would also truncate the expanded copy at the same width.
    let exceeds_two_lines = |text: &str, size, weight, available: f32| {
        text_system.shape_text(text.to_owned().into(), px(size), &[run(text, weight)],
            Some(px(available.max(48.))), None)
            .map_or(true, |lines| lines.iter().fold(px(0.), |h, l| h + l.size(px(20.)).height) > px(40.))
    };
    if !short || controls.expanded {
        let size = if narrow { 15. } else { 16. };
        let overflow = !short && exceeds_two_lines(&question.prompt, size, FontWeight::MEDIUM, width - 48.);
        body = body.child(div().debug_selector(|| format!("conversation-question-prompt-{page}"))
            .px(px(24.)).pt(px(5.)).flex().items_start()
            .child(conversation_text(&question.prompt).flex_1().whitespace_normal()
                .font_weight(FontWeight::MEDIUM).text_size(px(size)).line_height(px(size + 6.))
                .when(overflow && !controls.expanded, |copy| copy.max_h(px((size + 6.) * 2.))))
            .when(overflow, |row| row.child(action("prompt", RequestAction::TogglePrompt, enabled)
                .size(px(24.)).flex_none().child(chevron(controls.expanded)))));
    }
    // Direct children allow the scroll handle to reveal only the focused row.
    let option_row = |index| div().flex().w_full().flex_none().items_start()
        .px(px(if narrow { 8. } else { 12. }))
        .pt(px(if index != 0 { 1. } else if short { 2. } else { 12. }));
    let available = width - if narrow { 58. } else { 74. };
    for (index, option) in question.options.iter().enumerate() {
        let selected = controls.answers.get(&question.id).is_some_and(|ids| ids.contains(&option.id));
        let mut copy = div().flex_1().min_w_0().flex().items_start()
            .child(conversation_text(&option.label).font_weight(FontWeight::MEDIUM));
        let mut overflow = false;
        let expanded = controls.expanded_description == Some(index);
        if let Some(text) = option.description.as_deref().filter(|s| !s.trim().is_empty()) {
            let measure = |text: &str, size, weight| f32::from(text_system
                .shape_line(text.to_owned().into(), px(size), &[run(text, weight)], None).width);
            let inline = !text.contains('\n') && !option.label.contains('\n')
                && measure(&option.label, 14., FontWeight::MEDIUM) + 6.
                    + measure(text, 13., FontWeight::NORMAL) <= available;
            overflow = !inline && exceeds_two_lines(text, 13., FontWeight::NORMAL, available);
            copy = copy.when(inline, |line| line.gap(px(6.)))
                .when(!inline, |block| block.flex_col())
                .child(conversation_text(text)
                    .debug_selector(|| format!("question-description-{page}-{index}"))
                    .text_size(px(13.)).line_height(px(if inline { 24. } else { 22. }))
                    .font_weight(FontWeight::NORMAL).text_color(rgba(style.tertiary)).whitespace_normal()
                    .when(overflow && !expanded, |text| text.max_h(px(44.))));
        }
        let choice = action(&format!("question-{page}-{index}"),
            RequestAction::Select { question: question.id.clone(), option: option.id.clone() }, enabled)
            .flex_1().min_w_0().rounded(px(12.)).min_h(px(42.)).py(px(9.))
            .pl(px(if narrow { 7. } else { 9. })).pr(px(if narrow { 7. } else { 13. }))
            .justify_start().items_start().gap(px(8.)).text_size(px(14.)).line_height(px(24.))
            .when(selected && !question.multiple, |row| row.bg(rgba(style.question_hover)))
            .child(question_marker(&style, question.multiple, selected, Some(index + 1))).child(copy);
        body = body.child(option_row(index)
            .child(choice)
            .when(overflow, |row| row.child(
                action(&format!("description-{page}-{index}"), RequestAction::ToggleDescription { page, index }, enabled)
                    .mt(px(8.)).flex_none().size(px(24.)).child(chevron(expanded))
            )));
    }
    let feedback = if let Some(error) = &controls.error {
        Some(error.clone())
    } else if controls.submitting_since.is_some() {
        Some(locale.text("正在提交…", "Submitting…").into())
    } else {
        controls.blocked_skip.then(|| locale.text("请先完成这道问题。", "Answer this question first.").into())
    };
    let tight = width < 295. || short;
    let button_h = px(if tight { 32. } else { 36. });
    let footer = div().debug_selector(|| "conversation-request-actions".into())
        .flex_none().flex().flex_col().px(px(if tight { 6. } else { 10. }))
        .pt(px(if short { 4. } else { 12. })).gap(px(3.))
        .when_some(feedback, |footer, text| footer.child(
            div().debug_selector(|| "conversation-question-feedback".into())
                .text_size(px(11.)).line_height(px(16.)).text_color(rgba(style.secondary))
                .child(text)))
        .child(div().flex().items_center().gap(px(if tight { 4. } else { 12. }))
            .child(div().flex_1().min_w_0().flex().items_center().gap(px(if tight { 1. } else { 6. }))
                .text_size(px(if tight { 12. } else { 14. })).font_weight(FontWeight::MEDIUM)
                .text_color(rgba(style.secondary))
                .when(questions.len() > 1, |pager| pager
                    .child(action("prev", RequestAction::Page(page.saturating_sub(1)), enabled && page > 0)
                        .size(px(24.)).rounded_full().child(Icon::new(IconName::ChevronRight)
                            .size(px(12.)).rotate(radians(std::f32::consts::PI)))
                        .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(
                            locale.text("上一题", "Previous question")).build(w, cx)))
                    .child(format!("{} / {}", page + 1, questions.len()))
                    .child(action("next", RequestAction::Page(page + 1), enabled && !last)
                        .size(px(24.)).rounded_full().child(Icon::new(IconName::ChevronRight).size(px(12.)))
                        .tooltip(move |w,cx| gpui_component::tooltip::Tooltip::new(
                            locale.text("下一题", "Next question")).build(w, cx)))))
            .child(action("skip", RequestAction::Skip, enabled)
                .h(button_h).px(px(if tight { 7. } else { 14. })).rounded(px(12.))
                .text_size(px(14.)).border_1().border_color(rgba(style.border_l2)).child(locale.text("跳过", "Skip")))
            .child(action("answer", progress.clone(), can_progress)
                .h(button_h).px(px(if tight { 8. } else { 15. })).rounded(px(12.))
                .text_size(px(14.)).bg(rgba(style.text)).text_color(rgba(style.input_bg))
                .child(if last { locale.text("提交", "Submit") } else { locale.text("下一题", "Next") })));
    if let Some(editor) = editor {
        let field = editor.read(cx);
        let filled = !field.text.trim().is_empty();
        let active = field.focus.is_focused(window);
        let target = id.clone();
        let field_focus = field.focus.clone();
        body = body.child(option_row(question.options.len()).child(div().id("question-custom-row").flex_1().min_w_0()
            .debug_selector(|| "conversation-question-editor".into()).relative()
            .flex().items_start().gap(px(8.)).pt(px(9.)).pb(px(1.)).min_h(px(42.))
            .pl(px(if narrow { 7. } else { 9. })).pr(px(if narrow { 7. } else { 13. }))
            .text_size(px(14.)).line_height(px(24.)).rounded(px(12.))
            .when(active || (filled && !question.multiple), |row| row.bg(rgba(style.question_hover))
                .border(px(0.5)).border_color(rgba(style.border_l2)))
            .when(enabled, |row| row.cursor(CursorStyle::IBeam)
                .on_mouse_down(MouseButton::Left, move |_, w, _| w.focus(&field_focus))
                .capture_key_down(cx.listener(move |view, e: &KeyDownEvent, w, cx| {
                    if e.keystroke.key == "enter" && !e.keystroke.modifiers.shift {
                        cx.stop_propagation();
                        if !e.is_held && can_progress {
                            act(view, &target, progress.clone(), w, cx);
                        }
                    }
                })))
            .child(question_marker(&style, question.multiple, filled, None))
            .child(div().relative().flex_1().min_w_0()
                .when(enabled && field.text.is_empty(), |container| container.child(
                    div().absolute().top_0().left_0().text_color(rgba(style.caption))
                        .child(locale.text("输入你的答案", "Type your answer"))))
                .when(enabled, |container| container.child(editor.clone()))
                .when_some(frozen, |container, text| container.child(conversation_text(&text))))));
    }
    body = body.pb(px(4.));
    if focus_requested && enabled && question.options.is_empty() && let Some(editor) = editor {
        window.focus(&editor.read(cx).focus);
    }
    // At the minimum detached size, leave one full answer row between the
    // two-line question header and the fixed actions.
    let cap = (window.viewport_size().height * 0.6).clamp(px(144.), px(520.));
    Some(card.max_h(cap).child(body).child(footer))
}

pub(super) fn approval_summary(style: &ConversationStyle, result: &str, tool: &str) -> Div {
    // Keep the decision visible even for long names. Never echo arguments or edited input.
    let name = tool.split_whitespace().collect::<Vec<_>>().join(" ");
    div()
        .w_full()
        .min_w_0()
        .h(px(style.tool_row_height))
        .text_size(px(13.))
        .line_height(px(style.tool_row_height))
        .text_color(rgba(style.secondary))
        .truncate()
        .child(if name.is_empty() { result.to_owned() } else { format!("{result} · {name}") })
}

fn approval_running_label(
    result: &str,
    tool: &str,
    elapsed: Option<u64>,
    locale: InterfaceLocale,
) -> String {
    let name = tool.split_whitespace().collect::<Vec<_>>().join(" ");
    let running = match elapsed.filter(|secs| *secs > 0) {
        Some(secs) => match locale {
            InterfaceLocale::Chinese => format!("执行中 {secs}s"),
            InterfaceLocale::English => format!("Running {secs}s"),
        },
        None => locale.text("执行中…", "Running…").to_owned(),
    };
    if name.is_empty() {
        format!("{result} · {running}")
    } else {
        format!("{result} · {name} · {running}")
    }
}

fn approval_running_summary(
    style: &ConversationStyle,
    accent: u32,
    result: &str,
    tool: &str,
    elapsed: Option<u64>,
    locale: InterfaceLocale,
) -> Div {
    let label = approval_running_label(result, tool, elapsed, locale);
    div()
        .w_full()
        .min_w_0()
        .h(px(style.tool_row_height))
        .flex()
        .items_center()
        .gap(px(6.))
        .text_size(px(13.))
        .line_height(px(style.tool_row_height))
        .text_color(rgba(style.secondary))
        .child(
            div()
                .flex_none()
                .size(px(6.))
                .rounded_full()
                .bg(rgba(accent)),
        )
        .child(div().flex_1().min_w_0().truncate().child(label))
}

pub(super) fn render_approval(
    view: &ConversationView,
    id: &TimelineItemId,
    window: &mut Window,
    cx: &mut Context<ConversationView>,
) -> Option<Stateful<Div>> {
    let item = view.timeline.item(id)?;
    let state = request_state(&item.kind)?;
    let request = view.timeline.request(id)?;
    let controls = view.request_controls.get(id)?;
    let style = ConversationStyle::resolve(&view.skin);
    if let RequestKind::Approval { tool, .. } = &request.kind
        && let Some(result) = approval_result(state, controls.submitted_decision, view.strip_locale)
    {
        if state == RequestState::Acknowledged
            && controls.submitted_decision == Some(ApprovalOptionKind::Allow)
            && let Some(elapsed) = view.timeline.request_running_tool(request)
        {
            let accent = view.skin.surface(crate::skin_engine::SurfaceRole::Document).accent;
            return Some(
                approval_running_summary(&style, accent, result, tool, elapsed, view.strip_locale)
                    .id(("approval-result", item.sequence))
                    .debug_selector(|| format!("approval-result-running-{}", item.sequence)),
            );
        }
        return Some(
            approval_summary(&style, result, tool)
                .id(("approval-result", item.sequence))
                .debug_selector(|| format!("approval-result-{}", item.sequence)),
        );
    }
    if state == RequestState::DeliveryUnknown
        && let RequestKind::Approval { tool, .. } = &request.kind
    {
        // This request can still receive a receipt, but cannot be answered again.
        let name = tool.split_whitespace().collect::<Vec<_>>().join(" ");
        return Some(
            div()
                .id(("approval-unknown", item.sequence))
                .debug_selector(|| format!("approval-unknown-{}", item.sequence))
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.))
                .px(px(16.))
                .py(px(10.))
                .rounded(px(style.card_radius))
                .bg(rgba(style.warning_surface))
                .text_size(px(13.))
                .line_height(px(18.))
                .child(
                    conversation_text(request_status(RequestState::DeliveryUnknown, view.strip_locale))
                        .debug_selector(|| "approval-unknown-notice".into())
                        .text_color(rgba(style.text)),
                )
                .child(
                    div()
                        .debug_selector(|| "approval-unknown-tool".into())
                        .min_w_0()
                        .truncate()
                        .text_color(rgba(style.secondary))
                        .child(name),
                ),
        );
    }
    let pinned = view.pinned_request.as_ref() == Some(id);
    let locale = view.strip_locale;
    let enabled = state == RequestState::Pending && view.request_in_flight.is_none();
    let reason = controls.error.as_deref().unwrap_or_else(|| {
        if controls.submitting_since.is_some() {
            locale.text("正在提交…", "Submitting…")
        } else {
            request_status(state, locale)
        }
    });
    let show_description = controls.submitting_since.is_some() || controls.error.is_some();
    let item_key = format!("{:?}:{:?}", cx.entity_id(), id);
    // Button owns an inner, content-sized label row. Shrinking the outer
    // control alone lets its text paint over the next permission choice.
    let panel_width = view.request_panel_width();
    let inner_width = (panel_width - 2. - 2. * 16.).max(120.);
    let space = view.request_space(window);
    let compact_actions = locale == InterfaceLocale::English && panel_width <= 320.;
    let compact_buttons = compact_actions || space != RequestSpace::Normal;
    let padding = if compact_actions { 6. } else { 12. };
    let button = |suffix: &str,
                  label: &str,
                  group_size: usize,
                  action: RequestAction,
                  available: bool,
                  primary: bool| {
        let id = id.clone();
        let ink = if primary { style.input_bg } else { style.text };
        let palette = ButtonCustomVariant::new(cx)
            .color(rgba(if primary { style.text } else { 0 }).into())
            .foreground(rgba(ink).into())
            .border(rgba(if primary { style.text } else { style.border_l2 }).into())
            .hover(rgba(if primary { style.secondary } else { style.selector_hover }).into())
            .active(rgba(if primary { style.secondary } else { style.hover }).into());
        let mut button = Button::new(SharedString::from(format!("{item_key}:{suffix}")))
            .debug_selector(|| format!("conversation-request-{suffix}"))
            .small()
            .max_w_full()
            .h_auto()
            .min_h(px(if compact_buttons { 28. } else { 32. }))
            .rounded(px(if compact_buttons { 8. } else { 10. }))
            .px(px(padding))
            .py(px(if compact_actions { 3. } else { 4. }))
            .disabled(!available)
            .custom(palette);
        let label_id = format!("conversation-request-{suffix}-label");
        let share = (inner_width - (group_size - 1) as f32 * 8.) / group_size as f32;
        let text_width = (share - 2. * (padding + 1.)).max(24.);
        button = button.child(conversation_skin::label(
            label.to_owned(),
            if available { ink } else { style.tertiary },
        ).debug_selector(move || label_id.clone())
            .max_w(px(text_width))
            .text_size(px(if compact_buttons { 13. } else { 14. }))
            .whitespace_normal().text_center().line_height(px(18.))
            .overflow_hidden());
        let key_action = action.clone();
        let key_id = id.clone();
        button = button.on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
            if !event.is_held && activation_key(event.keystroke.key.as_str()) {
                act(view, &key_id, key_action.clone(), window, cx);
                cx.stop_propagation();
            }
        }));
        button.on_click(cx.listener(move |view, click: &ClickEvent, window, cx| {
            if matches!(click, ClickEvent::Mouse(_)) {
                act(view, &id, action.clone(), window, cx);
            }
        }))
    };

    // The card header already identifies the request. Give the first visible
    // body line to the tool or question when the composer limits this viewport.
    let show_status = space == RequestSpace::Normal
        || state != RequestState::Pending
        || controls.error.is_some()
        || controls.submitting_since.is_some();
    let scroll_card = space.scroll_card();
    let named_tool = match &request.kind {
        RequestKind::Approval { tool, .. } if show_status && !tool.trim().is_empty()
            && tool.chars().count() <= 32 && !tool.contains(['\n', '\r']) => Some(tool.trim()),
        _ => None,
    };
    let mut actions = div().w_full().min_w_0().flex().flex_wrap()
        .justify_end().gap(px(if scroll_card { 4. } else { 8. }));
    let pin_headline = show_status && !scroll_card;
    let headline_block = show_status.then(|| {
        div()
            .flex_none()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(6.))
            .when(pin_headline, |el| {
                el.px(px(16.)).pt(px(8.)).pb(px(6.))
            })
            .child(
                div()
                    .debug_selector(|| "approval-headline".into())
                    .text_size(px(15.))
                    .line_height(px(24.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgba(style.text))
                    .child(match (locale, named_tool) {
                        (InterfaceLocale::Chinese, Some(tool)) => format!("{tool} 请求执行"),
                        (InterfaceLocale::English, Some(tool)) => format!("{tool} requests approval"),
                        _ => locale.text("需要你的批准", "Approval required").to_owned(),
                    }),
            )
            .when(show_description, |el| {
                el.child(
                    div()
                        .debug_selector(|| "approval-description".into())
                        .text_size(px(13.))
                        .line_height(px(20.))
                        .text_color(rgba(style.secondary))
                        .child(reason.to_owned()),
                )
            })
    });
    let mut body = div()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(6.))
        .pl(px(16.))
        .pr(px(if pinned { 20. } else { 16. }))
        .pt(px(if pin_headline { 0. } else { space.body_top_padding() }))
        .pb(px(if pin_headline { 12. } else { 0. }));
    let pinned_headline = if pin_headline {
        headline_block
    } else {
        if let Some(el) = headline_block {
            body = body.child(el);
        }
        None
    };

    match &request.kind {
        RequestKind::Approval {
            tool,
            input,
            options,
        } => {
            let card = ApprovalCard {
                request_id: &id.native_id,
                meta: &request.meta,
                tool,
                input,
                options,
                state,
                submitting_since: controls.submitting_since,
            };
            let args = visible_arguments(card.input, locale);
            let detail = if named_tool.is_some() { args } else { format!("{} · {args}", card.tool) };
            body = body.child(
                conversation_text(&detail)
                    .debug_selector(|| "approval-detail".into())
                    .font_family(if cfg!(windows) { "Consolas" } else { "Menlo" })
                    .text_size(px(13.))
                    .line_height(px(20.))
                    .text_color(rgba(style.tertiary)),
            );
            if let Some(preview) = approval_change_preview(card.input, &style, locale) {
                body = body.child(preview);
            }
            if let Some(editor) = &controls.editor {
                if enabled {
                    body = body.child(div().h(px(74.)).flex().flex_col().child(editor.clone()));
                } else {
                    body = body.child(conversation_text(&editor.read(cx).text));
                }
            } else if request.supports_updated_input && enabled {
                body = body.child(button(
                    "edit",
                    locale.text("修改参数", "Edit input"),
                    1,
                    RequestAction::Edit,
                    true,
                    false,
                ));
            }
            // Keep the original indices for focus and command identity. Only reorder the view.
            let mut choices: Vec<_> = card.options.iter().enumerate().collect();
            choices.sort_by_key(|(_, option)| match option.kind {
                ApprovalOptionKind::Deny => 0,
                ApprovalOptionKind::Cancel => 1,
                ApprovalOptionKind::Allow => match option.label.trim().to_ascii_lowercase().as_str() {
                    // A mode change or a persistent rule is not just this tool.
                    // Put explicit one-use approval after broader setting changes.
                    "允许一次" | "allow once" | "allow" => 3,
                    "始终允许" | "always allow" | "allow always" => 5,
                    "本次会话内允许" | "本会话允许" | "allow for this session" => 4,
                    _ => 2,
                },
            });
            let primary = choices.last().and_then(|(index, option)| {
                (option.kind == ApprovalOptionKind::Allow).then_some(*index)
            });
            // Wrap whole decision groups. On very narrow cards let the labels
            // wrap inside their buttons instead of leaving the primary alone.
            for group in choices.chunk_by(|(_, a), (_, b)| {
                (a.kind == ApprovalOptionKind::Allow) == (b.kind == ApprovalOptionKind::Allow)
            }) {
                let row = div()
                    .flex()
                    .flex_none()
                    .min_w_0()
                    .max_w_full()
                    .justify_end()
                    .gap(px(8.));
                actions = actions.child(row.children(group.iter().map(|&(index, option)| {
                    button(
                        &format!("option-{index}"),
                        &localized_approval_label(option, locale),
                        group.len(),
                        RequestAction::Option(option.id.clone()),
                        enabled,
                        primary == Some(index),
                    )
                    .min_w_0()
                    .flex_shrink()
                })));
            }
        }
        RequestKind::Question { .. } => return None,
    }

    if state == RequestState::Pending
        && view
            .request_focus
            .as_ref()
            .is_some_and(|focused| focused == id)
    {
        let focus_suffix = safe_focus_suffix(&request.kind);
        if let Some(focus_suffix) = focus_suffix {
            let focus_id: SharedString = format!("{item_key}:{focus_suffix}").into();
            let focus = window
                .use_keyed_state(focus_id, cx, |_, cx| cx.focus_handle().tab_stop(true))
                .read(cx)
                .clone();
            window.focus(&focus);
        }
    }

    let max_scroll_y = if pinned {
        view.request_scroll.max_offset().height
    } else {
        px(0.)
    };
    let overflow_probe = window.use_keyed_state(
        SharedString::from(format!("{item_key}:overflow-probe")),
        cx,
        |_, _| false,
    );
    if pinned && state == RequestState::Pending && !*overflow_probe.read(cx) {
        overflow_probe.update(cx, |probed, _| *probed = true);
        window.on_next_frame(|window, _| window.refresh());
    }
    let has_overflow = pinned && state == RequestState::Pending && max_scroll_y > px(1.);
    let at_bottom = -view.request_scroll.offset().y + px(4.) >= max_scroll_y;
    let overflow_cue = has_overflow.then(|| {
        div()
            .debug_selector(|| "approval-overflow-cue".into())
            .flex_none()
            .text_size(px(11.5))
            .line_height(px(16.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgba(if at_bottom {
                style.tertiary
            } else {
                style.warning
            }))
            .child(if at_bottom {
                locale.text("✓ 已到底部", "✓ End of command")
            } else {
                locale.text("↓ 还有下文 · 滚动看全文", "↓ More below · scroll")
            })
    });

    let panel = div()
        .id(SharedString::from(format!("{item_key}:request")))
        .w_full()
        .max_w(px(style.content_width))
        .min_h_0()
        .min_w_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(px(style.card_radius))
        .border_1()
        .border_color(rgba(style.warning_secondary))
        .bg(rgba(style.card_bg))
        .shadow(style.card_shadow())
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .px(px(16.))
                .py(px(
                    if state == RequestState::Pending && view.request_space(window).compact_header()
                    {
                        0.
                    } else {
                        10.
                    },
                ))
                .debug_selector(|| "approval-strip".into())
                // The parent clips to a rectangle. Follow the inside of its 1px border.
                .rounded_t(px(style.card_radius - 1.))
                .bg(rgba(style.warning_surface))
                .text_size(px(13.))
                .line_height(px(18.))
                .text_color(rgba(style.warning))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .debug_selector(|| "approval-dot".into())
                                .flex_none()
                                .size(px(6.))
                                .rounded_full()
                                .bg(rgba(style.warning)),
                        )
                        .child(if state == RequestState::Pending {
                            locale.text("等待审批", "Waiting for approval")
                        } else {
                            request_status(state, locale)
                        }),
                )
                .children(overflow_cue),
        )
        .children(pinned_headline)
        .child(
            div()
                .relative()
                .w_full()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id(("conversation-request-scroll", cx.entity_id()))
                        .debug_selector(|| "conversation-request-body".into())
                        .min_h(px(space.body_minimum()))
                        .max_h(px(if scroll_card && controls.editor.is_none() {
                            space.body_minimum()
                        } else {
                            crate::conversation_style::COMPOSER_TEXT_MAX_HEIGHT
                        }))
                        .when(pinned, |body| body.track_scroll(&view.request_scroll))
                        .overflow_y_scroll()
                        .child(body),
                )
                .when(pinned, |wrap| {
                    wrap.child(
                        div()
                            .debug_selector(|| "conversation-request-vbar".into())
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .w(px(14.))
                            .child(
                                Scrollbar::vertical(&view.request_scroll)
                                    .id(SharedString::from(format!("{item_key}:vbar")))
                                    .scrollbar_show(ScrollbarShow::Always),
                            ),
                    )
                }),
        )
        .child(
            div()
                .flex_none()
                .debug_selector(|| "conversation-request-actions".into())
                .px(px(16.))
                .py(px(if scroll_card { 4. } else if compact_actions && space != RequestSpace::Normal { 6. } else { 10. }))
                .child(actions),
        );
    let panel = panel.capture_key_down(cx.listener({
        let id = id.clone();
        move |view, event: &KeyDownEvent, window, cx| {
            if event.keystroke.key == "escape"
                && let Some(controls) = view.request_controls.get_mut(&id)
                && let Some(editor) = &controls.editor
            {
                if editor.read(cx).composing() {
                    editor.update(cx, |e, cx| e.replace_and_mark_text_in_range(None, "", None, window, cx));
                    window.prevent_default();
                    cx.stop_propagation();
                    return;
                }
                controls.editor = None;
                controls.error = None;
                if let Some(focus) = controls.edit_focus.take() {
                    window.focus(&focus);
                }
                cx.stop_propagation();
                cx.notify();
            }
        }
    }));
    Some(panel)
}

const APPROVAL_PREVIEW_MAX_LINES: usize = 24;
const APPROVAL_PREVIEW_MAX_CHARS: usize = 2000;

fn clip_preview_lines(text: &str, prefix: &str, locale: InterfaceLocale) -> String {
    let mut out = String::new();
    let total_lines = text.lines().count().max(usize::from(!text.is_empty()));
    let mut used_chars = 0usize;
    let mut shown_lines = 0usize;
    for (idx, line) in text.lines().enumerate() {
        if idx >= APPROVAL_PREVIEW_MAX_LINES || used_chars >= APPROVAL_PREVIEW_MAX_CHARS {
            break;
        }
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(prefix);
        let remaining = APPROVAL_PREVIEW_MAX_CHARS.saturating_sub(used_chars);
        if line.chars().count() > remaining {
            out.extend(line.chars().take(remaining));
            out.push('…');
            used_chars = APPROVAL_PREVIEW_MAX_CHARS;
            shown_lines += 1;
            break;
        }
        out.push_str(line);
        used_chars += line.chars().count();
        shown_lines += 1;
    }
    if shown_lines < total_lines {
        let omitted = total_lines - shown_lines;
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&match locale {
            InterfaceLocale::Chinese => format!("… 还有 {omitted} 行（共 {total_lines} 行）"),
            InterfaceLocale::English => format!("… {omitted} more lines ({total_lines} total)"),
        });
    }
    out
}

fn diff_block(
    label: &str,
    content: &str,
    prefix: &str,
    bg: u32,
    accent: u32,
    style: &ConversationStyle,
    locale: InterfaceLocale,
) -> Div {
    let mono = if cfg!(windows) { "Consolas" } else { "Menlo" };
    let rendered = clip_preview_lines(content, prefix, locale);
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.))
        .px(px(8.))
        .py(px(5.))
        .rounded(px(6.))
        .bg(rgba(bg))
        .child(
            div()
                .text_size(px(11.))
                .line_height(px(15.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgba(accent))
                .child(label.to_owned()),
        )
        .child(
            conversation_text(&rendered)
                .font_family(mono)
                .text_size(px(12.))
                .line_height(px(18.))
                .text_color(rgba(style.text)),
        )
}

fn approval_change_preview(
    input: &Value,
    style: &ConversationStyle,
    locale: InterfaceLocale,
) -> Option<Div> {
    let obj = input.as_object()?;
    let mut blocks: Vec<Div> = Vec::new();
    let del_bg = 0xD9382914;
    let del_ink = 0xB42318FF;
    let add_bg = 0x168A4C16;
    let add_ink = 0x116B3AFF;

    let old_str = obj.get("old_string").and_then(Value::as_str);
    let new_str = obj.get("new_string").and_then(Value::as_str);
    if old_str.is_some() || new_str.is_some() {
        let replace_all = obj.get("replace_all").and_then(Value::as_bool) == Some(true);
        if replace_all {
            blocks.push(
                div()
                    .text_size(px(11.5))
                    .line_height(px(16.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgba(style.warning))
                    .child(locale.text("范围：全局替换（replace_all）", "Scope: Replace all occurrences")),
            );
        }
        if let Some(old) = old_str {
            blocks.push(diff_block(
                locale.text("− 拟替换原文", "− Original"),
                old,
                "- ",
                del_bg,
                del_ink,
                style,
                locale,
            ));
        }
        if let Some(new) = new_str {
            blocks.push(diff_block(
                locale.text("+ 拟改为新文", "+ Replacement"),
                new,
                "+ ",
                add_bg,
                add_ink,
                style,
                locale,
            ));
        }
    } else if let Some(edits) = obj.get("edits").and_then(Value::as_array) {
        let shown = edits.len().min(6);
        for (i, edit) in edits.iter().take(shown).enumerate() {
            let Some(eobj) = edit.as_object() else { continue };
            let old = eobj.get("old_string").and_then(Value::as_str);
            let new = eobj.get("new_string").and_then(Value::as_str);
            if old.is_none() && new.is_none() {
                continue;
            }
            if edits.len() > 1 {
                blocks.push(
                    div()
                        .text_size(px(11.))
                        .line_height(px(15.))
                        .text_color(rgba(style.secondary))
                        .child(match locale {
                            InterfaceLocale::Chinese => format!("第 {} / {} 处修改", i + 1, edits.len()),
                            InterfaceLocale::English => format!("Edit {} of {}", i + 1, edits.len()),
                        }),
                );
            }
            if let Some(old) = old {
                blocks.push(diff_block(
                    locale.text("− 拟替换原文", "− Original"),
                    old,
                    "- ",
                    del_bg,
                    del_ink,
                    style,
                    locale,
                ));
            }
            if let Some(new) = new {
                blocks.push(diff_block(
                    locale.text("+ 拟改为新文", "+ Replacement"),
                    new,
                    "+ ",
                    add_bg,
                    add_ink,
                    style,
                    locale,
                ));
            }
        }
        if edits.len() > shown {
            let rest = edits.len() - shown;
            blocks.push(
                div()
                    .text_size(px(11.5))
                    .line_height(px(16.))
                    .text_color(rgba(style.secondary))
                    .child(match locale {
                        InterfaceLocale::Chinese => format!("… 其余 {rest} 处修改"),
                        InterfaceLocale::English => format!("… {rest} more edits"),
                    }),
            );
        }
    } else if let Some(patch) = obj
        .get("patch")
        .or_else(|| obj.get("diff"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        blocks.push(diff_block(
            locale.text("拟应用补丁", "Proposed patch"),
            patch,
            "",
            style.selector_bg,
            style.secondary,
            style,
            locale,
        ));
    } else if let Some(content) = obj.get("content").and_then(Value::as_str) {
        let total_lines = content.lines().count().max(usize::from(!content.is_empty()));
        let label = match locale {
            InterfaceLocale::Chinese => format!("+ 拟写入内容（共 {total_lines} 行）"),
            InterfaceLocale::English => format!("+ Proposed file content ({total_lines} lines)"),
        };
        blocks.push(diff_block(
            &label,
            content,
            "+ ",
            add_bg,
            add_ink,
            style,
            locale,
        ));
    }

    if blocks.is_empty() {
        return None;
    }

    Some(
        div()
            .debug_selector(|| "approval-diff-preview".into())
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(5.))
            .mt(px(2.))
            .children(blocks),
    )
}

pub(super) fn visible_arguments(input: &Value, locale: InterfaceLocale) -> String {
    let Some(arguments) = input.as_object() else {
        return input
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| input.to_string());
    };

    let text = |value: &Value| {
        value
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| value.to_string())
    };
    let command = ["CommandLine", "command", "cmd", "command_line"]
        .iter()
        .find_map(|key| arguments.get(*key).map(text));
    let target = [
        "path",
        "file_path",
        "filePath",
        "filename",
        "file",
        "target",
    ]
    .iter()
    .find_map(|key| arguments.get(*key).map(text));
    let summary = ["toolSummary", "summary", "description"]
        .iter()
        .find_map(|key| arguments.get(*key).and_then(Value::as_str));

    match (command, target, summary) {
        (Some(command), Some(target), _) => match locale {
            InterfaceLocale::Chinese => format!("命令：{command} · 目标：{target}"),
            InterfaceLocale::English => format!("Command {command} · Target {target}"),
        },
        (Some(command), None, _) => format!("{}{command}", locale.text("命令：", "Command ")),
        (None, Some(target), _) => {
            // Distinguish sibling files even when the row clips a long common
            // prefix. The full target remains available in the body.
            let leaf = target.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or_default();
            if !leaf.is_empty() && leaf != target && !leaf.chars().any(char::is_control) {
                format!("{leaf} · {target}")
            } else {
                format!("{}{target}", locale.text("目标：", "Target "))
            }
        }
        (None, None, Some(summary)) => summary.to_owned(),
        _ => match locale {
            InterfaceLocale::Chinese => format!("已提供 {} 项参数", arguments.len()),
            InterfaceLocale::English if arguments.len() == 1 => "1 argument".into(),
            InterfaceLocale::English => format!("{} arguments", arguments.len()),
        },
    }
}

#[derive(Default)]
pub(super) struct ToolDetails {
    pub input: Option<String>,
    pub output: Option<String>,
}

pub(super) fn format_tool_details(
    input: Option<&Value>,
    stream: &str,
    output: Option<&Value>,
) -> ToolDetails {
    let pretty = |v: &Value| serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string());
    let mut results = Vec::new();
    if !stream.trim().is_empty() {
        results.push(stream.replace("\\n", "\n"));
    }
    if let Some(value) = output.filter(|v| !v.is_null()) {
        results.push(match value {
            Value::String(text) => text.clone(),
            _ => pretty(value),
        });
    }
    ToolDetails {
        input: input.map(pretty),
        output: (!results.is_empty()).then(|| results.join("\n\n")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
    use matou_native_runtime::conversation::{
        ConversationEvent, EventEnvelope, ProviderId, QuestionOption, RequestOutcome,
    };
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    fn event(sequence: u64, event: ConversationEvent) -> EventEnvelope {
        EventEnvelope {
            meta: EventMeta {
                provider: ProviderId::Codex,
                card_id: "narrow-card".into(),
                session_id: "conversation".into(),
                generation: 1,
                sequence,
            },
            event,
        }
    }

    #[::core::prelude::v1::test]
    fn conversation_cards_keep_approval_actions_stable_and_send_exactly_once() {
        let commands = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&commands);
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_command = Some(Arc::new(move |command| {
                log.lock().unwrap().push(command);
                true
            }));
            view.apply(
                event(
                    1,
                    ConversationEvent::ApprovalRequested {
                        tool_id: None,
                        request_id: "approval".into(),
                        tool: "读取工作目录".into(),
                        input: json!({"文件": "很长的目录/".repeat(12)}),
                        options: [
                            ("once", "允许一次", ApprovalOptionKind::Allow),
                            ("session", "本次会话内允许", ApprovalOptionKind::Allow),
                            ("deny", "拒绝", ApprovalOptionKind::Deny),
                            ("cancel", "取消", ApprovalOptionKind::Cancel),
                        ]
                        .into_iter()
                        .map(|(id, label, kind)| ApprovalOption {
                            id: id.into(),
                            label: label.into(),
                            kind,
                        })
                        .collect(),
                        supports_updated_input: true,
                    },
                ),
                cx,
            );
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(320.), px(540.)));
        visual.update(|window, cx| window.draw(cx).clear());
        let (before, id) = host
            .update(&mut cx, |view, _, cx| {
                let geometry = view.request_scroll.bounds();
                // Headline is pinned above request_scroll so scrolling long commands never clips it.
                assert!(geometry.size.width <= px(320.) && geometry.size.height > px(56.), "geometry={geometry:?}");
                let id = view.timeline().items()[0].id.clone();
                view.apply(
                    event(
                        2,
                        ConversationEvent::MessageDelta {
                            turn_id: "turn".into(),
                            item_id: "text".into(),
                            text: "这是不断增长的消息。".repeat(30),
                        },
                    ),
                    cx,
                );
                (geometry, id)
            })
            .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        host.update(&mut cx, |view, window, cx| {
            assert_eq!(view.request_scroll.bounds(), before);
            act(view, &id, RequestAction::Edit, window, cx);
            let editor = view.request_controls[&id].editor.clone().unwrap();
            editor.update(cx, |editor, _| editor.text = r#"{"文件":"具体文件"}"#.into());
            act(view, &id, RequestAction::Option("session".into()), window, cx);
            act(view, &id, RequestAction::Option("once".into()), window, cx);
            let current = &commands.lock().unwrap()[..];
            assert!(matches!(current, [WorkerCommand::AnswerApproval {
                request_id, decision: ApprovalDecision::Allow { option_id, updated_input: Some(value) }, meta
            }] if request_id == "approval" && meta.sequence == 1 && option_id == "session"
                && *value == json!({"文件":"具体文件"})));
            view.apply(event(1, ConversationEvent::RequestResolved {
                request_id: "approval".into(), outcome: RequestOutcome::Expired,
            }), cx);
            act(view, &id, RequestAction::Option("deny".into()), window, cx);
            let state = request_state(&view.timeline.item(&id).unwrap().kind).unwrap();
            assert!(request_status(state, InterfaceLocale::Chinese).contains("失效"));
        }).unwrap();
        assert_eq!(commands.lock().unwrap().len(), 1);
    }

    #[::core::prelude::v1::test]
    fn conversation_cards_require_each_answer_and_preserve_provider_ids() {
        let commands = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&commands);
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let choice = |id: &str| QuestionOption {
                description: None,
                id: id.into(),
                label: id.into(),
            };
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_command = Some(Arc::new(move |command| {
                log.lock().unwrap().push(command);
                true
            }));
            view.apply(
                event(
                    1,
                    ConversationEvent::QuestionRequested {
                        tool_id: None,
                        cancel_supported: true,
                        request_id: "questions".into(),
                        questions: vec![
                            Question {
                                header: None,
                                id: "one".into(),
                                prompt: "单选".into(),
                                options: vec![choice("a"), choice("b")],
                                multiple: false,
                                required: true,
                                allow_free_text: false,
                            },
                            Question {
                                header: None,
                                id: "many".into(),
                                prompt: "多选".into(),
                                options: vec![choice("a"), choice("b")],
                                multiple: true,
                                required: true,
                                allow_free_text: false,
                            },
                            Question {
                                header: None,
                                id: "free".into(),
                                prompt: "自填".into(),
                                options: vec![],
                                multiple: false,
                                required: true,
                                allow_free_text: true,
                            },
                        ],
                    },
                ),
                cx,
            );
            view
        });
        host.update(&mut cx, |view, window, cx| {
            let id = view.timeline.items()[0].id.clone();
            act(view, &id, RequestAction::Answer, window, cx);
            assert!(commands.lock().unwrap().is_empty());
            for (page, question) in ["one", "many"].into_iter().enumerate() {
                for option in ["a", "b"] {
                    act(view, &id, RequestAction::Page(page), window, cx);
                    act(
                        view,
                        &id,
                        RequestAction::Select {
                            question: question.into(),
                            option: option.into(),
                        },
                        window,
                        cx,
                    );
                }
            }
            view.request_controls[&id].free_text["free"]
                .update(cx, |editor, _| editor.text = "补充原文".into());
            act(view, &id, RequestAction::Answer, window, cx);
            let calls = commands.lock().unwrap();
            let [WorkerCommand::AnswerQuestion { answers, .. }] = &calls[..] else {
                panic!("expected one answer");
            };
            assert_eq!(answers[0].selected_option_ids, ["b"]);
            assert_eq!(answers[1].selected_option_ids, ["a", "b"]);
            assert_eq!(answers[2].free_text.as_deref(), Some("补充原文"));
            view.apply(
                event(
                    2,
                    ConversationEvent::RequestResolved {
                        request_id: "questions".into(),
                        outcome: RequestOutcome::Expired,
                    },
                ),
                cx,
            );
            assert_eq!(
                view.request_controls[&id].free_text["free"].read(cx).text,
                "补充原文"
            );
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn conversation_cards_escape_closes_parameter_editor_and_restores_focus_without_sending() {
        let commands = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&commands);
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_command = Some(Arc::new(move |command| {
                log.lock().unwrap().push(command);
                true
            }));
            view.apply(
                event(
                    1,
                    ConversationEvent::ApprovalRequested {
                        tool_id: None,
                        request_id: "edit".into(),
                        tool: "读取目录".into(),
                        input: json!({"路径":"报告"}),
                        options: vec![],
                        supports_updated_input: true,
                    },
                ),
                cx,
            );
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        host.update(&mut cx, |view, window, cx| {
            window.focus(view.focus());
            let id = view.timeline.items()[0].id.clone();
            act(view, &id, RequestAction::Edit, window, cx);
            assert!(view.request_controls[&id].editor.is_some());
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        visual.simulate_keystrokes("escape");
        host.update(&mut cx, |view, window, _| {
            let id = &view.timeline.items()[0].id;
            assert!(view.request_controls[id].editor.is_none());
            assert!(view.focus().is_focused(window));
        })
        .unwrap();
        assert!(commands.lock().unwrap().is_empty());
    }

    #[::core::prelude::v1::test]
    fn approval_copy_is_localized_without_rewriting_provider_specific_labels() {
        let option = |label: &str, kind| ApprovalOption {
            id: label.into(),
            label: label.into(),
            kind,
        };
        assert_eq!(
            localized_approval_label(&option("Allow", ApprovalOptionKind::Allow), InterfaceLocale::Chinese),
            "允许一次"
        );
        assert_eq!(
            localized_approval_label(&option("Allow for this session", ApprovalOptionKind::Allow), InterfaceLocale::Chinese),
            "本次会话内允许"
        );
        assert_eq!(
            localized_approval_label(&option("Deny", ApprovalOptionKind::Deny), InterfaceLocale::Chinese),
            "拒绝"
        );
        assert_eq!(
            localized_approval_label(&option("Cancel", ApprovalOptionKind::Cancel), InterfaceLocale::Chinese),
            "拒绝并结束回合"
        );
        assert_eq!(
            localized_approval_label(&option("允许并继续执行命令", ApprovalOptionKind::Allow), InterfaceLocale::Chinese),
            "允许并继续执行命令"
        );
    }

    #[::core::prelude::v1::test]
    fn request_keyboard_activation_and_safe_focus_skip_allow_by_default() {
        assert!(activation_key("enter"));
        assert!(activation_key("space"));
        assert!(!activation_key("tab"));
        let kind = RequestKind::Approval {
            tool: "写入".into(),
            input: json!({}),
            options: vec![
                ApprovalOption {
                    id: "allow".into(),
                    label: "允许一次".into(),
                    kind: ApprovalOptionKind::Allow,
                },
                ApprovalOption {
                    id: "deny".into(),
                    label: "拒绝".into(),
                    kind: ApprovalOptionKind::Deny,
                },
            ],
        };
        assert_eq!(safe_focus_suffix(&kind).as_deref(), Some("option-1"));
    }

    #[::core::prelude::v1::test]
    fn tool_summary_hides_internal_keys_and_details_are_pretty_printed() {
        let input = json!({
            "CommandLine": "cat report.txt",
            "WaitMsBeforeAsync": 5000,
            "path": "/tmp/report.txt"
        });
        let summary = visible_arguments(&input, InterfaceLocale::Chinese);
        let target = r"D:\project\nested\same name.txt";
        let short = visible_arguments(&json!({"file_path":target}), InterfaceLocale::English);
        assert!(short.starts_with("same name.txt") && short.ends_with(target));
        assert!(summary.contains("命令：cat report.txt"));
        assert!(summary.contains("目标：/tmp/report.txt"));
        assert!(!summary.contains("CommandLine"));
        assert!(!summary.contains("WaitMsBeforeAsync"));

        let details = format_tool_details(Some(&input), r#"line 1\nline 2"#, Some(&json!({"ok": true})));
        assert!(details.input.unwrap().contains("\n  \"CommandLine\": \"cat report.txt\""));
        let details = details.output.unwrap();
        assert!(details.contains("line 1\nline 2"));
        assert!(!details.contains(r#"\\n\\n"#));
    }

    #[::core::prelude::v1::test]
    fn question_seat_geometry() {
        let mut cx = TestAppContext::single();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let log = commands.clone();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_command = Some(Arc::new(move |command| {
                log.lock().unwrap().push(command);
                true
            }));
            for n in 1..=2 {
                view.apply(event(n, ConversationEvent::QuestionRequested {
                    tool_id: None, request_id: format!("batch{n}"), cancel_supported: true,
                    questions: (0..2).map(|i| Question {
                        header: Some(["输出", "附加"][i].into()),
                        id: i.to_string(), prompt: ["选择输出格式", "需要哪些附件？"][i].into(),
                        required: i == 0, multiple: i == 1, allow_free_text: true,
                        options: ["PDF", "HTML"].map(|label| QuestionOption {
                            description: None,
                            id: label.into(), label: label.into()
                        }).into(),
                    }).collect(),
                }), cx);
            }
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        for width in [300., 360., 520., 952.] {
            visual.simulate_resize(size(px(width), px(680.)));
            visual.update(|window, cx| window.draw(cx).clear());
            let card = visual.debug_bounds("conversation-question-card").unwrap();
            assert_eq!(card.size.width, px((width - 64.).min(748.)));
            assert_eq!(card.center().x, px(width / 2.));
            assert!(card.size.height <= px(408.) && card.bottom() <= px(680.));
            assert!(visual.debug_bounds("conversation-input-card").is_none());
            assert!(visual.debug_bounds("conversation-timeline-row-2").is_none());
            assert!(visual.debug_bounds("conversation-other-requests").is_none());
            for key in ["conversation-pinned-batch1", "conversation-timeline-row-2", "conversation-other-requests", "conversation-input-card", "conversation-question-card",
                "conversation-question-header", "conversation-question-prompt-0", "conversation-request-body", "conversation-request-question-0-0",
                "conversation-request-question-0-1", "conversation-request-actions", "conversation-request-cancel", "conversation-request-answer", "conversation-request-skip"] {
                if let Some(b) = visual.debug_bounds(key) {
                    if key != "conversation-pinned-batch1" {
                        assert!(b.left() >= card.left() && b.right() <= card.right() && b.bottom() <= card.bottom(), "{key} {b:?}");
                    }
                    eprintln!("seat {width} {key} {} {} {} {}", f32::from(b.left()), f32::from(b.top()),
                        f32::from(b.size.width), f32::from(b.size.height));
                }
            }
        }
        fn click(visual: &mut VisualTestContext, selector: &'static str) {
            let bounds = visual.debug_bounds(selector).unwrap_or_else(|| panic!("{selector}"));
            visual.simulate_mouse_move(bounds.center(), None, Modifiers::none());
            visual.simulate_click(bounds.center(), Modifiers::none());
            visual.update(|window, cx| window.draw(cx).clear());
        }
        assert!(visual.debug_bounds("conversation-question-feedback").is_none());
        let initial = visual.debug_bounds("conversation-request-actions").unwrap();
        assert!(visual.debug_bounds("conversation-question-prompt-0").is_some());
        assert!(visual.debug_bounds("conversation-question-category").is_some());
        click(&mut visual, "conversation-request-minimize");
        let collapsed = visual.debug_bounds("conversation-question-card").unwrap();
        assert!(collapsed.size.height <= px(58.), "{collapsed:?}");
        click(&mut visual, "conversation-request-minimize");
        click(&mut visual, "conversation-request-answer");
        assert!(commands.lock().unwrap().is_empty());
        click(&mut visual, "conversation-request-skip");
        let warning = visual.debug_bounds("conversation-question-feedback").unwrap();
        eprintln!("required skip: initial footer={initial:?}, feedback={warning:?}");
        host.update(&mut cx, |view, _, _| {
            assert_eq!(view.request_controls[&view.timeline.items()[0].id].page, 0);
        }).unwrap();
        assert!(commands.lock().unwrap().is_empty());
        // Space without a click must still select the first option of the original question.
        visual.simulate_keystrokes("space");
        visual.update(|window, cx| window.draw(cx).clear());
        assert_eq!(visual.debug_bounds("conversation-request-actions"), Some(initial));
        assert!(visual.debug_bounds("conversation-request-question-1-0").is_some());
        click(&mut visual, "conversation-request-prev");
        click(&mut visual, "conversation-question-editor");
        visual.simulate_input("另一种格式");
        visual.simulate_keystrokes("shift-enter");
        visual.simulate_input("补充一行");
        visual.simulate_keystrokes("enter");
        // On Windows the next question can take focus before the key is released.
        visual.update(|window, cx| window.draw(cx).clear());
        visual.simulate_event(KeyUpEvent { keystroke: Keystroke::parse("enter").unwrap() });
        host.update(&mut cx, |view, _, cx| {
            let id = &view.timeline.items()[0].id;
            let controls = &view.request_controls[id];
            assert_eq!(controls.page, 1, "Enter advances without sending");
            assert!(controls.answers.get("1").is_none_or(Vec::is_empty),
                "releasing Enter must not select an answer on the next page");
            assert!(commands.lock().unwrap().is_empty());
            let RequestKind::Question { questions } = &view.timeline.request(id).unwrap().kind else { panic!() };
            let answer = &controls.response(questions, cx).unwrap()[0];
            assert!(answer.selected_option_ids.is_empty());
            assert_eq!(answer.free_text.as_deref(), Some("另一种格式\n补充一行"));
        }).unwrap();
        click(&mut visual, "conversation-request-prev");
        visual.simulate_keystrokes("2");
        visual.update(|window, cx| window.draw(cx).clear());
        host.update(&mut cx, |view, _, _| {
            let controls = &view.request_controls[&view.timeline.items()[0].id];
            assert_eq!(controls.answers["0"], ["HTML"]);
            assert_eq!(controls.page, 1);
            assert!(commands.lock().unwrap().is_empty());
        }).unwrap();
        click(&mut visual, "conversation-request-prev");
        visual.simulate_keystrokes("down");
        visual.update(|window, cx| window.draw(cx).clear());
        visual.simulate_keystrokes("up");
        visual.update(|window, cx| window.draw(cx).clear());
        visual.simulate_keystrokes("enter");
        visual.update(|window, cx| window.draw(cx).clear());
        click(&mut visual, "conversation-request-question-1-0");
        click(&mut visual, "conversation-request-question-1-1");
        host.update(&mut cx, |view, window, cx| {
            let id = view.timeline.items()[0].id.clone();
            assert_eq!(view.request_controls[&id].answers["1"], ["PDF", "HTML"]);
            let editor = view.request_controls[&id].free_text["1"].clone();
            editor.update(cx, |e, cx| e.replace_and_mark_text_in_range(None, "n", Some(1..1), window, cx));
            act(view, &id, RequestAction::Answer, window, cx);
            act(view, &id, RequestAction::CancelQuestion, window, cx);
            assert!(commands.lock().unwrap().is_empty());
            editor.update(cx, |e, cx| e.replace_text_in_range(None, "你", window, cx));
        }).unwrap();
        click(&mut visual, "conversation-request-skip");
        click(&mut visual, "conversation-request-answer");
        click(&mut visual, "conversation-request-answer");
        assert_eq!(commands.lock().unwrap().len(), 1);
        assert!(visual.debug_bounds("conversation-question-reply").is_none());
        host.update(&mut cx, |view, _, cx| {
            view.apply(event(3, ConversationEvent::RequestResolved {
                request_id: "batch1".into(), outcome: RequestOutcome::Answered,
            }), cx);
            let reply = view.request_controls[&view.timeline.items()[0].id].reply.as_ref().unwrap();
            assert_eq!(reply.text(view.strip_locale), "输出\n选择输出格式\nPDF\n\n附加\n需要哪些附件？\n已跳过");
        }).unwrap();
        for width in [300., 360., 520., 952.] {
            visual.simulate_resize(size(px(width), px(680.)));
            visual.update(|window, cx| window.draw(cx).clear());
            let column = visual.debug_bounds("conversation-question-reply").unwrap();
            let bubble = visual.debug_bounds("conversation-user-bubble").unwrap();
            assert_eq!(bubble.right(), column.right());
            assert!(bubble.size.width > px(80.) && bubble.size.height <= px(182.)
                && bubble.top() >= px(0.), "{bubble:?}");
            assert!(bubble.size.width <= column.size.width * 0.82 + px(1.));
            eprintln!("reply {width} conversation-user-bubble {} {} {} {}", f32::from(bubble.left()),
                f32::from(bubble.top()), f32::from(bubble.size.width), f32::from(bubble.size.height));
        }
        click(&mut visual, "conversation-message-copy");
        assert_eq!(cx.read_from_clipboard().and_then(|item| item.text()).as_deref(),
            Some("输出 — 选择输出格式\n回答：PDF\n\n附加 — 需要哪些附件？\n已跳过"));
        assert!(visual.debug_bounds("conversation-pinned-batch2").is_some());
        visual.simulate_keystrokes("escape");
        assert_eq!(commands.lock().unwrap().len(), 1);
        click(&mut visual, "conversation-request-close");
        assert!(matches!(commands.lock().unwrap().as_slice(), [
            WorkerCommand::AnswerQuestion { .. }, WorkerCommand::CancelQuestion { request_id, .. }
        ] if request_id == "batch2"));
        host.update(&mut cx, |view, _, cx| {
            view.apply(event(4, ConversationEvent::RequestResolved {
                request_id: "batch2".into(), outcome: RequestOutcome::Cancelled,
            }), cx);
            let id = view.timeline.items()[0].id.clone();
            let reply = view.request_controls.get_mut(&id).unwrap().reply.as_mut().unwrap();
            reply.pairs[0].prompt = "这段文字专门用于检查窄卡片内的说明能否读完。".repeat(13);
            cx.notify();
        }).unwrap();
        for width in [448., 300., 360., 952.] {
            visual.simulate_resize(size(px(width), px(1100.)));
            visual.update(|window, cx| window.draw(cx).clear());
            let bubble = visual.debug_bounds("conversation-user-bubble").unwrap();
            let prompt = visual.debug_bounds("conversation-reply-prompt-0").unwrap();
            let first = visual.debug_bounds("conversation-reply-answer-0").unwrap();
            let last = visual.debug_bounds("conversation-reply-answer-1").unwrap();
            assert!(first.size.height >= px(18.) && last.size.height >= px(18.)
                && first.top() >= prompt.bottom() && last.bottom() < bubble.bottom(),
                "{width}: {bubble:?} {prompt:?} {first:?} {last:?}");
        }
        visual.update(|window, cx| window.draw(cx).clear());
        assert!(visual.debug_bounds("conversation-input-card").is_some());
    }

    #[::core::prelude::v1::test]
    fn question_replay_without_answers_and_retry_after_rejection() {
        let mut cx = TestAppContext::single();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let log = commands.clone();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Dark, 0), cx);
            view.send_command = Some(Arc::new(move |command| {
                log.lock().unwrap().push(command);
                true
            }));
            let ask = |id: &str| ConversationEvent::QuestionRequested {
                tool_id: None, request_id: id.into(), cancel_supported: false,
                questions: vec![Question {
                    header: None,
                    id: "text".into(), prompt: "请填写方案".repeat(60), required: true,
                    multiple: false, allow_free_text: true, options: vec![],
                }],
            };
            view.apply(event(1, ask("history")), cx);
            view.apply(event(2, ConversationEvent::RequestResolved {
                request_id: "history".into(), outcome: RequestOutcome::Answered,
            }), cx);
            view.apply(event(3, ask("live")), cx);
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(300.), px(520.)));
        visual.update(|window, cx| window.draw(cx).clear());
        for hidden in ["conversation-timeline-row-1", "conversation-question-reply",
            "conversation-request-cancel", "conversation-request-close"] {
            assert!(visual.debug_bounds(hidden).is_none(), "{hidden}");
        }
        visual.simulate_input("方案甲");
        host.update(&mut cx, |view, window, cx| {
            let id = view.timeline.items()[1].id.clone();
            act(view, &id, RequestAction::Answer, window, cx);
            assert!(view.finish_request(Some("未送达".into())));
            let controls = view.request_controls.get_mut(&id).unwrap();
            assert!(controls.reply.is_none());
            assert_eq!(controls.free_text["text"].read(cx).text, "方案甲");
            controls.last_submit = Some(Instant::now() - CLICK_GUARD);
            act(view, &id, RequestAction::Answer, window, cx);
            act(view, &id, RequestAction::Answer, window, cx);
            assert_eq!(commands.lock().unwrap().len(), 2);
        }).unwrap();
    }

    #[::core::prelude::v1::test]
    fn long_question_scrolls_only_the_body_and_keeps_submit_and_cancel_visible() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.apply(
                event(
                    1,
                    ConversationEvent::QuestionRequested {
                        tool_id: None,
                        request_id: "long".into(),
                        cancel_supported: true,
                        questions: (0..20)
                            .map(|i| Question {
                                header: None,
                                id: i.to_string(),
                                prompt: format!("问题 {i}"),
                                required: true,
                                multiple: false,
                                allow_free_text: false,
                                options: (0..20).map(|n| QuestionOption {
                                    description: None,
                                    id: n.to_string(),
                                    label: format!("选择 {n}"),
                                }).collect(),
                            })
                            .collect(),
                    },
                ),
                cx,
            );
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        for (width, height, long_draft) in [
            // A 360 × 240 detached window after title and footer, before scrolling.
            (360., 160., false),
            (1200., 780., false),
            (440., 540., false),
            (360., 360., false),
            (360., 360., true),
            (622., 332., true),
        ] {
            if long_draft {
                host.update(&mut cx, |view, window, cx| {
                    if height == 332. {
                        view.set_engine(
                            matou_native_runtime::conversation::EngineState::StopUnconfirmed,
                            cx,
                        );
                    }
                    view.input.draft.update(cx, |editor, cx| {
                        editor.replace_text_in_range(None, &"long draft\n".repeat(30), window, cx);
                    });
                })
                .unwrap();
            }
            visual.simulate_resize(size(px(width), px(height)));
            visual.update(|window, cx| window.draw(cx).clear());
            let body = visual.debug_bounds("conversation-request-body").unwrap();
            let footer = visual.debug_bounds("conversation-request-actions").unwrap();
            let card = visual.debug_bounds("conversation-question-card").unwrap();
            assert!(visual.debug_bounds("conversation-input").is_none());
            assert!(body.size.height >= px(24.) && body.bottom() <= footer.top(), "{body:?} {footer:?}");
            assert!(card.bottom() <= px(height) && footer.bottom() <= card.bottom());
            assert!(card.size.height <= px((height * 0.6).clamp(144., 520.) + 1.));
            if height == 160. {
                let first = visual.debug_bounds("conversation-request-question-0-0").unwrap();
                assert!(first.top() >= body.top() && first.bottom() <= body.bottom(), "{first:?} {body:?}");
            }
            assert!((footer.size.width - px((width - 64.).min(748.))).abs() <= px(1.));
            for id in ["conversation-request-answer", "conversation-request-skip"] {
                let button = visual.debug_bounds(id).unwrap();
                assert!(
                    button.size.height >= px(28.)
                        && button.top() >= footer.top()
                        && button.bottom() <= footer.bottom()
                );
            }
            let close = visual.debug_bounds("conversation-request-close").unwrap();
            assert!(close.top() >= card.top() && close.bottom() <= body.top() && close.size.height >= px(24.));
            host.update(&mut cx, |view, _, _| {
                assert!(
                    view.timeline_viewport().size.height
                        >= px(if height == 160. { 8. } else if height < 355. { 24. } else { 48. })
                );
                assert!(view.request_scroll.max_offset().height > px(0.));
            })
            .unwrap();
            visual.simulate_event(ScrollWheelEvent {
                position: body.center(),
                delta: ScrollDelta::Pixels(point(px(0.), px(-60.))),
                ..Default::default()
            });
            host.update(&mut cx, |view, _, _| {
                let offset = view.request_scroll.offset().y;
                assert!(offset < px(0.));
                if height == 160. {
                    assert!(body.size.height + offset >= px(20.), "{offset:?}");
                }
            })
            .unwrap();
            assert_eq!(
                visual.debug_bounds("conversation-request-actions"),
                Some(footer)
            );
        }
    }

    #[::core::prelude::v1::test]
    fn approval_preserves_preceding_messages_and_group_and_warns_on_unknown_delivery() {
        use matou_native_runtime::conversation::{MessageRole, ToolStatus};
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_command = Some(Arc::new(|_| true));
            for (seq, role, text) in [
                (1, MessageRole::User, "保留原文件"),
                (2, MessageRole::Assistant, "我会整理记录。"),
            ] {
                view.apply(event(seq, ConversationEvent::MessageDone {
                    turn_id: "turn".into(), item_id: seq.to_string(), role, text: text.into(),
                }), cx);
            }
            view.apply(event(3, ConversationEvent::ToolStarted {
                activity: None, tool_id: "read".into(), item_id: "read-row".into(),
                name: "查看目录".into(), input: json!({"path":"fixtures"}),
            }), cx);
            view.apply(event(4, ConversationEvent::ToolEnded {
                tool_id: "read".into(), status: ToolStatus::Succeeded, output: None,
            }), cx);
            view.apply(event(5, ConversationEvent::ApprovalRequested {
                tool_id: None, request_id: "one".into(), tool: "Review one".into(),
                input: json!({}), options: vec![ApprovalOption {
                    id: "once".into(), label: "Allow".into(), kind: ApprovalOptionKind::Allow,
                }], supports_updated_input: false,
            }), cx);
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(480.), px(720.)));
        visual.update(|window, cx| window.draw(cx).clear());
        let pinned = visual.debug_bounds("conversation-pinned-one").unwrap();
        for key in ["conversation-timeline-row-1", "conversation-timeline-row-2", "conversation-process-head-3"] {
            let row = visual.debug_bounds(key).unwrap();
            eprintln!("{key}={row:?} pinned={pinned:?}");
            assert!(row.top() >= px(0.) && row.bottom() <= pinned.top());
        }
        let button = visual.debug_bounds("conversation-request-option-0").unwrap();
        visual.simulate_click(button.center(), Modifiers::none());
        host.update(&mut cx, |view, _, cx| {
            assert!(view.request_in_flight.is_some());
            view.apply(event(5, ConversationEvent::RequestResolved {
                request_id: "one".into(), outcome: RequestOutcome::DeliveryUnknown,
            }), cx);
            assert!(view.pinned_request.is_none());
        }).unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        assert!(visual.debug_bounds("conversation-timeline-row-5").is_some());
        assert!(visual.debug_bounds("approval-result-5").is_none());
    }

    #[::core::prelude::v1::test]
    fn unknown_approval_is_read_only_until_the_late_receipt() {
        for (theme, locale) in [AppTheme::Light, AppTheme::Dark].into_iter()
            .flat_map(|theme| [InterfaceLocale::Chinese, InterfaceLocale::English].map(|locale| (theme, locale)))
        {
            let mut cx = TestAppContext::single();
            // Paint the warning first so cached bounds from pending buttons cannot leak in.
            let host = cx.add_window(|window, cx| {
                let mut view = ConversationView::new(resolve_builtin_skin(theme, 0), cx);
                view.strip_locale = locale;
                view.send_command = Some(Arc::new(|_| true));
                view.apply(event(1, ConversationEvent::ApprovalRequested {
                    tool_id: None,
                    request_id: "slow".into(),
                    tool: "读取文件 Read file ".repeat(12),
                    input: json!({"command": "private argument"}),
                    options: vec![ApprovalOption {
                        id: "once".into(),
                        label: "Allow".into(),
                        kind: ApprovalOptionKind::Allow,
                    }],
                    supports_updated_input: true,
                }), cx);
                let id = view.timeline.items()[0].id.clone();
                act(&mut view, &id, RequestAction::Option("once".into()), window, cx);
                view.apply(event(1, ConversationEvent::RequestResolved {
                    request_id: "slow".into(), outcome: RequestOutcome::DeliveryUnknown,
                }), cx);
                assert_eq!(request_state(&view.timeline.items()[0].kind), Some(RequestState::DeliveryUnknown));
                let notice = request_status(RequestState::DeliveryUnknown, view.strip_locale);
                match locale {
                    InterfaceLocale::Chinese => assert_eq!(notice, "答复送达未确认。请查看后续会话进展。"),
                    InterfaceLocale::English => assert!(notice.is_ascii() && notice.contains("unconfirmed")),
                }
                view
            });
            let mut visual = VisualTestContext::from_window(host.into(), &cx);
            for width in [300., 360., 520.] {
                visual.simulate_resize(size(px(width), px(540.)));
                visual.update(|window, cx| window.draw(cx).clear());
                for key in ["approval-headline", "approval-detail", "conversation-request-actions",
                    "conversation-request-option-0", "conversation-request-edit", "approval-result-1"] {
                    assert!(visual.debug_bounds(key).is_none(), "unexpected {key} while awaiting receipt");
                }
                let warning = visual.debug_bounds("approval-unknown-1").unwrap();
                let notice = visual.debug_bounds("approval-unknown-notice").unwrap();
                let tool = visual.debug_bounds("approval-unknown-tool").unwrap();
                eprintln!("{theme:?} {locale:?} {width} warning={warning:?} notice={notice:?} tool={tool:?}");
                assert!(warning.left() >= px(0.) && warning.right() <= px(width));
                assert!(notice.size.height >= px(18.) && notice.right() <= warning.right());
                assert!(notice.top() >= warning.top() && notice.bottom() <= tool.top());
                assert!(tool.bottom() <= warning.bottom() && tool.right() <= warning.right());
                assert_eq!(tool.size.height, px(18.));
            }
            host.update(&mut cx, |view, _, cx| {
                view.apply(event(1, ConversationEvent::RequestResolved {
                    request_id: "slow".into(), outcome: RequestOutcome::Answered,
                }), cx);
                let item = &view.timeline.items()[0];
                let state = request_state(&item.kind).unwrap();
                assert_eq!(approval_result(state, view.request_controls[&item.id].submitted_decision,
                    view.strip_locale), Some(locale.text("已允许", "Allowed")));
            }).unwrap();
            visual.update(|window, cx| window.draw(cx).clear());
            assert_eq!(visual.debug_bounds("approval-result-1").unwrap().size.height, px(24.));
        }
    }

    #[::core::prelude::v1::test]
    fn resolved_approvals_leave_one_line_each_and_keep_the_next_request_active() {
        for (theme, locale) in [AppTheme::Light, AppTheme::Dark].into_iter()
            .flat_map(|theme| [InterfaceLocale::Chinese, InterfaceLocale::English].map(|locale| (theme, locale)))
        {
            let mut cx = TestAppContext::single();
            // GPUI retains selector bounds from earlier frames. Resolve before the
            // first paint so stale pending controls cannot masquerade as live ones.
            let host = cx.add_window(|window, cx| {
                let mut view = ConversationView::new(resolve_builtin_skin(theme, 0), cx);
                view.strip_locale = locale;
                view.send_command = Some(Arc::new(|_| true));
                for sequence in 1..=4 {
                    view.apply(event(sequence, ConversationEvent::ApprovalRequested {
                        tool_id: None,
                        request_id: format!("req-{sequence}"),
                        tool: "读取文件\nRead file ".repeat(12),
                        input: json!({"command": "private argument"}),
                        options: vec![ApprovalOption {
                            id: "choice".into(),
                            label: if sequence == 4 { "Deny" } else { "Allow" }.into(),
                            kind: if sequence == 4 { ApprovalOptionKind::Deny } else { ApprovalOptionKind::Allow },
                        }],
                        supports_updated_input: false,
                    }), cx);
                }
                let outcomes = [
                    RequestOutcome::Answered, RequestOutcome::Cancelled,
                    RequestOutcome::Expired, RequestOutcome::Answered,
                ];
                let expected = match locale {
                    InterfaceLocale::Chinese => ["已允许", "已取消", "请求已失效", "已拒绝"],
                    InterfaceLocale::English => ["Allowed", "Cancelled", "Expired", "Denied"],
                };
                for (index, outcome) in outcomes.into_iter().enumerate() {
                    let id = view.timeline.items()[index].id.clone();
                    assert_eq!(view.pinned_request.as_ref(), Some(&id));
                    act(&mut view, &id, RequestAction::Option("choice".into()), window, cx);
                    assert_eq!(view.request_in_flight.as_ref(), Some(&id));
                    let mut resolve = |outcome| {
                        view.apply(event(index as u64 + 1, ConversationEvent::RequestResolved {
                            request_id: id.native_id.clone(), outcome,
                        }), cx);
                        let state = request_state(&view.timeline.item(&id).unwrap().kind).unwrap();
                        approval_result(state, view.request_controls[&id].submitted_decision, locale)
                            .unwrap_or_else(|| request_status(state, locale))
                    };
                    if index == 3 {
                        assert!(resolve(RequestOutcome::DeliveryUnknown)
                            .contains(locale.text("未确认", "unconfirmed")));
                    }
                    assert_eq!(resolve(outcome), expected[index]);
                }
                view
            });
            let mut visual = VisualTestContext::from_window(host.into(), &cx);
            for width in [300., 360., 520.] {
                visual.simulate_resize(size(px(width), px(540.)));
                visual.update(|window, cx| window.draw(cx).clear());
                for selector in ["approval-headline", "approval-strip", "approval-detail",
                    "conversation-request-actions", "conversation-request-option-0"] {
                    assert!(visual.debug_bounds(selector).is_none(), "{selector} still visible");
                }
                let mut bottom = px(0.);
                for seq in ["approval-result-1", "approval-result-2", "approval-result-3", "approval-result-4"] {
                    let row = visual.debug_bounds(seq).unwrap();
                    eprintln!("{theme:?} {locale:?} {width} approval {seq}: {row:?}");
                    assert_eq!(row.size.height, px(24.));
                    assert!(row.left() >= px(0.) && row.right() <= px(width));
                    assert!(row.top() >= bottom && row.bottom() <= px(540.));
                    bottom = row.bottom();
                }
            }
        }
    }

    #[::core::prelude::v1::test]
    fn narrow_approval_card_wraps_all_four_buttons_within_card_width() {
        let commands = Arc::new(Mutex::new(Vec::new()));
        let log = commands.clone();
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_command = Some(Arc::new(move |command| {
                log.lock().unwrap().push(command);
                true
            }));
            view.apply(
                event(
                    1,
                    ConversationEvent::ApprovalRequested {
                        tool_id: None,
                        request_id: "narrow-wrap".into(),
                        tool: "运行命令".into(),
                        input: json!({"command": "echo sample\nsecond line\nthird line\nlast line"}),
                        options: [
                            ("once", "Allow", ApprovalOptionKind::Allow),
                            (
                                "session",
                                "Allow for this session",
                                ApprovalOptionKind::Allow,
                            ),
                            ("deny", "Deny", ApprovalOptionKind::Deny),
                            ("cancel", "Cancel", ApprovalOptionKind::Cancel),
                        ]
                        .into_iter()
                        .map(|(id, label, kind)| ApprovalOption {
                            id: id.into(),
                            label: label.into(),
                            kind,
                        })
                        .collect(),
                        supports_updated_input: false,
                    },
                ),
                cx,
            );
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        const OPTION_SELECTORS: [&str; 4] = [
            "conversation-request-option-0",
            "conversation-request-option-1",
            "conversation-request-option-2",
            "conversation-request-option-3",
        ];
        let mut layouts = Vec::new();
        for width in [300., 320., 360., 520., 952., 240.] {
            let card_width = px(width);
            visual.simulate_resize(size(card_width, px(540.)));
            visual.update(|window, cx| window.draw(cx).clear());

            let container = visual
                .debug_bounds("conversation-pinned-narrow-wrap")
                .expect("pinned approval container bounds");
            let buttons = OPTION_SELECTORS.map(|selector| visual.debug_bounds(selector).unwrap());
            let strip = visual.debug_bounds("approval-strip").unwrap();
            let dot = visual.debug_bounds("approval-dot").unwrap();
            let headline = visual.debug_bounds("approval-headline").unwrap();
            let detail = visual.debug_bounds("approval-detail").unwrap();
            eprintln!("{width} strip={strip:?} dot={dot:?} headline={headline:?} detail={detail:?} buttons={buttons:?}");
            assert_eq!(strip.size.height, px(38.));
            assert_eq!(dot.size, size(px(6.), px(6.)));
            assert_eq!(dot.left(), strip.left() + px(16.));
            assert_eq!(headline.size.height, px(24.));
            assert_eq!(detail.top(), headline.bottom() + px(6.));
            assert!(visual.debug_bounds("approval-description").is_none());
            for (index, bounds) in buttons.iter().enumerate() {
                assert!(
                    bounds.size.width > px(0.) && bounds.size.height > px(0.),
                    "option-{index} has empty bounds: {bounds:?}"
                );
                assert!(bounds.bottom() <= container.bottom() - px(12.));
                assert!(
                    bounds.left() >= strip.left() + px(16.),
                    "option-{index} clipped on left: {bounds:?} vs {container:?}"
                );
                assert!(
                    bounds.right() <= strip.right() - px(16.) && bounds.right() <= card_width,
                    "option-{index} clipped on right: {bounds:?} vs {container:?}"
                );
            }
            layouts.push((width, strip.right() - px(16.), buttons));
        }

        for (width, right, buttons) in layouts {
            let [once, session, deny, cancel] = buttons;
            assert_eq!(deny.top(), cancel.top(), "split rejection group at {width}");
            assert_eq!(once.top(), session.top(), "split approval group at {width}");
            assert_eq!(deny.right() + px(8.), cancel.left());
            assert_eq!(once.right() + px(8.), session.left());
            assert_eq!(session.right(), right);
            if width >= 520. {
                assert_eq!(cancel.top(), once.top(), "expected one row at {width}");
                assert_eq!(cancel.right() + px(8.), once.left());
            } else {
                assert_eq!(cancel.right(), right);
                assert_eq!(cancel.bottom() + px(8.), once.top(), "expected two rows at {width}");
            }
        }
        host.update(&mut cx, |view, _, cx| {
            view.strip_locale = InterfaceLocale::English;
            cx.notify();
        }).unwrap();
        for width in [300., 360.] {
            visual.simulate_resize(size(px(width), px(540.)));
            visual.update(|window, cx| window.draw(cx).clear());
            for (button, text) in OPTION_SELECTORS.into_iter().zip([
                "conversation-request-option-0-label", "conversation-request-option-1-label",
                "conversation-request-option-2-label", "conversation-request-option-3-label",
            ]) {
                let bounds = visual.debug_bounds(button).unwrap();
                let label = visual.debug_bounds(text).unwrap();
                assert!(bounds.left() < label.left() && label.right() < bounds.right()
                    && bounds.top() <= label.top() && label.bottom() <= bounds.bottom(),
                    "{width} {button} {bounds:?} {label:?}");
            }
            let height = if width == 360. { 160. } else { 200. };
            visual.simulate_resize(size(px(width), px(height)));
            visual.update(|window, cx| window.draw(cx).clear());
            let panel = visual.debug_bounds("conversation-pinned-narrow-wrap").unwrap();
            for selector in OPTION_SELECTORS {
                let button = visual.debug_bounds(selector).unwrap();
                assert!(button.bottom() < panel.bottom() && button.bottom() <= px(height),
                    "short {width}: {button:?} outside {panel:?}");
            }
            let body = visual.debug_bounds("conversation-request-body").unwrap();
            host.update(&mut cx, |view, _, _| {
                let end = view.request_scroll.max_offset().height;
                assert!(end > px(0.));
                view.request_scroll.set_offset(point(px(0.), -end));
            }).unwrap();
            visual.simulate_event(ScrollWheelEvent {
                position: body.center(),
                delta: ScrollDelta::Lines(point(0., -3.)),
                ..Default::default()
            });
            visual.update(|window, cx| window.draw(cx).clear());
            assert_eq!(visual.debug_bounds("conversation-pinned-narrow-wrap"), Some(panel));
        }
        host.update(&mut cx, |view, _, cx| {
            view.strip_locale = InterfaceLocale::Chinese;
            cx.notify();
        }).unwrap();
        visual.simulate_resize(size(px(320.), px(540.)));
        visual.update(|window, cx| window.draw(cx).clear());

        for (index, selector) in OPTION_SELECTORS.into_iter().enumerate() {
            let center = visual.debug_bounds(selector).unwrap().center();
            visual.simulate_click(center, Modifiers::none());
            visual.update(|window, cx| window.draw(cx).clear());
            assert_eq!(visual.debug_bounds("approval-description").unwrap().size.height, px(20.));
            let again = visual.debug_bounds(selector).unwrap().center();
            visual.simulate_click(again, Modifiers::none());
            {
                let sent = commands.lock().unwrap();
                assert_eq!(sent.len(), index + 1);
                let WorkerCommand::AnswerApproval { decision, .. } = &sent[index] else {
                    panic!("unexpected command")
                };
                match decision {
                    ApprovalDecision::Allow { option_id, .. } => assert_eq!(option_id, ["once", "session"][index]),
                    ApprovalDecision::Deny { option_id, .. } => {
                        assert_eq!(index, 2);
                        assert_eq!(option_id.as_deref(), Some("deny"));
                    }
                    ApprovalDecision::Cancel => assert_eq!(index, 3),
                }
            }
            host.update(&mut cx, |view, _, cx| {
                assert!(view.finish_request(Some("请重试".into())));
                let id = &view.timeline.items()[0].id;
                // Advance past the double-click guard without sleeping between retries.
                view.request_controls.get_mut(id).unwrap().last_submit = Some(Instant::now() - CLICK_GUARD);
                cx.notify();
            })
            .unwrap();
            visual.update(|window, cx| window.draw(cx).clear());
            assert_eq!(visual.debug_bounds("approval-description").unwrap().size.height, px(20.));
        }
    }

    #[::core::prelude::v1::test]
    fn approval_card_shows_overflow_cue_scrollbar_and_keeps_headline_pinned_when_scrolled() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.strip_locale = InterfaceLocale::Chinese;
            view.apply(
                event(
                    1,
                    ConversationEvent::ApprovalRequested {
                        tool_id: None,
                        request_id: "long-cmd".into(),
                        tool: "Bash".into(),
                        input: json!({
                            "command": "cd \"D:/MatouTest/pm-blackbox/projects/pulse-audit\" && cat data/transactions-batch.json && echo && echo \"=== status ===\" && git status --porcelain=v1 && echo \"line 6\" && echo \"line 7\" && echo \"line 8\" && echo \"line 9\" && echo \"line 10\" && echo \"line 11\" && echo \"line 12\" && echo \"line 13\" && echo \"line 14\""
                        }),
                        options: vec![
                            ApprovalOption {
                                id: "once".into(),
                                label: "允许一次".into(),
                                kind: ApprovalOptionKind::Allow,
                            },
                            ApprovalOption {
                                id: "deny".into(),
                                label: "拒绝".into(),
                                kind: ApprovalOptionKind::Deny,
                            },
                        ],
                        supports_updated_input: false,
                    },
                ),
                cx,
            );
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(340.), px(540.)));
        visual.update(|window, cx| window.draw(cx).clear());
        visual.update(|window, cx| window.draw(cx).clear());

        let strip = visual.debug_bounds("approval-strip").expect("approval-strip");
        let headline_before = visual.debug_bounds("approval-headline").expect("approval-headline");
        let vbar = visual.debug_bounds("conversation-request-vbar").expect("approval vertical scrollbar");
        let cue = visual.debug_bounds("approval-overflow-cue").expect("overflow cue must be visible when command overflows");
        assert!(vbar.size.height > px(40.), "scrollbar must span scrollable body: {vbar:?}");
        assert!(cue.top() >= strip.top() && cue.bottom() <= strip.bottom(), "overflow cue sits inside strip: {cue:?} vs {strip:?}");

        host.update(&mut cx, |view, _, cx| {
            let max_y = view.request_scroll.max_offset().height;
            assert!(max_y > px(10.), "command must overflow: {max_y:?}");
            view.request_scroll.set_offset(point(px(0.), -max_y));
            cx.notify();
        }).unwrap();
        visual.update(|window, cx| window.draw(cx).clear());

        let headline_after = visual.debug_bounds("approval-headline").expect("headline after scroll");
        assert_eq!(
            headline_after, headline_before,
            "approval headline must stay pinned and never clip when scrolling command body"
        );
    }

    #[::core::prelude::v1::test]
    fn approval_wheel_notch_preserves_line_overlap_and_body_shows_multiple_lines() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.strip_locale = InterfaceLocale::Chinese;
            view.apply(
                event(
                    1,
                    ConversationEvent::ApprovalRequested {
                        tool_id: None,
                        request_id: "long-four-option".into(),
                        tool: "Bash".into(),
                        input: json!({
                            "command": "cd \"D:/MatouTest/pm-blackbox/projects/pulse-audit\" && echo \"--- status ---\" && git status -s && echo \"--- diff engine ---\" && git diff HEAD -- src/engine.js && echo \"--- thresholds ---\" && cat src/thresholds.js && echo \"--- rules ---\" && cat src/rules.js | head -40"
                        }),
                        options: vec![
                            ApprovalOption {
                                id: "once".into(),
                                label: "允许一次".into(),
                                kind: ApprovalOptionKind::Allow,
                            },
                            ApprovalOption {
                                id: "session".into(),
                                label: "为此资源保存允许规则".into(),
                                kind: ApprovalOptionKind::Allow,
                            },
                            ApprovalOption {
                                id: "deny".into(),
                                label: "拒绝".into(),
                                kind: ApprovalOptionKind::Deny,
                            },
                            ApprovalOption {
                                id: "cancel".into(),
                                label: "取消".into(),
                                kind: ApprovalOptionKind::Cancel,
                            },
                        ],
                        supports_updated_input: false,
                    },
                ),
                cx,
            );
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        // Simulate standard 360x508 logical card viewport (matches 720x1016 physical 2x Windows card).
        visual.simulate_resize(size(px(360.), px(508.)));
        visual.update(|window, cx| window.draw(cx).clear());
        visual.update(|window, cx| window.draw(cx).clear());

        let body = visual.debug_bounds("conversation-request-body").expect("approval body");
        assert!(
            body.size.height >= px(80.),
            "approval command body must comfortably show >= 4 lines: {body:?}"
        );

        // One standard Windows wheel detent (3 lines = 60px) must leave >= 24px overlap.
        visual.simulate_event(ScrollWheelEvent {
            position: body.center(),
            delta: ScrollDelta::Lines(point(0., -3.)),
            ..Default::default()
        });
        visual.update(|window, cx| window.draw(cx).clear());
        host.update(&mut cx, |view, _, _| {
            let scrolled = -view.request_scroll.offset().y;
            assert!(scrolled > px(0.), "wheel notch must advance scroll: {scrolled:?}");
            assert!(
                scrolled <= (body.size.height - px(24.)).max(px(8.)) + px(0.5),
                "single wheel notch ({scrolled:?}) must leave >= 1 full line overlap in viewport ({:?})",
                body.size.height
            );
        })
        .unwrap();

        // Even in a tighter 360x380 card, single wheel notch must still clamp below viewport - 24px.
        visual.simulate_resize(size(px(360.), px(380.)));
        host.update(&mut cx, |view, _, cx| {
            view.request_scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        let tight_body = visual.debug_bounds("conversation-request-body").expect("tight body");
        visual.simulate_event(ScrollWheelEvent {
            position: tight_body.center(),
            delta: ScrollDelta::Lines(point(0., -3.)),
            ..Default::default()
        });
        visual.update(|window, cx| window.draw(cx).clear());
        host.update(&mut cx, |view, _, _| {
            let scrolled = -view.request_scroll.offset().y;
            assert!(scrolled > px(0.), "tight wheel notch must advance scroll");
            assert!(
                scrolled <= (tight_body.size.height - px(24.)).max(px(8.)) + px(0.5),
                "tight single wheel notch ({scrolled:?}) skipped lines in viewport ({:?})",
                tight_body.size.height
            );
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn edit_and_write_approvals_render_before_after_change_preview() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.strip_locale = InterfaceLocale::Chinese;
            view.apply(
                event(
                    1,
                    ConversationEvent::ApprovalRequested {
                        tool_id: None,
                        request_id: "edit-thresholds".into(),
                        tool: "Edit".into(),
                        input: json!({
                            "file_path": "D:\\MatouTest\\pm-blackbox\\projects\\pulse-audit\\src\\thresholds.js",
                            "old_string": "const INCLUSIVE_BOUNDARY = false;\nconst LOG_LEVEL = 'info';",
                            "new_string": "const INCLUSIVE_BOUNDARY = true;\nconst LOG_LEVEL = 'info';"
                        }),
                        options: vec![
                            ApprovalOption {
                                id: "once".into(),
                                label: "允许一次".into(),
                                kind: ApprovalOptionKind::Allow,
                            },
                            ApprovalOption {
                                id: "deny".into(),
                                label: "拒绝".into(),
                                kind: ApprovalOptionKind::Deny,
                            },
                        ],
                        supports_updated_input: false,
                    },
                ),
                cx,
            );
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(360.), px(508.)));
        visual.update(|window, cx| window.draw(cx).clear());
        visual.update(|window, cx| window.draw(cx).clear());

        let detail = visual.debug_bounds("approval-detail").expect("file target detail");
        let preview = visual
            .debug_bounds("approval-diff-preview")
            .expect("Edit approval must show before/after change preview");
        assert!(
            preview.top() >= detail.bottom() && preview.size.height >= px(60.),
            "diff preview must sit below file path and show both original and replacement blocks: {preview:?}"
        );
    }

    #[::core::prelude::v1::test]
    fn acknowledged_allow_approval_shows_running_status_until_tool_ends() {
        use matou_native_runtime::conversation::{ToolActivityMetadata, ToolStatus};

        assert_eq!(
            approval_running_label("已允许", "Bash", None, InterfaceLocale::Chinese),
            "已允许 · Bash · 执行中…"
        );
        assert_eq!(
            approval_running_label("已允许", "Bash", Some(14), InterfaceLocale::Chinese),
            "已允许 · Bash · 执行中 14s"
        );
        assert_eq!(
            approval_running_label("Allowed", "Bash", Some(14), InterfaceLocale::English),
            "Allowed · Bash · Running 14s"
        );

        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.strip_locale = InterfaceLocale::Chinese;
            view.apply(
                event(
                    1,
                    ConversationEvent::ToolStarted {
                        tool_id: "toolu_batch".into(),
                        item_id: "toolu_batch".into(),
                        name: "Bash".into(),
                        input: json!({ "command": "node src/batch-audit.js" }),
                        activity: None,
                    },
                ),
                cx,
            );
            view.apply(
                event(
                    2,
                    ConversationEvent::ApprovalRequested {
                        request_id: "req_batch".into(),
                        tool_id: Some("toolu_batch".into()),
                        tool: "Bash".into(),
                        input: json!({ "command": "node src/batch-audit.js" }),
                        options: vec![ApprovalOption {
                            id: "allow".into(),
                            label: "允许一次".into(),
                            kind: ApprovalOptionKind::Allow,
                        }],
                        supports_updated_input: false,
                    },
                ),
                cx,
            );
            let approval_id = view.timeline.items()[1].id.clone();
            view.request_controls.get_mut(&approval_id).unwrap().submitted_decision =
                Some(ApprovalOptionKind::Allow);
            view.apply(
                event(
                    3,
                    ConversationEvent::RequestResolved {
                        request_id: "req_batch".into(),
                        outcome: RequestOutcome::Answered,
                    },
                ),
                cx,
            );
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(360.), px(508.)));
        visual.update(|window, cx| window.draw(cx).clear());
        visual.update(|window, cx| window.draw(cx).clear());

        let running_bounds = visual
            .debug_bounds("approval-result-running-2")
            .expect("approved running tool must render running summary");
        assert_eq!(running_bounds.size.height, px(24.));
        host.update(&mut cx, |view, _, cx| {
            let req = view.timeline.request(&view.timeline.items()[1].id).unwrap();
            assert_eq!(view.timeline.request_running_tool(req), Some(None));
            view.apply(
                event(
                    4,
                    ConversationEvent::ToolUpdated {
                        tool_id: "toolu_batch".into(),
                        name: Some("Bash".into()),
                        input: None,
                        activity: Some(ToolActivityMetadata {
                            elapsed_seconds: Some(14),
                            ..Default::default()
                        }),
                    },
                ),
                cx,
            );
            let req = view.timeline.request(&view.timeline.items()[1].id).unwrap();
            assert_eq!(view.timeline.request_running_tool(req), Some(Some(14)));
            view.apply(
                event(
                    5,
                    ConversationEvent::ToolEnded {
                        tool_id: "toolu_batch".into(),
                        status: ToolStatus::Succeeded,
                        output: Some(json!("done")),
                    },
                ),
                cx,
            );
            let req = view.timeline.request(&view.timeline.items()[1].id).unwrap();
            assert_eq!(view.timeline.request_running_tool(req), None);
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        assert_eq!(
            visual
                .debug_bounds("approval-result-2")
                .expect("ended tool must settle to standard approval summary")
                .size
                .height,
            px(24.)
        );
    }
}
