//! One card-local feedback form. Its editor never owns a conversation draft.
use super::*;
use crate::{conversation_style::ConversationStyle, rename_input::RenameInput};
use matou_native_runtime::protocol::{CommandSource, Discovery, FeedbackCategory as Category, FeedbackNote, FeedbackPreview};

const CATEGORIES: [(Category, &str, &str); 7] = [
    (Category::TaskResult, "任务结果", "Task result"),
    (Category::InstructionFollowing, "指令理解与遵循", "Following instructions"),
    (Category::ProductInteraction, "产品功能与交互", "Product interaction"),
    (Category::ServiceStability, "稳定性和速度", "Stability and speed"),
    (Category::ResourceCost, "资源使用与费用", "Usage and cost"),
    (Category::SecurityPrivacyPermission, "安全隐私与权限", "Security and privacy"),
    (Category::Other, "其他", "Other"),
];

pub(super) struct Form {
    pub(super) op: Submit,
    pub(super) editor: Entity<RenameInput>,
    preview: Option<FeedbackPreview>,
    category: Option<Category>,
    consent: bool,
    autofocus: bool,
    pub(super) finished: bool,
    buttons: [FocusHandle; 7],
    consent_focus: FocusHandle,
    submit_focus: FocusHandle,
    close_focus: FocusHandle,
    scroll: ScrollHandle,
    _observe: Subscription,
}

impl Form {
    fn note(&self, cx: &App) -> Option<FeedbackNote> {
        let editor = self.editor.read(cx);
        if editor.composing()
            || self
                .preview
                .is_some_and(|p| self.consent != p.include_history)
        {
            return None;
        }
        let note = FeedbackNote {
            text: editor.text.trim().to_owned(),
            category: self.category,
            include_history: self.consent,
        };
        note.valid().then_some(note)
    }
    pub(super) fn ring<'a>(&'a self, cx: &'a App) -> Vec<&'a FocusHandle> {
        let mut order = vec![&self.close_focus];
        order.extend(&self.buttons);
        order.push(&self.editor.read(cx).focus);
        if self.preview.is_none_or(|p| p.include_history) {
            order.push(&self.consent_focus);
        }
        order.push(&self.submit_focus);
        order
    }
}

impl ConversationView {
    pub(super) fn open_feedback(&mut self, op: Submit, cx: &mut Context<Self>) {
        self.composer.close();
        let locale = self.strip_locale;
        if !self.permission_idle() || op.expected_turn.is_some() || self.composer.rich {
            self.composer.feedback = Some(locale.text("请等本轮结束并移除附件后再反馈",
                "Finish this turn and remove attachments before giving feedback.").into());
            cx.notify();
            return;
        }
        let key = &op.binding.key;
        let preview = if key.id == "codex-feedback" {
            if self.composer.lookup(key).is_none()
                || self
                    .composer
                    .catalog
                    .as_ref()
                    .is_none_or(|c| c.provider != ProviderId::Codex)
            {
                return;
            }
            None
        }else{
            let Some((_, Discovery::Ready(items))) = &self.composer.discovery else {return};
            let Some(p)=items.iter().find_map(|item|match item.source{
                CommandSource::DshFeedback(p) if p.version()==key.version=>Some(p),
                _=>None,
            }) else{return};
            Some(p)
        };
        let Some(text) = op.binding.feedback_text(&self.input.draft.read(cx).text).map(str::to_owned) else { return };
        let editor = cx.new(|cx| {
            let mut editor = RenameInput::instructions(text, cx.focus_handle(), cx);
            editor.set_composer_skin(&self.skin);
            editor.set_inline_document_layout(px(12.));
            editor.set_document_typography(px(14.), px(22.));
            editor.position_composer(None);
            editor
        });
        self.composer.feedback = None;
        self.composer.feedback_form = Some(Form {
            op, preview, category: None, consent: false, autofocus: true, finished: false,
            buttons: std::array::from_fn(|_| cx.focus_handle()),
            consent_focus: cx.focus_handle(), submit_focus: cx.focus_handle(), close_focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            _observe: cx.observe(&editor, |v, editor, cx| {
                if let Some(form) = &v.composer.feedback_form && form.editor == editor {
                    form.scroll.scroll_to_bottom();
                }
                cx.notify();
            }), editor,
        });
        cx.notify();
    }

