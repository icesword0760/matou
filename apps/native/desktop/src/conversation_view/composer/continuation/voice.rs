//! The editor paints snapshots locally. Only a verified final result joins the draft journal.
use super::*;
use std::{
    ffi::{CStr, c_char, c_int, c_void},
    ptr::NonNull,
    time::Duration,
};
use std::{rc::Rc, time::Instant};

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
    Authorizing,
    Recording,
    Finishing,
}

struct PendingVoiceCommit {
    session_id: u64,
    text: String,
}

pub(super) struct VoiceSession {
    session_id: u64,
    card_id: String,
    connection: u64,
    scope: u64,
    draft_generation: String,
    anchor_offset: usize,
    anchor_version: u64,
    english: bool,
    phase: Phase,
    interim_text: String,
    detached_by_user_edit: bool,
    pending_commit: Option<PendingVoiceCommit>,
    owner: Rc<()>,
    capture: Option<Capture>,
    started: Option<Instant>,
    monitor: Option<Task<()>>,
    _blur: Subscription,
}

impl ConversationView {
    fn cancel_recording_on_blur(&mut self, session_id: u64, cx: &mut Context<Self>) -> bool {
        if !self.composer.continuation.voice.as_ref().is_some_and(|session| {
            session.session_id == session_id && session.phase == Phase::Recording
        }) {
            return false;
        }
        self.composer.continuation.cancel_voice();
        cx.notify();
        true
    }

    pub(in crate::conversation_view::composer) fn voice_id(&self) -> Option<u64> {
        self.composer
            .continuation
            .voice
            .as_ref()
            .map(|s| s.session_id)
    }

    pub(super) fn open_voice(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.voice_active() {
            self.stop_voice(cx);
        } else {
            self.begin_voice(self.strip_locale == InterfaceLocale::English, w, cx);
        }
    }

    pub(in crate::conversation_view::composer) fn switch_voice(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(old) = self.composer.continuation.voice.take() else {
            return;
        };
        let english = !old.english;
        drop(old); // release the singleton microphone before requesting the next locale
        self.begin_voice(english, w, cx);
        cx.notify();
    }

