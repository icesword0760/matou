//! Voice is an optional local input method. Keep it outside the send pipeline:
//! only the explicit insert action can touch this card's existing editor.
use super::*;
use gpui_component::Disableable;
use std::{
    ffi::{CStr, c_char, c_int, c_void},
    ptr::NonNull,
    time::Duration,
};

unsafe extern "C" {
    fn matou_voice_begin(english: c_int) -> *mut c_void;
    fn matou_voice_read(handle: *mut c_void, text: *mut *const c_char) -> c_int;
    fn matou_voice_finish(handle: *mut c_void);
    fn matou_voice_release(handle: *mut c_void);
}

// A retained Objective-C session. All access, including Drop, is synchronous
// on the GPUI thread. Never give callbacks a pointer into a Rust entity.
struct Capture(NonNull<c_void>);
impl Capture {
    fn begin(english: bool) -> Option<Self> {
        // Never request system permissions from the test harness.
        if cfg!(test) {
            return None;
        }
        NonNull::new(unsafe { matou_voice_begin(english.into()) }).map(Self)
    }
    fn finish(&self) {
        unsafe { matou_voice_finish(self.0.as_ptr()) }
    }
    fn read(&self) -> (i32, String) {
        let mut text = std::ptr::null();
        let state = unsafe { matou_voice_read(self.0.as_ptr(), &mut text) };
        // Copy immediately, before returning control to the main run loop.
        let value = if text.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(text) }
                .to_string_lossy()
                .into_owned()
        };
        (state, value)
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        unsafe { matou_voice_release(self.0.as_ptr()) }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Ready,
    Authorizing,
    Recording,
    Finishing,
    Review,
    Failed(i32),
}

pub(super) struct Panel {
    pub(super) focus: FocusHandle,
    identity: (u64, u64),
    english: bool,
    phase: Phase,
    capture: Option<Capture>,
    text: String,
    monitor: Option<Task<()>>,
}
impl Panel {
    fn observe(&mut self, state: i32, text: String) -> bool {
        let phase = match state {
            0 => Phase::Authorizing,
            1 => Phase::Recording,
            2 => Phase::Finishing,
            3 if !text.trim().is_empty() => Phase::Review,
            3 => Phase::Failed(7),
            n => Phase::Failed(n),
        };
        let changed = self.phase != phase || self.text != text;
        self.phase = phase;
        self.text = text;
        if matches!(phase, Phase::Failed(_) | Phase::Review) {
            self.capture = None;
        }
        changed
    }
    fn status(&self, l: InterfaceLocale) -> &'static str {
        match self.phase{
            Phase::Ready=>l.text("选择识别语言，准备好后再开始。","Choose the language before starting."),
            Phase::Authorizing=>l.text("等待麦克风和语音识别授权…","Waiting for microphone and speech permission…"),
            Phase::Recording=>l.text("正在听写 · 最长 60 秒","Listening · up to 60 seconds"),
            Phase::Finishing=>l.text("录音已停止，正在整理文字…","Recording stopped. Processing…"),
            Phase::Review=>l.text("请核对文字，放入草稿后仍可编辑。","Review the text. You can edit it in your draft."),
            Phase::Failed(4)=>l.text("未取得授权。可继续打字，或在系统设置的隐私与安全性中检查权限。","Permission not granted. Keep typing or check Privacy & Security in System Settings."),
            Phase::Failed(5)=>l.text("此语言的本机识别不可用。可换一种语言或继续打字。","On-device recognition is unavailable for this language. Try another language or type."),
            Phase::Failed(7)=>l.text("未识别到文字，可重试或继续打字。","No speech recognized. Try again or type."),
            Phase::Failed(8)=>l.text("另一张卡正在听写，请先结束。","Another card is dictating. Finish it first."),
            Phase::Failed(9)=>l.text("需要从包含语音权限说明的 Mac 应用打开。","Open the packaged Mac app to use dictation."),
            Phase::Failed(_)=>l.text("无法使用麦克风，可检查输入设备或继续打字。","Microphone unavailable. Check the input device or type."),
        }
    }
}

impl ConversationView {
    fn voice_scope(&self) -> Option<(u64, u64)> {
        let c = self.composer.catalog.as_ref()?;
        Some((c.connection, c.scope))
    }
    pub(super) fn open_voice(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(identity) = self.voice_scope() else {
            return;
        };
        let focus = cx.focus_handle().tab_stop(true);
        w.focus(&focus);
        self.composer.continuation.sheet = Some(Sheet::Voice(Panel {
            focus,
            identity,
            phase: Phase::Ready,
            english: self.strip_locale == InterfaceLocale::English,
            capture: None,
            monitor: None,
            text: String::new(),
        }));
        cx.notify();
    }