    pub(super) fn sync_feedback_focus(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.composer.feedback_form.as_mut() else { return };
        if form.finished {
            if form.ring(cx).iter().any(|f| f.is_focused(w)) { w.focus(&self.input.focus); }
            self.composer.feedback_form = None;
        } else if std::mem::take(&mut form.autofocus) {
            w.focus(&form.editor.read(cx).focus);
        }
    }

    fn feedback_busy(&self) -> bool {
        self.composer.pending.is_some() || self.composer.submitted.is_some()
    }

    fn feedback_current(&self, form: &Form, cx: &App) -> bool {
        self.composer.lookup(&form.op.binding.key).is_some() && self.permission_idle() && !self.composer.rich
            && self.input.authority.as_ref().is_some_and(|d| d.generation == form.op.generation
                && d.version == form.op.version && d.text == self.input.draft.read(cx).text)
    }

    pub(super) fn submit_feedback(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.composer.feedback_form.as_ref() else { return };
        if self.feedback_busy() || !self.feedback_current(form, cx) { return; }
        let Some(note) = form.note(cx) else { return };
        let form = self.composer.feedback_form.as_mut().unwrap();
        form.op.op_id = events::sequence();
        let mut op = form.op.clone();
        op.feedback = Some(note);
        self.composer.feedback = None;
        self.bind(op);
        cx.notify();
    }

    fn close_feedback(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.feedback_busy() { return; }
        self.composer.feedback_form = None;
        w.focus(&self.input.focus);
        cx.notify();
    }

    fn toggle_category(&mut self, category: Category, cx: &mut Context<Self>) {
        if !self.feedback_busy() && let Some(form) = &mut self.composer.feedback_form {
            form.category = (form.category != Some(category)).then_some(category);
            cx.notify();
        }
    }