    fn begin_voice(&mut self, english: bool, w: &mut Window, cx: &mut Context<Self>) {
        if !self.input_ready(false) || self.input.composing(cx) {
            return;
        }
        let Some(c) = &self.composer.catalog else {
            return;
        };
        let Some(d) = &self.input.authority else {
            return;
        };
        let Some(at) = self.input.draft.read(cx).composer_cursor() else {
            self.composer.feedback = Some(
                self.strip_locale
                    .text(
                        "请先将光标放到听写位置",
                        "Place the caret before dictating.",
                    )
                    .into(),
            );
            cx.notify();
            return;
        };
        let Some(card_id) = self.composer.card.clone() else {
            return;
        };
        if c.connection == 0
            || c.connection != self.composer.connection
            || c.scope == 0
            || self.composer.request.is_none()
        {
            return;
        }
        let session_id = super::super::events::sequence();
        w.focus(&self.input.focus);
        let mut session = VoiceSession {
            session_id,
            card_id,
            connection: c.connection,
            scope: c.scope,
            draft_generation: d.generation.clone(),
            anchor_offset: at,
            anchor_version: d.version,
            english,
            phase: Phase::Authorizing,
            interim_text: String::new(),
            detached_by_user_edit: false,
            pending_commit: None,
            owner: Rc::new(()),
            capture: Capture::begin(english),
            started: None,
            monitor: None,
            _blur: cx.on_blur(&self.input.focus, w, move |v, _, cx| {
                v.cancel_recording_on_blur(session_id, cx);
            }),
        };
        let color = ConversationStyle::resolve(&self.skin).tertiary;
        self.input.draft.update(cx, |e, cx| {
            e.journal.as_mut().unwrap().voice = Some(crate::conversation_input::VoicePreview {
                offset: at,
                version: d.version,
                text: String::new(),
                owner: Rc::downgrade(&session.owner),
                color,
                selection: None,
            });
            cx.notify();
        });
        if !cfg!(test) {
            session.monitor = Some(cx.spawn_in(w, async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(120))
                        .await;
                    let next = this.update_in(cx, |v, w, cx| {
                        if v.voice_id() != Some(session_id) {
                            return false;
                        }
                        if !v.input.focus.is_focused(w) && v.cancel_recording_on_blur(session_id, cx) {
                            return false;
                        }
                        let s = v.composer.continuation.voice.as_ref().unwrap();
                        if s.pending_commit.is_some() {
                            v.reconcile_voice(cx);
                        } else {
                            let (state, text) =
                                s.capture.as_ref().map(Capture::read).unwrap_or_default();
                            v.voice_snapshot(
                                session_id,
                                if s.capture.is_some() { state } else { 6 },
                                text,
                                cx,
                            );
                        }
                        v.voice_id() == Some(session_id)
                    });
                    if !matches!(next, Ok(true)) {
                        break;
                    }
                }
            }));
        }
        self.composer.continuation.recognized = None;
        self.composer.continuation.voice = Some(session);
        cx.notify();
    }

    pub(in crate::conversation_view::composer) fn stop_voice(&mut self, cx: &mut Context<Self>) {
        let Some(s) = &mut self.composer.continuation.voice else {
            return;
        };
        match s.phase {
            Phase::Authorizing => self.composer.continuation.cancel_voice(),
            Phase::Recording => {
                if let Some(capture) = &s.capture {
                    capture.finish();
                }
                s.phase = Phase::Finishing;
            }
            Phase::Finishing => return,
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(in crate::conversation_view::composer) fn test_dictation(
        &mut self,
        state: i32,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.voice_snapshot(self.voice_id().unwrap(), state, text.into(), cx);
    }

    pub(in crate::conversation_view::composer) fn voice_snapshot(
        &mut self,
        id: u64,
        state: i32,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self
            .composer
            .continuation
            .voice
            .as_mut()
            .filter(|s| s.session_id == id && s.pending_commit.is_none())
        else {
            return;
        };
        match state {
            0 => {}
            1 | 2 => {
                if state == 2 {
                    s.phase = Phase::Finishing;
                } else if s.phase != Phase::Finishing {
                    s.phase = Phase::Recording;
                    s.started.get_or_insert_with(Instant::now);
                }
                s.interim_text = text;
            }
            3 if !text.trim().is_empty() => {
                s.capture = None;
                s.phase = Phase::Finishing;
                s.pending_commit = Some(PendingVoiceCommit {
                    session_id: id,
                    text,
                });
            }
            _ => {
                let l = self.strip_locale;
                self.composer.feedback = Some(
                    match state {
                        4 => l.text(
                            "未获得麦克风或语音识别权限，请检查系统设置。",
                            "Check microphone and speech permissions.",
                        ),
                        5 => l.text(
                            "此语言的本机识别不可用。",
                            "On-device recognition unavailable for this language.",
                        ),
                        3 | 7 => l.text("未识别到文字。", "No speech recognized."),
                        8 => l.text("另一张卡正在听写，请先结束。", "Another card is dictating."),
                        9 => l.text(
                            "请使用包含语音权限说明的 Mac 应用。",
                            "Open the packaged Mac app to dictate.",
                        ),
                        _ => l.text("无法使用麦克风，请检查输入设备。", "Check the microphone."),
                    }
                    .into(),
                );
                self.composer.continuation.cancel_voice();
            }
        }
        self.reconcile_voice(cx);
        cx.notify();
    }

    // Called both by capture polling and by the local editor/authority observer.
    pub(crate) fn reconcile_voice(&mut self, cx: &mut Context<Self>) {
        if !self.voice_active() {
            return;
        }
        let live = !self.locked();
        let Some(s) = self.composer.continuation.voice.as_mut() else {
            return;
        };
        let Some(d) = self.input.authority.as_ref().filter(|d| {
            live && self.composer.card.as_ref() == Some(&s.card_id)
                && self.composer.request.is_some()
                && self.composer.connection == s.connection
                && self
                    .composer
                    .catalog
                    .as_ref()
                    .is_some_and(|c| (c.connection, c.scope) == (s.connection, s.scope))
                && s.draft_generation == d.generation
        }) else {
            self.composer.continuation.cancel_voice();
            cx.notify();
            return;
        };
        let editor = self.input.draft.read(cx);
        if let Some(span) = editor
            .journal
            .as_ref()
            .filter(|j| !j.overflow)
            .and_then(|j| j.voice.as_ref())
            .filter(|m| m.owner.ptr_eq(&Rc::downgrade(&s.owner)) && m.version == d.version)
        {
            s.anchor_offset = span.offset;
            s.anchor_version = span.version;
            if span.text != s.interim_text && !s.detached_by_user_edit && span.selection.is_none() {
                self.input.draft.update(cx, |e, cx| {
                    e.journal
                        .as_mut()
                        .unwrap()
                        .voice
                        .as_mut()
                        .unwrap()
                        .text
                        .clone_from(&s.interim_text);
                    cx.notify();
                });
            }
        } else {
            s.detached_by_user_edit = true;
        }
        if s.pending_commit.is_none() || self.input.composing(cx) {
            return;
        }
        if !s.detached_by_user_edit && !self.input.voice_stable(cx) {
            if self.input.voice_edit_in_flight(cx) {
                return;
            }
            s.detached_by_user_edit = true;
        }
        let pending = s.pending_commit.take().unwrap();
        let at = s.anchor_offset;
        let valid = pending.session_id == s.session_id
            && d.version == s.anchor_version
            && self.input.draft.read(cx).text.is_char_boundary(at);
        let detached = s.detached_by_user_edit;
        self.composer.continuation.voice = None;
        if detached {
            self.composer.continuation.recognized = Some(pending.text);
        } else if valid {
            self.input.draft.update(cx, |e, cx| {
                e.restore_composer_caret(at);
                e.complete_word(at..at, &pending.text, cx);
            });
        }
        cx.notify();
    }

    pub(crate) fn voice_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let st = ConversationStyle::resolve(&self.skin);
        let l = self.strip_locale;
        let mut row = div()
            .h(px(28.))
            .border(px(0.5))
            .border_color(rgba(st.border_l1))
            .flex()
            .items_center()
            .gap(px(6.))
            .mx(px(10.))
            .px(px(8.))
            .rounded(px(999.))
            .bg(rgba(st.selector_bg))
            .text_color(rgba(st.secondary))
            .text_size(px(12.))
            .on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default());
        row.style().align_self = Some(AlignSelf::FlexStart);
        if self.composer.continuation.recognized.is_some() {
            return Some(
                row.child(
                    Button::new("voice-copy")
                        .debug_selector(|| "voice-copy".into())
                        .small()
                        .ghost()
                        .label(l.text("复制识别全文", "Copy transcript"))
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(text) = v.composer.continuation.recognized.take() {
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                            }
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("voice-ignore")
                        .debug_selector(|| "voice-ignore".into())
                        .small()
                        .ghost()
                        .label(l.text("忽略", "Dismiss"))
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.composer.continuation.recognized = None;
                            cx.notify();
                        })),
                ),
            );
        }
        let s = self.composer.continuation.voice.as_ref()?;
        let elapsed = s.started.map_or(0, |t| t.elapsed().as_secs().min(60));
        let label = match s.phase {
            Phase::Authorizing => l.text("正在授权…", "Authorizing…").to_string(),
            Phase::Recording => format!("{:02}:{:02}", elapsed / 60, elapsed % 60),
            Phase::Finishing => l.text("整理尾字…", "Finishing…").to_string(),
        };
        let dot = div().size(px(7.)).rounded_full().bg(rgba(st.warning));
        let dot = if s.phase == Phase::Recording {
            dot.with_animation(
                "voice-pulse",
                Animation::new(Duration::from_millis(1400)).repeat(),
                |dot, t| dot.opacity(0.7 + 0.3 * (t * std::f32::consts::TAU).cos()),
            )
            .into_any_element()
        } else {
            dot.into_any_element()
        };
        Some(
            row.debug_selector(|| "voice-bar".into())
                .child(dot)
                .child(label)
                .child(
                    Button::new("voice-switch")
                        .debug_selector(|| "voice-switch".into())
                        .small()
                        .ghost()
                        .label(if s.english {
                            "EN ⇄ 普通话"
                        } else {
                            "普通话 ⇄ EN"
                        })
                        .on_click(cx.listener(|v, _, w, cx| v.switch_voice(w, cx))),
                )
                .when(s.phase != Phase::Finishing, |r| {
                    r.child(
                        Button::new("voice-stop")
                            .debug_selector(|| "voice-stop".into())
                            .small()
                            .ghost()
                            .label(if s.phase == Phase::Recording {
                                l.text("■ 停止", "■ Stop")
                            } else {
                                l.text("取消", "Cancel")
                            })
                            .on_click(cx.listener(|v, _, _, cx| v.stop_voice(cx))),
                    )
                }),
        )
    }
}