    #[cfg(test)]
    pub(in crate::conversation_view::composer) fn test_dictation(
        &mut self,
        state: i32,
        text: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Sheet::Voice(p)) = self.composer.continuation.sheet.as_mut() else {
            panic!("dictation sheet is not open")
        };
        p.observe(state, text.to_owned());
        self.insert_voice(w, cx);
    }

    fn begin_voice(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let scope = self.voice_scope();
        let Some(Sheet::Voice(panel)) = self.composer.continuation.sheet.as_mut() else {
            return;
        };
        if Some(panel.identity) != scope || panel.capture.is_some() {
            return;
        }
        w.focus(&panel.focus);
        panel.text.clear();
        let Some(capture) = Capture::begin(panel.english) else {
            panel.phase = Phase::Failed(6);
            cx.notify();
            return;
        };
        panel.phase = Phase::Authorizing;
        panel.capture = Some(capture);
        panel.monitor = Some(cx.spawn_in(w, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let next = this.update_in(cx, |v, w, cx| {
                    let current = v.voice_scope();
                    let Some(Sheet::Voice(p)) = v.composer.continuation.sheet.as_mut() else {
                        return false;
                    };
                    let Some(capture) = &p.capture else {
                        return false;
                    };
                    if current != scope
                        || !p.focus.contains_focused(w, cx)
                        || v.pinned_request.is_some()
                    {
                        v.composer.continuation.sheet = None;
                        cx.notify();
                        return false;
                    }
                    let (state, text) = capture.read();
                    if p.observe(state, text) {
                        cx.notify();
                    }
                    p.capture.is_some()
                });
                if !matches!(next, Ok(true)) {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn insert_voice(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(Sheet::Voice(p)) = &self.composer.continuation.sheet else {
            return;
        };
        if p.phase != Phase::Review
            || p.text.trim().is_empty()
            || Some(p.identity) != self.voice_scope()
            || self.input.composing(cx)
            || !self.input_ready(false)
        {
            return;
        }
        let text = p.text.trim().to_owned();
        self.composer.continuation.sheet = None;
        self.input
            .draft
            .update(cx, |editor, cx| editor.append_conversation_text(&text, cx));
        self.sync_composer_draft(cx);
        w.focus(&self.input.focus);
        cx.notify();
    }
    pub(super) fn voice_body(&self, p: &Panel, cx: &mut Context<Self>) -> Stateful<Div> {
        let l = self.strip_locale;
        let style = ConversationStyle::resolve(&self.skin);
        let mut body=div().id("voice-panel").min_h_0().flex_1().overflow_y_scroll()
            .flex().flex_col().gap(px(12.))
            .child(div().flex_none().text_size(px(13.)).text_color(rgba(style.secondary))
                .child(l.text("需麦克风与语音识别权限。仅在这台 Mac 上处理，不保存录音、不调用模型、不自动发送。","Uses microphone and speech recognition permissions. Audio stays on this Mac, with no saved recording, model call or automatic send.")));
        let available = p.capture.is_none();
        let mut langs = div().flex_none().flex().gap(px(6.));
        for (index, (english, label)) in [(false, "普通话"), (true, "English")]
            .into_iter()
            .enumerate()
        {
            langs = langs.child(
                Button::new(("voice-lang", index))
                    .small()
                    .ghost()
                    .label(label)
                    .disabled(!available)
                    .when(english == p.english, |b| b.bg(rgba(style.hover)))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(Sheet::Voice(p)) = &mut v.composer.continuation.sheet
                            && p.capture.is_none()
                        {
                            p.english = english;
                            if matches!(p.phase, Phase::Failed(_)) {
                                p.phase = Phase::Ready;
                            }
                            cx.notify();
                        }
                    })),
            );
        }
        body = body.child(langs).child(
            div()
                .flex_none()
                .text_size(px(13.))
                .text_color(rgba(if matches!(p.phase, Phase::Failed(_)) {
                    style.warning
                } else {
                    style.secondary
                }))
                .child(p.status(l)),
        );
        let mut actions = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(5.));
        if p.phase == Phase::Review {
            actions = actions.child(
                Button::new("voice-insert")
                    .primary()
                    .small()
                    .label(l.text("放入草稿", "Insert into draft"))
                    .disabled(!self.input_ready(false) || self.input.composing(cx))
                    .on_click(cx.listener(|v, _, w, cx| v.insert_voice(w, cx))),
            );
        }
        if available {
            actions = actions.child(
                Button::new("voice-begin")
                    .small()
                    .when(p.phase != Phase::Review, |b| b.primary())
                    .label(if p.phase == Phase::Ready {
                        l.text("开始听写", "Start dictation")
                    } else {
                        l.text("重新听写", "Try again")
                    })
                    .on_click(cx.listener(|v, _, w, cx| v.begin_voice(w, cx))),
            );
        } else if p.phase == Phase::Recording {
            actions = actions.child(
                Button::new("voice-stop")
                    .small()
                    .primary()
                    .label(l.text("停止并预览", "Stop and review"))
                    .on_click(cx.listener(|v, _, w, cx| {
                        if let Some(Sheet::Voice(p)) = &mut v.composer.continuation.sheet
                            && let Some(handle) = &p.capture
                        {
                            w.focus(&p.focus);
                            handle.finish();
                            p.phase = Phase::Finishing;
                            cx.notify();
                        }
                    })),
            );
        }
        actions = actions.child(
            Button::new("voice-discard")
                .small()
                .ghost()
                .label(l.text("取消", "Cancel"))
                .on_click(cx.listener(|v, _, w, cx| {
                    v.close_sheet();
                    w.focus(&v.input.focus);
                    cx.notify();
                })),
        );
        body = body.child(actions);
        if !p.text.is_empty() {
            body = body.child(
                div()
                    .flex_none()
                    .p(px(10.))
                    .rounded(px(10.))
                    .bg(rgba(style.hover))
                    .child(p.text.clone()),
            );
        }
        body
    }
}