    fn toggle_history_consent(&mut self, cx: &mut Context<Self>) {
        if !self.feedback_busy()
            && let Some(form) = &mut self.composer.feedback_form
            && form.preview.is_none_or(|p| p.include_history)
        {
            form.consent = !form.consent;
            cx.notify();
        }
    }
    fn feedback_key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.composer.feedback_form else { return };
        let editor = form.editor.read(cx);
        if editor.composing() { return; }
        let key = e.keystroke.key.as_str();
        if self.feedback_busy() {
            cx.stop_propagation();
            return;
        }
        match key {
            "escape" => self.close_feedback(w, cx),
            "tab" => {
                let order = form.ring(cx);
                let Some(i) = order.iter().position(|f| f.is_focused(w)) else { return };
                let next = if e.keystroke.modifiers.shift { (i + order.len() - 1) % order.len() }
                    else { (i + 1) % order.len() };
                if next <= CATEGORIES.len() { form.scroll.set_offset(Point::default()); }
                else { form.scroll.scroll_to_bottom(); }
                w.focus(order[next]);
                cx.notify();
            }
            "enter" | "space" if !editor.focus.is_focused(w) => {
                if form.submit_focus.is_focused(w) { self.submit_feedback(cx); }
                else if form.close_focus.is_focused(w) { self.close_feedback(w, cx); }
                else if form.consent_focus.is_focused(w) { self.toggle_history_consent(cx); }
                else if let Some(i) = form.buttons.iter().position(|f| f.is_focused(w)) {
                    self.toggle_category(CATEGORIES[i].0, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        w.prevent_default();
    }

    pub(in crate::conversation_view) fn feedback_dialog(&self, w: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let form = self.composer.feedback_form.as_ref()?;
        let locale = self.strip_locale;
        let st = ConversationStyle::resolve(&self.skin);
        let short = self.request_space(w) != crate::conversation_view::RequestSpace::Normal;
        let busy = self.feedback_busy();
        let current = self.feedback_current(form, cx);
        let editor = form.editor.read(cx);
        let enabled = !busy && current && form.note(cx).is_some();
        let codex = form.op.binding.key.id == "codex-feedback";
        let shares = form.preview.is_none_or(|p| p.include_history);
        let tight = short && shares;
        let scope = if codex && form.consent {
            locale.text("向 OpenAI 发送反馈、会话标识、诊断信息和日志。日志可能包含完整对话、路径、工具结果及敏感信息。","Send OpenAI the report, thread ID, diagnostics and logs. Logs can contain the conversation, paths, tool results and sensitive data.")
        } else if codex {
            locale.text("向 OpenAI 发送反馈、会话标识和 Codex 诊断信息。默认不附日志。","Send OpenAI this report, thread ID and Codex diagnostics. Logs are off by default.")
        } else if shares {
            locale.text("DSH 将向反馈服务上传反馈和当前会话的完整历史，可能包含路径、工具内容和图片。",
                "DSH will upload feedback and this session’s full history, which may include paths, tool data and images.")
        } else {
            locale.text("仅在本地 DSH 会话中记录反馈，不上传。", "Save only in this local DSH session. No upload.")
        };
        let label = if busy { locale.text("正在记录…", "Recording…") }
            else if codex && form.consent {locale.text("发送反馈和日志","Send with logs")}
            else if codex {locale.text("发送给 OpenAI","Send to OpenAI")}
            else if shares { locale.text("提交反馈", "Submit feedback") }
            else { locale.text("保存在本地", "Save locally") };
        let error = if busy { None } else if let Some(text) = self.composer.feedback.as_deref() {
            Some(text)
        } else if !current {
            Some(locale.text("会话已变化，请关闭后重新核对。", "This session changed. Close and review it again."))
        } else if editor.text.trim().len() > 16 * 1024 || editor.text.contains('\0') {
            Some(locale.text("请缩短反馈或移除空字符，最多 16 KB。", "Shorten your feedback to 16 KB and remove null characters."))
        } else { None };
        let mut chips = div().w_full().flex().flex_wrap().gap(px(if tight { 5. } else { 8. }));
        for (i, (category, zh, en)) in CATEGORIES.iter().copied().enumerate() {
            let active = form.category == Some(category);
            let focus = &form.buttons[i];
            chips = chips.child(div().id(("feedback-category", i)).track_focus(focus)
                .flex().items_center().min_h(px(if tight { 25. } else { 28. })).px(px(12.)).rounded(px(8.))
                .text_size(px(13.)).line_height(px(18.)).cursor_pointer()
                .border_1().border_color(rgba(if active || focus.is_focused(w) { st.send_bg } else { st.border_l3 }))
                .when(active, |b| b.bg(rgba(st.send_bg)).text_color(rgba(st.send_fg)))
                .when(!active, |b| b.hover(|s| s.bg(rgba(st.hover))))
                .child(locale.text(zh, en))
                .on_click(cx.listener(move |v, _, _, cx| v.toggle_category(category, cx))));
        }
        let focus = editor.focus.clone();
        let field = div().relative().id("feedback-text").w_full()
            .min_h(px(if tight { 48. } else if short { 60. } else { 116. })).max_h(px(280.))
            .rounded(px(16.)).overflow_hidden().mt(px(if tight { 6. } else if short { 10. } else { 18. })).bg(rgba(st.input_bg)).border_1()
            .border_color(rgba(if focus.is_focused(w) { st.send_bg } else { st.border_l3 }))
            .on_mouse_down(MouseButton::Left, move |_, w, _| w.focus(&focus))
            .child(form.editor.clone())
            .when(editor.text.is_empty(), |el| el.child(div().absolute().top(px(12.)).left(px(14.)).right(px(14.))
                .text_color(rgba(st.caption)).text_size(px(14.)).line_height(px(22.))
                .child(locale.text("填写详情，帮助我们改进体验", "Add details to help us improve."))));
        let submit = div().id("feedback-submit").track_focus(&form.submit_focus)
            .h(px(if short { 38. } else { 44. })).w_full().rounded(px(16.)).flex_none().flex().items_center().justify_center()
            .font_weight(FontWeight::MEDIUM).text_size(px(14.)).bg(rgba(st.send_bg)).text_color(rgba(st.send_fg))
            .when(form.submit_focus.is_focused(w), |el| el.border_2().border_color(rgba(st.text)))
            .when(enabled, |el| el.cursor_pointer().hover(|s| s.bg(rgba(st.send_hover)))
                .on_click(cx.listener(|v, _, _, cx| v.submit_feedback(cx))))
            .when(!enabled, |el| el.opacity(0.4)).child(label);
        let panel = div().id("feedback-panel").w_full().max_w(px(488.)).max_h_full()
            .flex().flex_col().overflow_hidden().bg(rgba(st.input_bg)).text_color(rgba(st.text))
            .p(px(if short { 12. } else { 20. })).when(tight, |p| p.py(px(8.)))
            .rounded(px(28.)).shadow(st.soft_shadow())
            .child(div().flex_none().flex().items_center().justify_between().mb(px(if tight { 4. } else if short { 8. } else { 18. }))
                .child(div().text_size(px(17.)).font_weight(FontWeight::SEMIBOLD)
                    .child(if codex{locale.text("向 Codex 反馈问题","Report a Codex issue")}else{locale.text("提交反馈", "Submit feedback")}))
                .child(div().id("feedback-close").track_focus(&form.close_focus)
                    .size(px(28.)).rounded_full().cursor_pointer().flex().items_center().justify_center()
                    .text_size(px(20.)).text_color(rgba(st.secondary)).hover(|s| s.bg(rgba(st.hover)))
                    .when(form.close_focus.is_focused(w), |b| b.border_1().border_color(rgba(st.send_bg)))
                    .child("×").on_click(cx.listener(|v, _, w, cx| v.close_feedback(w, cx)))))
            .child(div().id("feedback-fields").min_h_0().overflow_y_scroll().track_scroll(&form.scroll)
                .child(chips).child(field))
            .child(div().flex_none().mt(px(if short { 8. } else { 12. })).mb(px(if short { 8. } else { 14. }))
                .text_color(rgba(st.secondary)).text_size(px(12.)).line_height(px(18.))
                .child(scope)
                .when(shares, |el| el.child(div().id("feedback-consent").track_focus(&form.consent_focus)
                    .flex().items_center().mt(px(6.)).gap(px(6.)).cursor_pointer().text_color(rgba(st.text))
                    .child(div().size(px(16.)).flex_none().flex().items_center().justify_center().rounded(px(4.))
                        .border_1().border_color(rgba(if form.consent || form.consent_focus.is_focused(w) { st.send_bg } else { st.secondary }))
                        .when(form.consent, |b| b.bg(rgba(st.send_bg)).text_color(rgba(st.send_fg)).child("✓")))
                    .child(if codex{locale.text("同意附带本会话日志","Include session logs")}else{locale.text("同意附带完整会话历史", "Include the full session history")})
                    .on_click(cx.listener(|v, _, _, cx| v.toggle_history_consent(cx)))))
                .when_some(error, |el, text| el.child(div().mt(px(6.)).text_color(rgba(st.warning)).child(text.to_owned()))))
            .child(submit);
        Some(div().absolute().inset_0().occlude().bg(rgba(0x10152252))
            .flex().items_center().justify_center().p(px(10.))
            .capture_key_down(cx.listener(Self::feedback_key))
            .on_key_down(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .child(panel).into_any_element())
    }
}
