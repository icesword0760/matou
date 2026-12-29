use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Icon, IconName, Sizable,
    button::{Button, ButtonCustomVariant, ButtonVariants},
};
use matou_native_runtime::conversation::{
    EngineState, SendDestination, SendInput, SendIntent, SendReceipt, WorkerCommand,
};

use matou_native_runtime::protocol::{ConversationAction, ConversationDraft, DraftEdit};

use crate::{
    conversation_skin,
    conversation_style::ConversationStyle,
    conversation_view::ConversationView,
    rename_input::RenameInput,
    skin_engine::ResolvedSkin,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputState {
    Idle,
    Sending,
    Running,
    WaitingAnswer,
    Stopped,
    DeliveryUnknown,
}

struct PendingEdit {
    during_send: bool,
    intervening_snapshot: bool,
    id: u64,
    version: u64,
    fingerprint: u64,
    same_text: bool,
    batch: Vec<(DraftEdit, String)>,
}

fn fingerprint(text: &str) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    text.hash(&mut hash);
    hash.finish()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reconnect {
    Clear,
    WaitingForReady,
    UnknownDraftOwner,
}

// The clicked question is available before the runtime has saved its
// continuation. Keep edits local until the matching draft is acknowledged.
struct HistoryEdit {
    original: String,
    previous: RenameInput,
    confirmed: bool,
}

// A zero-width journal marker. Only paint and hit testing see the extra
// bytes. Dropping the recording invalidates even a retained history editor.
pub(crate) struct VoicePreview {
    pub owner: std::rc::Weak<()>,
    pub offset: usize,
    pub version: u64,
    pub text: String,
    pub color: u32,
    pub selection: Option<std::ops::Range<usize>>,
}

impl VoicePreview {
    pub fn rebase(&mut self, range: std::ops::Range<usize>, inserted: usize) -> bool {
        self.selection = None;
        if range.end <= self.offset {
            self.offset = self.offset - range.len() + inserted;
        } else if range.start < self.offset {
            return false;
        }
        true
    }
}

pub(super) struct ConversationInput {
    pub(super) draft: Entity<RenameInput>,
    pub(super) focus: FocusHandle,
    pub(super) state: InputState,
    pending: Option<std::rc::Rc<str>>,
    notice: Option<&'static str>,
    stopping: bool,
    pub(crate) authority: Option<ConversationDraft>,
    pending_edit: Option<PendingEdit>,
    history_edit: Option<Box<HistoryEdit>>,
    echoes_id: bool,
    conflict: bool,
    reported_composing: Option<bool>,
    awaiting_snapshot: bool,
    retired_generation: Option<String>,
    // Inspect and worker Ready can each rotate the draft generation.
    disconnected_generation: Option<String>,
    session: Option<(matou_native_runtime::conversation::ProviderId, String)>,
    reconnect: Reconnect,
}

impl ConversationInput {
    pub(super) fn new(skin: &ResolvedSkin, cx: &mut Context<ConversationView>) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let draft = Self::editor(String::new(), focus.clone(), skin, None, cx);
        Self {
            draft,
            focus,
            state: InputState::Stopped,
            pending: None,
            notice: None,
            stopping: false,
            authority: None,
            pending_edit: None,
            history_edit: None,
            echoes_id: false,
            conflict: false,
            reported_composing: Some(false),
            awaiting_snapshot: false,
            retired_generation: None,
            disconnected_generation: None,
            session: None,
            reconnect: Reconnect::Clear,
        }
    }

    fn draft_editor(
        text: String,
        focus: FocusHandle,
        skin: &ResolvedSkin,
        previous: Option<&Entity<RenameInput>>,
        cx: &mut Context<RenameInput>,
    ) -> RenameInput {
        let mut editor = RenameInput::instructions(text, focus, cx);
        editor.position_composer(previous.map(|old| old.read(cx)));
        editor.journal = Some(Default::default());
        editor.set_inline_document_layout(px(4.));
        editor.set_document_typography(px(14.), px(24.));
        editor.set_composer_skin(skin);
        editor
    }

    pub(crate) fn loading_history_edit(&self) -> bool {
        self.history_edit.is_some()
    }

    pub(crate) fn begin_history_edit(
        &mut self,
        original: String,
        engine: EngineState,
        skin: &ResolvedSkin,
        cx: &mut App,
    ) -> bool {
        if self.authority.is_none() || !self.available(engine, true, cx) {
            return false;
        }
        // Keep the mounted entity: key and IME events already queued for it
        // must edit the new question even before the next frame is drawn.
        let previous = self.draft.update(cx, |editor, cx| {
            let fresh = Self::draft_editor(original.clone(), self.focus.clone(), skin, None, cx);
            cx.notify();
            std::mem::replace(editor, fresh)
        });
        self.history_edit = Some(Box::new(HistoryEdit {
            original,
            previous,
            confirmed: false,
        }));
        true
    }

    pub(crate) fn confirm_history_edit(&mut self) {
        if let Some(edit) = &mut self.history_edit {
            edit.confirmed = true;
        }
    }

    pub(crate) fn abort_history_edit(&mut self, cx: &mut App) {
        let Some(edit) = self.history_edit.take() else { return };
        let local = self.draft.read(cx);
        if local.text == edit.original && !local.composing() {
            self.draft.update(cx, |editor, cx| {
                *editor = edit.previous;
                cx.notify();
            });
        } else {
            // Keep both the user's new text and the last confirmed draft.
            // Only the user can choose which one to keep after a failed cut.
            self.conflict = true;
        }
    }

    fn editor(
        text: String,
        focus: FocusHandle,
        skin: &ResolvedSkin,
        previous: Option<&Entity<RenameInput>>,
        cx: &mut Context<ConversationView>,
    ) -> Entity<RenameInput> {
        let draft = cx.new(|cx| Self::draft_editor(text, focus, skin, previous, cx));
        cx.observe(&draft, |view, editor, cx| {
            if view.input.draft == editor {
                view.composer_edited(cx);
                sync_editor(view, cx);
                cx.notify();
            }
        })
        .detach();
        draft
    }

    pub(super) fn disconnected(&mut self, cx: &mut App) {
        self.abort_history_edit(cx);
        self.disconnected_generation = self.authority.as_ref().map(|d| d.generation.clone());
        // An empty card can establish its first identity. Existing input with
        // no observed source cannot be attributed to the next session.
        let local = self.draft.read(cx);
        self.reconnect = if self.session.is_none() && (!local.text.is_empty()
            || local.composing() || self.pending_edit.is_some() || self.pending.is_some()
            || self.authority.as_ref().is_some_and(|d| !d.text.is_empty()))
        {
            Reconnect::UnknownDraftOwner
        } else {
            Reconnect::WaitingForReady
        };
        self.fail_send(EngineState::Recovering, None);
        self.awaiting_snapshot = true;
        self.reported_composing = None;
        self.echoes_id = false;
    }

    // Only the view can validate card, history binding and event ordering.
    // Return true once when queued edits may resume.
    pub(super) fn observe_ready(&mut self, meta: &matou_native_runtime::conversation::EventMeta) -> bool {
        if meta.session_id.is_empty() || self.reconnect == Reconnect::UnknownDraftOwner {
            return false;
        }
        let target = (meta.provider, meta.session_id.clone());
        let resuming = self.reconnect == Reconnect::WaitingForReady;
        if resuming && self.session.as_ref().is_some_and(|original| *original != target) {
            return false;
        }
        self.session = Some(target);
        self.reconnect = Reconnect::Clear;
        resuming
    }

    pub(super) fn accept_draft(
        &mut self,
        draft: ConversationDraft,
        edited: Option<(bool, Option<u64>)>,
        skin: &ResolvedSkin,
        cx: &mut Context<ConversationView>,
    ) {
        if edited.is_none()
            && let Some(edit) = &self.history_edit
        {
            if let Some(current) = &self.authority
                && current.generation == draft.generation
            {
                if draft.version <= current.version {
                    return;
                }
                if edit.confirmed
                    && current.version.checked_add(1) == Some(draft.version)
                    && edit.original == draft.text
                {
                    // The mounted editor already has this base, plus any
                    // typing, paste or composition since accepting the preview.
                    self.history_edit = None;
                    self.authority = Some(draft);
                    return;
                }
            }
            self.abort_history_edit(cx);
        }
        let (local_text, local_composing) = {
            let local = self.draft.read(cx);
            (local.text.clone(), local.composing())
        };
        let dirty = self
            .draft
            .read(cx)
            .journal
            .as_ref()
            .is_some_and(|j| j.overflow || !j.pending.is_empty());
        if let Some(current) = &self.authority {
            let changed_generation = current.generation != draft.generation;
            if let Some((accepted, request_id)) = edited {
                let Some(sent) = &self.pending_edit else { return };
                if self.awaiting_snapshot { return; }
                if let Some(id) = request_id {
                    if sent.id != id { return; }
                } else if self.echoes_id || changed_generation || sent.intervening_snapshot {
                    return;
                }
                if draft.is_older_than(current) { return; }
                if accepted {
                    // Only a legacy peer can accept a same-text edit at base version.
                    let legacy = request_id.is_none() && sent.same_text && current.version == draft.version;
                    let expected = if sent.intervening_snapshot {
                        current.version.checked_add(2)
                    } else {
                        Some(sent.version)
                    };
                    if changed_generation || (!legacy && expected != Some(draft.version))
                        || sent.fingerprint != fingerprint(&draft.text)
                    {
                        return;
                    }
                } else {
                    self.reported_composing = None;
                }
                // Only a matched acknowledgement proves that the local
                // journal marker belongs to this new authority version.
                if self.draft.read(cx).journal.as_ref().is_some_and(|j| j.voice.is_some()) {
                    self.draft.update(cx, |e, _| {
                        if let Some(j) = &mut e.journal && let Some(span) = &mut j.voice {
                            if accepted && !j.overflow && span.version == current.version {
                                span.version = draft.version;
                            } else {
                                j.voice = None;
                            }
                        }
                    });
                }
                self.echoes_id |= request_id.is_some();
                self.pending_edit = None;
                self.conflict = !accepted;
            } else {
                if changed_generation && self.disconnected_generation.as_ref() == Some(&draft.generation) {
                    return;
                }
                if draft.is_older_than(current)
                    || self.retired_generation.as_ref() == Some(&draft.generation) {
                    return;
                }
                let after_disconnect = std::mem::take(&mut self.awaiting_snapshot);
                if !changed_generation && current.version == draft.version && current.text == draft.text {
                    if after_disconnect {
                        if let Some(sent) = self.pending_edit.take() {
                            self.draft.update(cx, |editor, _| {
                                editor.journal.as_mut().unwrap().retry(sent.batch);
                            });
                        }
                        // Inspect has no composing field. Reassert either state.
                        self.reported_composing = None;
                    }
                    return;
                }
                // A send can advance the owner by one while our edit is on
                // the pipe. Only its correlated reply can distinguish the
                // owner's clear from an external write. Keep the editor and
                // its original journal base intact until that decision.
                if !after_disconnect && !changed_generation
                    && current.version.checked_add(1) == Some(draft.version)
                    && let Some(sent) = self.pending_edit.as_mut().filter(|p| p.during_send)
                {
                    sent.intervening_snapshot = true;
                    return;
                }
                // Attachment confirmation or removal bumps draft.version without
                // changing base text (or strips only the confirmed @token). Keep
                // active typing / IME composition intact instead of flagging conflict.
                if !after_disconnect
                    && !changed_generation
                    && !self.conflict
                    && draft.version > current.version
                {
                    if draft.text == current.text {
                        if let Some(sent) = self.pending_edit.take() {
                            self.draft.update(cx, |editor, _| {
                                editor.journal.as_mut().unwrap().retry(sent.batch);
                            });
                            self.reported_composing = None;
                        }
                        self.awaiting_snapshot = false;
                        self.authority = Some(draft);
                        return;
                    }
                    if draft.text.len() < current.text.len()
                        && (self.pending_edit.is_some()
                            || dirty
                            || local_composing
                            || current.text != local_text)
                    {
                        let base_before = current.text.clone();
                        let base_after = draft.text.clone();
                        let in_flight = self
                            .pending_edit
                            .as_ref()
                            .map(|sent| sent.batch.clone())
                            .unwrap_or_default();
                        let rebased = self.draft.update(cx, |editor, cx| {
                            editor.rebase_server_deletion(&base_before, &base_after, &in_flight, cx)
                        });
                        if rebased {
                            self.pending_edit = None;
                            self.reported_composing = None;
                            self.awaiting_snapshot = false;
                            self.authority = Some(draft);
                            return;
                        }
                    }
                }
                if changed_generation {
                    self.reported_composing = Some(false);
                    self.echoes_id = false;
                }
                // Acknowledged edits can still be unsent. A replacement owner
                // has no authority to erase them or revive a cleared editor.
                if (after_disconnect && draft.text != local_text)
                    || self.conflict || self.pending_edit.is_some() || dirty
                    || local_composing || current.text != local_text
                {
                    self.pending_edit = None;
                    self.conflict = true;
                } else {
                    self.draft = Self::editor(
                        draft.text.clone(), self.focus.clone(), skin,
                        (!changed_generation).then_some(&self.draft), cx,
                    );
                    self.conflict = false;
                }
            }
            if changed_generation {
                self.retired_generation = Some(current.generation.clone());
            }
        } else if edited.is_some() {
            return;
        } else if dirty || local_composing {
            self.conflict = !draft.text.is_empty();
        } else if draft.text != local_text {
            self.draft = Self::editor(draft.text.clone(), self.focus.clone(), skin, None, cx);
        }
        self.awaiting_snapshot = false;
        self.authority = Some(draft);
    }

    pub(super) fn set_skin(&self, skin: &ResolvedSkin, cx: &mut App) {
        self.draft.update(cx, |editor, cx| {
            editor.set_composer_skin(skin);
            cx.notify();
        });
    }

    pub(super) fn awaiting_receipt(&self) -> bool {
        self.pending.is_some()
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn voice_edit_in_flight(&self, cx: &App) -> bool {
        !self.conflict
            && self.reconnect == Reconnect::Clear
            && !self.awaiting_snapshot
            && (self.pending_edit.is_some()
                || self
                    .draft
                    .read(cx)
                    .journal
                    .as_ref()
                    .is_some_and(|j| !j.overflow && !j.pending.is_empty()))
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn voice_stable(&self, cx: &App) -> bool {
        self.pending_edit.is_none()
            && !self.conflict
            && self.reconnect == Reconnect::Clear
            && !self.awaiting_snapshot
            && self.history_edit.is_none()
            && self.pending.is_none()
            && self
                .draft
                .read(cx)
                .journal
                .as_ref()
                .is_some_and(|j| !j.overflow && j.pending.is_empty())
            && self
                .authority
                .as_ref()
                .is_some_and(|d| d.text == self.draft.read(cx).text)
    }

    pub(super) fn composing(&self, cx: &App) -> bool {
        self.draft.read(cx).composing()
    }

    fn available(&self, engine: EngineState, allow_empty: bool, cx: &App) -> bool {
        self.pending.is_none()
            && self.history_edit.is_none()
            && self.pending_edit.is_none()
            && self.reconnect == Reconnect::Clear
            && !self.awaiting_snapshot
            && (self.authority.is_none() || self.draft.read(cx).journal.as_ref()
                .is_none_or(|j| !j.overflow && j.pending.is_empty()))
            && !self.conflict
            && self
                .authority
                .as_ref()
                .is_none_or(|draft| draft.text == self.draft.read(cx).text)
            && !self.stopping
            && matches!(engine, EngineState::Ready { .. })
            && !self.composing(cx)
            && (allow_empty || !self.draft.read(cx).text.trim().is_empty())
    }

    pub(super) fn sync_engine(&mut self, engine: EngineState) {
        self.stopping = engine == EngineState::Stopping;
        self.state = if self.pending.is_some() {
            InputState::Sending
        } else if matches!(engine, EngineState::Ready { .. }) && self.notice == Some("送达未确认")
        {
            InputState::DeliveryUnknown
        } else {
            match engine {
                EngineState::Ready { waiting: true, .. } => InputState::WaitingAnswer,
                EngineState::Ready { idle: false, .. } => InputState::Running,
                EngineState::Ready { idle: true, .. } => InputState::Idle,
                _ => InputState::Stopped,
            }
        };
    }

    pub(super) fn receipt(&mut self, receipt: SendReceipt, engine: EngineState, cx: &mut App) {
        let Some(sent) = self.pending.take() else {
            return;
        };
        self.notice = match (receipt.accepted, receipt.destination) {
            (false, _) => Some("送达未确认"),
            (true, SendDestination::NextTurn) => Some("已排队到下一回合"),
            (true, SendDestination::CurrentTurn) => Some("已插话"),
            (true, SendDestination::NewTurn) => None,
        };
        if self.authority.is_none()
            && receipt.accepted
            && self.draft.read(cx).text == sent.as_ref()
            && !self.composing(cx)
        {
            self.draft.update(cx, |editor, cx| editor.clear(cx));
        }
        self.sync_engine(engine);
    }

    pub(super) fn fail_send(&mut self, engine: EngineState, notice: Option<&'static str>) -> bool {
        if self.pending.take().is_none() {
            return false;
        }
        self.notice = Some(notice.unwrap_or("送达未确认"));
        self.sync_engine(engine);
        true
    }
}

pub(super) fn sync_editor(view: &mut ConversationView, cx: &mut Context<ConversationView>) {
    #[cfg(target_os="macos")]
    view.reconcile_voice(cx);
    let input = &mut view.input;
    let (Some(send), Some(authority)) = (&view.send_action, &mut input.authority) else {
        return;
    };
    if input.reconnect != Reconnect::Clear
        || input.awaiting_snapshot
        || input.history_edit.is_some()
        || input.pending_edit.is_some()
        || input.conflict
    {
        return;
    }
    let editor = input.draft.read(cx);
    let composing = editor.composing();
    let journal = editor.journal.as_ref().unwrap();
    if journal.overflow {
        input.conflict = true;
        return;
    }
    let mut ops = Vec::new();
    let mut cost = 0;
    // Track each earlier insertion once per subsequent operation.
    let mut spans: Vec<std::ops::Range<usize>> = Vec::new();
    for (op, _) in journal.pending.iter().take(DraftEdit::LIMIT) {
        if let DraftEdit::Replace { start, end, insert, .. } = *op {
            cost += end - start + insert;
            if cost > 128 * 1024 { break; }
            if spans.iter_mut().any(|span| {
                if end <= span.start {
                    span.start = span.start - end + start + insert;
                    span.end = span.end - end + start + insert;
                    false
                } else {
                    start < span.end
                }
            }) { break; }
            if insert > 0 { spans.push(start..start + insert); }
        } else {
            if ops.is_empty() { ops.push(op.clone()); }
            break;
        }
        ops.push(op.clone());
    }
    if ops.is_empty() && !journal.pending.is_empty() {
        input.conflict = true;
        return;
    }
    let presentation = if composing || ops.len() != journal.pending.len() {
        let mut current = authority.view.clone();
        current.caret = None;
        if let Some(choice) = &mut current.choice { choice.token = None; }
        current
    } else {
        view.composer.draft_view(editor)
    };
    if ops.is_empty() && Some(composing) == input.reported_composing
        && (composing || editor.text == authority.text) {
        if !composing && authority.view != presentation && presentation.fits(&editor.text) {
            if send(ConversationAction::SetDraftView {
                generation: authority.generation.clone(),
                version: authority.version,
                view: presentation.clone(),
            }) {
                authority.view = presentation;
            } else {
                input.notice = Some("会话已断开，草稿已保留");
            }
        }
        return;
    }
    let text = if !composing && ops.len() == journal.pending.len() {
        editor.text.clone()
    } else {
        let mut body = authority.text.clone();
        for (op, value) in journal.pending.iter().take(ops.len()) {
            if let DraftEdit::Replace { start, end, .. } = *op {
                if body.get(start..end).is_none() {
                    input.conflict = true;
                    return;
                }
                body.replace_range(start..end, value);
            } else {
                body.clone_from(value);
            }
        }
        body
    };
    let count = ops.len();
    let same_text = text == authority.text;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_EDIT: AtomicU64 = AtomicU64::new(1);
    let mut pending = PendingEdit {
        during_send: input.pending.is_some() && (count > 0 || composing),
        intervening_snapshot: false,
        batch: Vec::new(),
        id: NEXT_EDIT.fetch_add(1, Ordering::Relaxed),
        version: authority.version.saturating_add(u64::from(count > 0 || !same_text)),
        fingerprint: fingerprint(&text),
        same_text,
    };
    if send(ConversationAction::EditDraft {
        view: presentation,
        request_id: Some(pending.id),
        generation: authority.generation.clone(),
        version: authority.version,
        edits: (count > 0 || same_text).then_some(ops),
        text,
        composing,
    }) {
        pending.batch = input.draft.update(cx, |editor, _| {
            editor.journal.as_mut().unwrap().take(count)
        });
        input.pending_edit = Some(pending);
        input.reported_composing = Some(composing);
    } else {
        input.notice = Some("会话已断开，草稿已保留");
    }
}

fn active_intent(view: &ConversationView) -> Option<SendIntent> {
    let running = matches!(
        view.engine,
        EngineState::Ready {
            root_running: true,
            ..
        }
    );
    if let Some(profile) = view.provider {
        profile.send_intent(running).ok()
    } else {
        Some(if running {
            SendIntent::QueueNext
        } else {
            SendIntent::NewTurn
        })
    }
}

pub(super) fn send(view: &mut ConversationView, cx: &mut Context<ConversationView>) {
    submit(view, None, cx);
}

pub(crate) fn submit(
    view: &mut ConversationView,
    bound: Option<crate::conversation_view::composer::Submit>,
    cx: &mut Context<ConversationView>,
) {
    let engine = view.engine;
    if !view.can_submit_operation(bound.as_ref()) || !view.input.available(engine, bound.is_some() || view.composer.has_selection(), cx) || view.request_in_flight.is_some() {
        return;
    }
    let text = view.input.draft.read(cx).text.clone();
    let intent = active_intent(view);
    if intent.is_none() && !bound.as_ref().is_some_and(|op| op.pauses_goal()) { return; }
    if view.provider.is_some() && matches!(engine, EngineState::Ready { waiting: true, .. }) {
        return;
    }
    if bound.is_none() && view.route_composer(&text, cx) {
        return;
    }
    if bound.is_some() && view.send_action.is_none() { return; }
    let sent = if let Some(send) = &view.send_action {
        view.input.authority.as_ref().is_some_and(|draft| {
            send(ConversationAction::SubmitDraft {
                operation: bound.clone(),
                generation: draft.generation.clone(),
                version: draft.version,
            })
        })
    } else {
        view.send_command.as_ref().zip(intent).is_some_and(|(send, intent)| {
            send(WorkerCommand::Send(SendInput {
                text: text.clone(),
                attachments: Vec::new(),
                intent,
            }))
        })
    };
    if sent {
        // A bound operation has its own correlated result. A generic text
        // receipt cannot settle it or keep the editor locked after reconnect.
        if bound.is_none() {
            let submitted: std::rc::Rc<str> = text.into();
            if view.input.authority.is_some() {
                view.input.draft.update(cx, |e,_| e.submitted = Some(std::rc::Rc::downgrade(&submitted)));
            }
            view.input.pending = Some(submitted);
        }
        view.composer_submitted(bound);
        view.input.notice = None;
        view.input.sync_engine(engine);
    } else {
        view.input.notice = Some(view.strip_locale.text("会话已断开，草稿已保留", "Disconnected. Draft kept."));
    }
    cx.notify();
}

fn resolve_draft_conflict(view: &mut ConversationView, keep: bool, cx: &mut Context<ConversationView>) {
    if keep {
        view.input.draft.update(cx, |editor, _| editor.keep_local_draft());
    } else if let Some(draft) = &view.input.authority {
        view.input.draft = ConversationInput::editor(
            draft.text.clone(), view.input.focus.clone(), &view.skin, None, cx,
        );
        // A rejected oversized confirmation never unlocked the owner.
        view.input.reported_composing = None;
    }
    view.input.conflict = false;
    sync_editor(view, cx);
    cx.notify();
}

pub(super) fn render(view: &ConversationView, window: &Window, cx: &mut Context<ConversationView>) -> Div {
    let locale = view.strip_locale;
    let notice = view.input.notice.map(|msg| match msg {
        "未发送：指令当前不可用，草稿已保留" => locale.text(msg, "Not sent: command unavailable. Draft kept."),
        "未发送：草稿超出 64 KB 上限，草稿已保留" => locale.text(msg, "Not sent: draft exceeds 64 KB limit. Draft kept."),
        "未发送：请检查行首斜杠指令或参数，草稿已保留" => locale.text(msg, "Not sent: check slash command or line-start /token. Draft kept."),
        "未发送：请检查未解析的 @引用、$技能或未闭合注释，草稿已保留" => locale.text(msg, "Not sent: check unresolved @reference, $skill, or unclosed /* comment. Draft kept."),
        "未发送，请检查指令或引用，草稿已保留" => locale.text(msg,"Not sent. Check commands or references. Draft kept."),
        "送达未确认" => locale.text(msg, "Delivery unconfirmed"),
        "已排队到下一回合" => locale.text(msg, "Queued for the next turn"),
        "已插话" => locale.text(msg, "Sent to the current turn"),
        "会话已断开，草稿已保留" => locale.text(msg, "Disconnected. Draft kept."),
        "请先处理待答请求，草稿已保留" => locale.text(msg, "Respond to the request first. Draft kept."),
        _ => msg,
    });
    let text_inset = px(14.);
    let key = format!("conversation-input:{:?}", cx.entity_id());
    let style = ConversationStyle::resolve(&view.skin);
    let intent = active_intent(view);
    let waiting =
        view.provider.is_some() && matches!(view.engine, EngineState::Ready { waiting: true, .. });
    let send_enabled = intent.is_some() && view.composer_can_send()
        && !waiting
        && view.input.available(view.engine, view.composer.has_selection(), cx)
        && view.request_in_flight.is_none();
    let busy_reason = view
        .provider
        .filter(|_| {
            matches!(
                view.engine,
                EngineState::Ready {
                    root_running: true,
                    waiting: false,
                    ..
                }
            )
        })
        .map(|profile| {
            if view.response_retry.is_some() {
                (locale.text("正在重试，无需重发", "Retrying automatically"),
                 locale.text("当前回复中断，正在重试。新草稿不会一起发送。可点停止结束本轮。",
                             "Retrying the interrupted response. Your new draft stays here. Use Stop to end this turn."))
            } else if profile.active_input.is_none() || view.composer_turn_blocked() {
                (locale.text("本轮结束后可发送", "Send after this turn"),
                 locale.text("输入普通文字后可以排到下一轮。也可以保留草稿，稍后再发。",
                             "Use Queue next for plain text or keep your draft and send later."))
            } else {
                (locale.text("可补充到当前回合", "Send to this turn"),
                 locale.text("直接发送会补充到当前回合。要稍后发送，请选「排到下一轮」。",
                             "Send now to steer this turn, or use Queue next."))
            }
        });
    let quiet_reconnecting = view.quiet_reconnecting_elapsed();
    // A receipt must not displace a pending request or an operation failure.
    let receipt = matches!(view.input.notice, Some("已排队到下一回合" | "已插话"));
    let feedback = view.composer_message(notice.filter(|_| !receipt), busy_reason.is_some())
        .or_else(|| notice.map(str::to_owned));
    let engine_busy = matches!(view.engine, EngineState::Ready { idle: false, .. });
    let resume_available = view.engine == EngineState::Stopped && view.retry.is_some();
    let show_reconnect_pill =
        quiet_reconnecting.is_some() && !(engine_busy || view.input.stopping) && !resume_available;
    let trailing_actions = usize::from(engine_busy || view.input.stopping)
        + usize::from(show_reconnect_pill || intent.is_some());
    let stop_enabled = engine_busy && !view.input.stopping && view.composer_can_stop();
    let conflict = view.input.conflict.then(|| {
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .pb(px(6.))
            .text_size(px(12.))
            .line_height(px(18.))
            .text_color(rgba(style.secondary))
            .child(locale.text("同一张卡的草稿刚刚更新", "Draft updated"))
            .child(
                Button::new(("conversation-draft-keep", cx.entity_id()))
                    .small()
                    .child(locale.text("保留我的输入", "Keep mine"))
                    .on_click(cx.listener(|view, _, _, cx| resolve_draft_conflict(view, true, cx))),
            )
            .child(
                Button::new(("conversation-draft-received", cx.entity_id()))
                    .small()
                    .child(locale.text("使用收到的草稿", "Use update"))
                    .on_click(cx.listener(|view, _, _, cx| resolve_draft_conflict(view, false, cx))),
            )
    });
    let hint = match view.input.state {
        InputState::WaitingAnswer => locale.text("等待回答", "Waiting for an answer"),
        InputState::Running => busy_reason.map_or(locale.text("正在处理", "Working"), |r| r.0),
        InputState::Sending => locale.text("正在发送…", "Sending…"),
        InputState::Stopped if view.input.stopping => locale.text("正在停止…", "Stopping…"),
        InputState::Stopped => "",
        _ => view.composer_menu_hint().unwrap_or_else(|| {
            view.preferences.hint(locale)
        }),
    };
    let send_style = ButtonCustomVariant::new(cx)
        .color(rgba(style.send_bg).into())
        .foreground(rgba(style.send_fg).into())
        .border(rgba(0x00000000).into())
        .hover(rgba(style.send_hover).into())
        .active(rgba(style.send_hover).into())
        .shadow(false);
    let send_button = Button::new(SharedString::from(format!("{key}:send")))
        .with_size(px(34.))
        .w(px(34.))
        .h(px(34.))
        .rounded(px(999.))
        .custom(send_style)
        .tooltip(if intent == Some(SendIntent::SteerCurrent) {
            locale.text("补充到当前回合", "Send to current turn")
        } else {
            locale.text("发送", "Send")
        })
        .opacity(if send_enabled { 1.0 } else { 0.4 })
        .cursor(if send_enabled {
            CursorStyle::PointingHand
        } else {
            CursorStyle::Arrow
        })
        .child(
            Icon::new(IconName::ArrowUp)
                .with_size(px(16.))
                .text_color(rgba(style.send_fg)),
        )
        .on_click(cx.listener(move |view, _, _, cx| {
            if send_enabled {
                send(view, cx);
            }
        }));
    let reconnecting_pill = quiet_reconnecting.filter(|_| show_reconnect_pill).map(|elapsed| {
        let pulse = (elapsed * std::f32::consts::TAU / 1.5).sin() * 0.5 + 0.5;
        let accent: Hsla = rgba(style.send_bg).into();
        div()
            .id(("conversation-reconnecting-pill", cx.entity_id()))
            .debug_selector(|| "conversation-reconnecting-pill".into())
            .flex_none()
            .h(px(34.))
            .px(px(11.))
            .rounded(px(999.))
            .bg(accent.opacity(0.10))
            .border(px(0.5))
            .border_color(accent.opacity(0.32))
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .size(px(6.5))
                    .rounded(px(999.))
                    .bg(accent.opacity(0.38 + 0.62 * pulse)),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgba(style.secondary))
                    .child(locale.text("连接中…", "Connecting…")),
            )
    });
    let resume = resume_available.then(|| {
        Button::new(("resume-conversation", cx.entity_id()))
            .debug_selector(|| "conversation-resume".into())
            .with_size(px(28.))
            .outline()
            .border_color(rgba(style.border_l3))
            .text_color(rgba(style.secondary))
            .child(conversation_skin::label(locale.text("恢复会话", "Resume"), style.secondary))
            .on_click(cx.listener(|view, _, _, _| {
                if view.engine == EngineState::Stopped
                    && let Some(retry) = &view.retry
                {
                    retry();
                }
            }))
    });
    let stop_button = Button::new(SharedString::from(format!("{key}:stop")))
        .debug_selector(|| "conversation-stop".into())
        .with_size(px(34.))
        .size(px(34.))
        .rounded(px(999.))
        .custom(send_style)
        .when(!stop_enabled, |button| {
            // Override the component's disabled tint before dimming the entire circle.
            button.bg(rgba(style.send_bg)).border_color(rgba(0)).opacity(0.4)
        })
        .tooltip(if view.input.stopping {
            locale.text("正在停止", "Stopping")
        } else {
            locale.text("停止当前轮", "Stop this turn")
        })
        .child(div().size(px(10.)).rounded(px(3.)).bg(rgba(style.send_fg)))
        .disabled(!stop_enabled)
        .on_click(cx.listener(|view, _, _, cx| {
            if view.input.stopping || !matches!(view.engine, EngineState::Ready { idle: false, .. })
            {
                return;
            }
            if view.route_composer_stop(cx).unwrap_or_else(|| view
                .send_command
                .as_ref()
                .is_some_and(|send| send(WorkerCommand::Stop)))
            {
                view.input.stopping = true;
            }
            cx.notify();
        }));

    let usage = view
        .usage
        .and_then(|u| u.label(view.strip_locale.text("上下文", "Context")))
        .map(|label| {
            div()
                .id(("conversation-usage-pill", cx.entity_id()))
                .px(px(8.))
                .py(px(1.))
                .debug_selector(|| "conversation-usage-pill".into())
                .flex_none()
                .rounded(px(999.))
                .border(px(0.5))
                .border_color(rgba(style.border_l3))
                .text_size(px(style.meta_size))
                .line_height(px(style.meta_line_height))
                .text_color(rgba(style.tertiary))
                .hover(|style_ref| style_ref.bg(rgba(style.hover)))
                .child(label)
        });

    let surface=div()
        .debug_selector(|| "conversation-input".into())
        .flex()
        .flex_col()
        .items_center()
        .min_w_0()
        .pb(px(4.))
        .px(px(crate::conversation_style::COMPOSER_GUTTER))
        .children(conflict)
        .children(view.continuation_bar(cx))
        .children(view.goal_bar(cx))
        .children(view.queue_bar(cx))
        .child(
            div()
                .relative()
                .debug_selector(|| "conversation-input-card".into())
                .w_full()
                .max_w(px(style.composer_width))
                .flex()
                .flex_col()
                .gap(px(style.input_gap))
                .pt(px(style.input_top_padding))
                .rounded(px(style.input_radius))
                .border(px(0.5))
                // GPUI paints the parent border after its children. A menu
                // covering the editor already has its own outline.
                .border_color(rgba(if view.composer_covers_input() { 0 } else { style.input_border }))
                .bg(rgba(style.input_bg))
                .shadow(style.soft_shadow())
                .children(view.composer_tray(cx))
                .child(
                    div()
                        .relative()
                        .debug_selector(|| "conversation-draft-area".into())
                        .min_h(px(36.))
                        .max_h(px(crate::conversation_style::COMPOSER_TEXT_MAX_HEIGHT))
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .pl(text_inset - px(4.))
                        .pr(px(4.))
                        .child(view.input.draft.clone())
                        .when(view.input.draft.read(cx).text.is_empty() && view.input.draft.read(cx).voice_span().is_none(), |editor| {
                            let (placeholder, color) = if quiet_reconnecting.is_some() {
                                (
                                    locale.text(
                                        "正在恢复会话连接，可先输入草稿…",
                                        "Reconnecting session — you can start typing a draft…",
                                    ),
                                    style.secondary,
                                )
                            } else {
                                (view.composer_placeholder(), style.caption)
                            };
                            editor.child(
                                div()
                                    .absolute()
                                    .left(text_inset)
                                    .right(text_inset)
                                    .truncate()
                                    .debug_selector(|| "conversation-placeholder".into())
                                    .top(px(4.))
                                    .text_size(px(14.))
                                    .line_height(px(24.))
                                    .text_color(rgba(color))
                                    .child(placeholder),
                            )
                        })
                        .capture_key_down(cx.listener(
                            |view, event: &KeyDownEvent, window, cx| {
                                if view.paste_material_image(event, window, cx) || view.composer_key(event, window, cx) { return; }
                                if event.keystroke.key != "enter" {
                                    return;
                                }
                                if view.input.composing(cx) {
                                    // Native input methods have already received the key. Do not
                                    // let a fallback key event replace the marked text with a newline.
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    return;
                                }
                                let mods=event.keystroke.modifiers;
                                let primary=if cfg!(target_os="macos"){mods.platform}else{mods.control};
                                if mods.shift || (view.preferences.modified_enter && !primary) {
                                    return;
                                }
                                // Keep a disabled send from falling through to the document editor's newline.
                                window.prevent_default();
                                cx.stop_propagation();
                                if !event.is_held {
                                    send(view, cx);
                                }
                            },
                        )),
                )
                .children(view.composer_cost(cx))
                .children(view.voice_bar(cx))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .min_w_0()
                        .px(px(8.))
                        .pt(px(2.))
                        .pb(px(6.))
                        .map(|row| {
                            #[cfg(feature = "conversation-fake")]
                            let row = row.children(view.render_fixture_commands(
                                view.skin.surface(crate::skin_engine::SurfaceRole::Document),
                                cx,
                            ));
                            row.children(view.composer_tools(cx))
                        })
                        .child(
                            div()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .ml_auto()
                                .gap(px(view.composer_control_gap()))
                                .children(view.composer_context_ring(window, cx))
                                .children(view.composer_model(window, trailing_actions, cx))
                                .when(engine_busy || view.input.stopping, |row| {
                                    row.child(stop_button)
                                })
                                .children(resume)
                                .children(reconnecting_pill)
                                .when(!show_reconnect_pill && intent.is_some(), |row| {
                                    row.child(
                                        div()
                                            .flex_none()
                                            .debug_selector(|| {
                                                if intent == Some(SendIntent::SteerCurrent) {
                                                    "conversation-steer"
                                                } else {
                                                    "conversation-send"
                                                }
                                                .into()
                                            })
                                            .child(send_button),
                                    )
                                }),
                        ),
                )
                .children(view.composer_context_popover(cx))
                .children(view.composer_menu(window, trailing_actions, cx)),
        )
        .child(
            div()
                .debug_selector(|| "conversation-input-hint".into())
                .w_full()
                .max_w(px(style.composer_width))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .pt(px(4.))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(style.meta_size))
                        .line_height(px(style.meta_line_height))
                        .text_color(rgba(style.tertiary))
                        .id(("conversation-hint", cx.entity_id()))
                        .map(|line| {
                            // Keep the action targets above the composer stationary.
                            // Every message shares the existing single-line status slot.
                            if let Some(message) = feedback {
                                line.debug_selector(|| "conversation-input-notice".into())
                                    .text_color(rgba(style.secondary))
                                    .child(message.clone())
                                    .tooltip(move |w, cx| wrapped_tooltip(message.clone(), px(320.), w, cx))
                            } else {
                                line.when_some(busy_reason, |line, (_, reason)| {
                                    line.debug_selector(|| "conversation-active-input-reason".into())
                                        .tooltip(move |w, cx| wrapped_tooltip(reason, px(320.), w, cx))
                                }).child(hint)
                            }
                        }),
                )
                .children(usage),
        );
    view.bind_material_drop(surface,cx)
}

struct WrappedTooltip {
    text: SharedString,
    max_width: Pixels,
}

impl Render for WrappedTooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_component::ActiveTheme;
        div().child(
            div()
                .debug_selector(|| "wrapped-tooltip-bubble".into())
                .font_family(cx.theme().font_family.clone())
                .m_3()
                .max_w(self.max_width)
                .bg(cx.theme().popover)
                .text_color(cx.theme().popover_foreground)
                .border_1()
                .border_color(cx.theme().border)
                .shadow_md()
                .rounded(px(6.))
                .py_1()
                .px_2()
                .text_sm()
                .line_height(px(18.))
                .whitespace_normal()
                .overflow_hidden()
                .child(
                    div()
                        .debug_selector(|| "wrapped-tooltip-text".into())
                        .w_full()
                        .whitespace_normal()
                        .child(self.text.clone()),
                ),
        )
    }
}

pub(crate) fn wrapped_tooltip(
    text: impl Into<SharedString>,
    max_width: Pixels,
    _: &mut Window,
    cx: &mut App,
) -> AnyView {
    let text = text.into();
    cx.new(|_| WrappedTooltip { text, max_width }).into()
}

#[cfg(test)]
mod style_tests {
    use super::*;
    use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};

    #[::core::prelude::v1::test]
    fn composer_button_icons_are_bundled() {
        use gpui_component::IconNamed;

        for icon in [IconName::Plus, IconName::ArrowUp] {
            let path = icon.path();
            assert!(crate::assets::NativeAssets.load(&path).unwrap().is_some(), "{path}");
        }
    }

    #[::core::prelude::v1::test]
    fn usage_projection_rejects_foreign_cards_and_stale_replay() {
        use matou_native_runtime::conversation::{
            ConversationEvent as C, EventEnvelope, EventMeta, ProviderId,
        };
        let mut app = TestAppContext::single();
        let view =
            app.new(|cx| ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx));
        view.update(&mut app, |view, cx| {
            view.composer.card = Some("card".into());
            let frame = |card: &str, sequence, event| EventEnvelope {
                meta: EventMeta {
                    provider: ProviderId::Antigravity,
                    card_id: card.into(),
                    session_id: "s".into(),
                    generation: 1,
                    sequence,
                },
                event,
            };
            let context = C::ContextUsageUpdated { used: 15, size: 90 };
            view.apply(frame("card", 1, context.clone()), cx);
            assert_eq!(
                view.usage.and_then(|u| u.label("上下文")).as_deref(),
                Some("上下文 15 / 90")
            );
            view.apply(
                frame(
                    "card",
                    2,
                    C::UsageUpdated {
                        input_tokens: 30,
                        output_tokens: 1,
                    },
                ),
                cx,
            );
            view.apply(frame("other", 3, context.clone()), cx);
            view.apply(frame("card", 1, context), cx);
            assert_eq!(view.usage.and_then(|u| u.label("上下文")).as_deref(), Some("31 tok"));
        });
    }

    #[::core::prelude::v1::test]
    fn compact_token_labels_match_the_stats_pill_scale() {
        assert_eq!(Usage::Tokens(120, 7).label("Context").as_deref(), Some("127 tok"));
        assert_eq!(Usage::Tokens(u64::MAX, 1).label("Context"), None);
        assert_eq!(
            Usage::Context(53_000, 200_000).label("Context").as_deref(),
            Some("Context 53.0K / 200.0K")
        );
        assert_eq!(Usage::Context(1, 0).label("Context"), None);
        assert_eq!(compact_tokens(0), "0");
        assert_eq!(compact_tokens(999), "999");
        assert_eq!(compact_tokens(1000), "1.0K");
        assert_eq!(compact_tokens(25_100), "25.1K");
    }

    #[::core::prelude::v1::test]
    fn composer_card_stays_within_the_reference_width_and_send_is_a_34px_circle() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.configure_provider(None);
            assert!(view.provider.is_none(), "ordinary shell has no fixture profile");
            view.usage = Some(Usage::Tokens(0, 0));
            view.engine = EngineState::Ready {
                idle: true,
                root_running: false,
                waiting: false,
                background_tasks: 0,
            };
            view.input.sync_engine(view.engine);
            view.input
                .draft
                .update(cx, |editor, _| editor.text = "测试发送按钮".into());
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(900.), px(700.)));
        visual.update(|window, cx| window.draw(cx).clear());
        assert!(visual.debug_bounds("conversation-command-menu").is_none());
        assert!(visual.debug_bounds("conversation-usage-pill").is_none());
        let card = visual.debug_bounds("conversation-input-card").unwrap();
        assert!(card.size.width <= px(780.));
        assert!(card.size.width >= px(700.));
        assert!(
            card.size.height >= px(96.) && card.size.height <= px(104.),
            "docked composer settles near the reference 98px height"
        );
        let send = visual.debug_bounds("conversation-send").unwrap();
        assert_eq!(send.size.width, px(34.));
        assert_eq!(send.size.height, px(34.));

        visual.simulate_resize(size(px(440.), px(700.)));
        visual.update(|window, cx| window.draw(cx).clear());
        let narrow = visual.debug_bounds("conversation-input-card").unwrap();
        assert_eq!(narrow.left(), px(16.));
        assert_eq!(narrow.right(), px(424.));
        host.update(&mut cx, |view, window, cx| {
            window.focus(&view.input.focus);
            view.input.draft.update(cx, |editor, cx| editor.clear(cx));
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        let placeholder = visual.debug_bounds("conversation-placeholder").unwrap();
        let text = host
            .update(&mut cx, |view, _, cx| {
                view.input.draft.read(cx).document_viewport().unwrap().0
            })
            .unwrap();
        assert!((placeholder.left() - narrow.left() - px(14.)).abs() <= px(1.));
        assert!((text.left() - placeholder.left()).abs() <= px(1.));
    }
}

#[derive(Clone, Copy)]
pub(super) enum Usage {
    Tokens(u64, u64),
    Context(u64, u64),
}

impl Usage {
    fn label(self, context: &str) -> Option<String> {
        match self {
            Self::Tokens(input, output) => input
                .checked_add(output)
                .filter(|total| *total > 0)
                .map(|total| format!("{} tok", compact_tokens(total))),
            Self::Context(used, size) if used > 0 && used <= size => Some(format!(
                "{context} {} / {}",
                compact_tokens(used),
                compact_tokens(size)
            )),
            Self::Context(..) => None,
        }
    }
}

fn compact_tokens(total: u64) -> String {
    if total >= 1000 {
        format!("{:.1}K", total as f64 / 1000.)
    } else {
        total.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
    use std::sync::{Arc, Mutex};

    const IDLE: EngineState = EngineState::Ready {
        idle: true,
        root_running: false,
        waiting: false,
        background_tasks: 0,
    };

    #[::core::prelude::v1::test]
    fn cross_batch_typing_frames() {
        history_frames(&["fast", "slow", "offline", "unicode", "protected", "queued"], "typing");
    }

    #[::core::prelude::v1::test]
    fn cross_restore_frames() {
        history_frames(&["replace", "append", "new-path", "keep-path"], "restore");
    }

    #[::core::prelude::v1::test]
    fn pending_delete_redo() {
        history_frames(&["short", "limit"], "cancel");
    }

    #[::core::prelude::v1::test]
    fn same_group_frames() {
        history_frames(&["retype", "path", "paste", "queued", "merged"], "same");
    }

    fn history_frames(cases: &[&str], kind: &str) {
        use matou_native_runtime::protocol::ConversationUpdate;
        let mut samples = std::collections::BTreeMap::new();
        for &case in cases {
            let mut cx = TestAppContext::single();
            let actions = Arc::new(Mutex::new(Vec::new()));
            let capture = actions.clone();
            let host = cx.add_window(|_, cx| {
                let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
                view.send_action = Some(Arc::new(move |action| {
                    capture.lock().unwrap().push(action);
                    true
                }));
                view
            });
            let mut frames = Vec::new();
            host.update(&mut cx, |view, window, cx| {
                let protected = matches!(case, "protected" | "append" | "keep-path" | "path");
                let mut draft = ConversationDraft {
                    view: Default::default(),
                    generation: "test".into(),
                    version: if protected { 2 } else if kind == "restore" { 1 } else { 0 },
                    text: if protected { "/project/src".into() } else if kind == "restore" { "A".into() } else { String::new() },
                };
                if kind == "same" && !protected {
                    draft.version = 1;
                    draft.text = if case == "queued" { "AB" } else { "A" }.into();
                }
                let initial = draft.text.clone();
                view.handle_runtime_update(ConversationUpdate::Draft(draft.clone()), cx);
                let editor = view.input.draft.clone();
                macro_rules! flush {
                    ($accept:expr) => {{
                        sync_editor(view, cx);
                        for _ in 0..10 {
                            let Some(action) = actions.lock().unwrap().pop() else { break };
                            frames.push(serde_json::to_value(&action).unwrap());
                            let ConversationAction::EditDraft { text, request_id, version, .. } = action else { panic!() };
                            if $accept {
                                assert_eq!(version, draft.version);
                                draft.version += 1;
                                draft.text = text;
                            }
                            view.handle_runtime_update(ConversationUpdate::DraftEdited {
                                draft: draft.clone(), request_id, accepted: $accept,
                            }, cx);
                        }
                        assert!(view.input.pending_edit.is_none());
                    }};
                }
                macro_rules! key {
                    ($name:expr) => {
                        editor.update(cx, |e, cx| {
                            let shortcut = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
                            let name = $name.replace("mod", shortcut);
                            e.key(&KeyDownEvent {
                                keystroke: Keystroke::parse(&name).unwrap(), is_held: false,
                            }, window, cx);
                        })
                    };
                }
                if kind == "cancel" {
                    let base = "A".repeat(if case == "limit" { 65535 } else { 1 });
                    editor.update(cx, |e, cx| e.paste_text(&base, cx));
                    sync_editor(view, cx);
                    editor.update(cx, |e, cx| {
                        e.paste_text("XYZ", cx);
                        e.replace_text_in_range(Some(base.len()..base.len()+3), "", window, cx);
                    });
                    key!("mod-z");
                    assert_eq!(editor.read(cx).text, format!("{base}XYZ"));
                    key!("mod-shift-z");
                    assert_eq!(editor.read(cx).text, base);
                    flush!(true);
                    assert_eq!(frames.len(), 1, "{case} leaked temporary text");
                    assert_eq!(draft.text, base);
                    assert!(!view.input.conflict);
                    key!("mod-z");
                    assert_eq!(editor.read(cx).text, format!("{base}XYZ"));
                    return;
                }
                let (first, second) = if kind == "typing" || case == "queued" {
                    let (a, b) = if matches!(case, "unicode" | "offline") { ("字", "🙂") } else { ("A", "B") };
                    let initial = if kind == "same" { key!("mod-a"); "" } else { initial.as_str() };
                    if protected {
                        key!("end");
                    }
                    editor.update(cx, |e, cx| e.replace_text_in_range(None, a, window, cx));
                    sync_editor(view, cx);
                    if case == "fast" { flush!(true); }
                    if case == "offline" {
                        view.handle_runtime_update(reconnect_order_tests::ready("original", 1), cx);
                        view.input.disconnected(cx);
                        actions.lock().unwrap().clear();
                    }
                    editor.update(cx, |e, cx| e.replace_text_in_range(None, b, window, cx));
                    key!("backspace");
                    if case == "offline" {
                        view.handle_runtime_update(ConversationUpdate::Draft(draft.clone()), cx);
                        view.handle_runtime_update(reconnect_order_tests::ready("original", 2), cx);
                    }
                    flush!(true);
                    assert_eq!(draft.text, format!("{initial}{a}"));
                    assert_eq!(frames.len(), 1, "cancelled tail escaped");
                    (format!("{initial}{a}{b}"), format!("{initial}{a}"))
                } else {
                    if kind == "same" { key!("mod-a"); }
                    editor.update(cx, |e, cx| {
                        if kind == "same" {
                            e.paste_text(if protected { "/project/src!" } else { "AB" }, cx);
                        } else if case == "keep-path" {
                            e.replace_text_in_range(Some(12..12), "\nB", window, cx);
                        } else {
                            e.replace_text_in_range(Some(0..initial.len()), "B", window, cx);
                        }
                    });
                    sync_editor(view, cx);
                    draft.version += 1;
                    draft.text = if protected { format!("{initial} more") } else { "remote".into() };
                    flush!(false);
                    assert!(view.input.conflict);
                    resolve_draft_conflict(view, true, cx);
                    flush!(true);
                    let first = draft.text.clone();
                    if kind == "same" {
                        key!("mod-a");
                        if case == "paste" {
                            editor.update(cx, |e, cx| e.paste_text(&first, cx));
                            flush!(true);
                            key!("mod-z");
                            flush!(true);
                            assert_eq!(draft.text, initial);
                            return;
                        }
                        for ch in first.chars() {
                            editor.update(cx, |e, cx| e.replace_text_in_range(None, &ch.to_string(), window, cx));
                            if case != "merged" { flush!(true); }
                        }
                        if case == "merged" { flush!(true); }
                        assert_eq!(draft.text, first);
                    } else {
                        editor.update(cx, |e, cx| {
                            if case == "new-path" {
                                e.replace_text_in_range(Some(0..1), "/new/path", window, cx);
                            } else {
                                e.paste_text("C", cx);
                            }
                        });
                        flush!(true);
                    }
                    (first, draft.text.clone())
                };
                for (i, (key_name, expected)) in [
                    ("mod-z", &first), ("mod-z", &initial),
                    ("mod-shift-z", &first), ("mod-shift-z", &second),
                ].into_iter().enumerate() {
                    key!(key_name);
                    assert_eq!(&editor.read(cx).text, expected, "{case} at {i}");
                    if case == "queued" && i == 0 { continue; }
                    sync_editor(view, cx);
                    if case != "slow" || i == 3 {
                        flush!(true);
                        assert_eq!(&draft.text, expected);
                    }
                }
                assert!(!view.input.conflict && actions.lock().unwrap().is_empty());
                if kind == "same" {
                    key!("mod-z");
                    flush!(true);
                    assert_eq!(draft.text, first);
                    if case == "queued" {
                        key!("mod-z");
                        flush!(true);
                        assert_eq!(draft.text, initial);
                    }
                    assert_eq!(frames.last().unwrap()["EditDraft"]["edits"][0]["Undo"]["group"],
                        if case == "queued" { 1 } else { 2 });
                } else if kind == "restore" {
                    assert_eq!(frames.last().unwrap()["EditDraft"]["edits"][0]["Replace"]["group"], 2);
                } else {
                    let ops: Vec<_> = frames.iter().flat_map(|f| f["EditDraft"]["edits"].as_array().unwrap()).collect();
                    assert_eq!(ops[0]["Replace"]["group"], 1);
                    if case == "queued" {
                        assert_eq!(ops[1]["Undo"]["group"], 1);
                        assert_eq!(ops[2]["Replace"]["group"], 1);
                    } else {
                        assert_eq!(ops[1]["Replace"]["group"], 1);
                        assert_eq!(ops[2]["Undo"]["group"], 1);
                        assert_eq!(ops[3]["Redo"]["group"], 1);
                    }
                    assert_eq!(ops.last().unwrap()["Replace"]["group"], 2);
                }
            }).unwrap();
            samples.insert(case, frames);
        }
        if let Some(path) = std::env::var_os("MATOU_TEST_EDIT_FRAMES") {
            std::fs::write(std::path::PathBuf::from(path).with_extension(format!("{kind}.json")),
                serde_json::to_vec(&samples).unwrap()).unwrap();
        }
    }

    #[::core::prelude::v1::test]
    fn queued_pastes_split_at_the_limit_and_overflow_keeps_local_text() {
        use matou_native_runtime::protocol::ConversationUpdate;
        let mut cx = TestAppContext::single();
        let actions = Arc::new(Mutex::new(Vec::new()));
        let capture = actions.clone();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_action = Some(Arc::new(move |action| {
                capture.lock().unwrap().push(action);
                true
            }));
            view
        });
        host.update(&mut cx, |view, _, cx| {
            let mut draft = ConversationDraft::default();
            view.handle_runtime_update(ConversationUpdate::Draft(draft.clone()), cx);
            for n in [256, 257] {
                view.input.draft.update(cx, |editor, cx| {
                    for _ in 0..n { editor.paste_text("x", cx); }
                    assert_eq!(editor.journal.as_ref().unwrap().pending.len(), 256);
                });
                sync_editor(view, cx);
                if n == 257 {
                    assert!(view.input.conflict && actions.lock().unwrap().is_empty());
                    assert_eq!(view.input.draft.read(cx).text.len(), 513);
                    break;
                }
                for _ in 0..2 {
                    let Some(ConversationAction::EditDraft { edits: Some(ops), request_id, text, .. })
                        = actions.lock().unwrap().pop() else { panic!() };
                    assert_eq!(ops.len(), DraftEdit::LIMIT);
                    draft.version += 1;
                    draft.text = text;
                    assert_eq!(draft.text.len(), draft.version as usize * 128);
                    view.handle_runtime_update(ConversationUpdate::DraftEdited {
                        draft: draft.clone(), request_id, accepted: true,
                    }, cx);
                }
            }
        }).unwrap();
    }

    #[::core::prelude::v1::test]
    fn repair_native_frames() {
        use matou_native_runtime::protocol::ConversationUpdate;
        let mut samples = std::collections::BTreeMap::new();
        for case in ["32", "33", "34", "plain", "replace", "append", "undo-replace",
            "undo-append", "retype", "marked", "oversize", "cancel"] {
            let mut cx = TestAppContext::single();
            let actions = Arc::new(Mutex::new(Vec::new()));
            let sent = actions.clone();
            let host = cx.add_window(|_, cx| {
                let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
                view.send_action = Some(Arc::new(move |action| {
                    if matches!(action, ConversationAction::SetDraftView { .. }) { return true; }
                    sent.lock().unwrap().push(action);
                    true
                }));
                view
            });
            let mut frames = Vec::new();
            host.update(&mut cx, |view, window, cx| {
                let path = "/project/src";
                let mut draft = ConversationDraft {
                    view: Default::default(),
                    generation: "test".into(),
                    version: if matches!(case, "plain" | "oversize" | "cancel") { 1 } else { 2 },
                    text: if case == "oversize" { "a".repeat(65535) } else { path.into() },
                };
                view.handle_runtime_update(ConversationUpdate::Draft(draft.clone()), cx);
                let editor = view.input.draft.clone();
                // Replay the same serialized actions in owner tests. No real clipboard.
                macro_rules! receipt {
                    ($accepted:expr) => {{
                        sync_editor(view, cx);
                        let action = actions.lock().unwrap().pop().expect(case);
                        frames.push(serde_json::to_value(&action).unwrap());
                        let ConversationAction::EditDraft { text, request_id, edits, view: position, .. } = action else { panic!() };
                        assert!(!text.contains("preedit"));
                        if $accepted {
                            draft.version += u64::from(!edits.unwrap().is_empty());
                            draft.view = position;
                            draft.text = text;
                        }
                        view.handle_runtime_update(ConversationUpdate::DraftEdited {
                            draft: draft.clone(), request_id, accepted: $accepted,
                        }, cx);
                    }};
                }
                match case {
                    "32" | "33" | "34" | "plain" => {
                        let groups = case.parse::<usize>().unwrap_or(34);
                        editor.update(cx, |e, cx| e.replace_text_in_range(Some(0..12), "a", window, cx));
                        receipt!(true);
                        for _ in 1..groups {
                            editor.update(cx, |e, cx| e.paste_text("x", cx));
                            receipt!(true);
                        }
                        for _ in 0..groups {
                            editor.update(cx, |e, cx| e.restore_history(false, cx));
                            receipt!(true);
                        }
                        assert_eq!(draft.text, path);
                        for redo in [true, false] {
                            editor.update(cx, |e, cx| e.restore_history(redo, cx));
                            receipt!(true);
                        }
                        assert_eq!(draft.text, path);
                    }
                    "oversize" => {
                        editor.update(cx, |e, cx| e.replace_and_mark_text_in_range(Some(65535..65535), "x", None, window, cx));
                        receipt!(true);
                        editor.update(cx, |e, cx| e.replace_text_in_range(None, "字", window, cx));
                        receipt!(false);
                        assert!(view.input.conflict);
                        resolve_draft_conflict(view, false, cx);
                        receipt!(true);
                        assert_eq!(view.input.draft.read(cx).text.len(), 65535);
                    }
                    "cancel" => {
                        editor.update(cx, |e, cx| e.replace_text_in_range(Some(12..12), " A", window, cx));
                        sync_editor(view, cx);
                        editor.update(cx, |e, cx| {
                            e.paste_text("XYZ", cx);
                            e.replace_text_in_range(Some(14..17), "", window, cx);
                        });
                        receipt!(true);
                        assert!(actions.lock().unwrap().is_empty());
                        for redo in [false, false, true, true] {
                            editor.update(cx, |e, cx| e.restore_history(redo, cx));
                            receipt!(true);
                        }
                        assert_eq!(draft.text, "/project/src A");
                    }
                    _ => {
                        editor.update(cx, |e, cx| {
                            if case == "marked" {
                                e.replace_and_mark_text_in_range(Some(12..12), "preedit", None, window, cx);
                            } else if case.starts_with("undo") {
                                e.replace_text_in_range(Some(0..12), "a", window, cx);
                            } else {
                                e.replace_text_in_range(Some(12..12), "\n备注", window, cx);
                            }
                        });
                        sync_editor(view, cx);
                        draft.version += 1;
                        draft.text = if case.ends_with("append") { format!("{path} more") } else { "远端".into() };
                        if case.ends_with("append") {
                            view.handle_runtime_update(ConversationUpdate::Draft(draft.clone()), cx);
                        }
                        receipt!(false);
                        assert!(view.input.conflict);
                        resolve_draft_conflict(view, true, cx);
                        receipt!(true);
                        if case.starts_with("undo") {
                            editor.update(cx, |e, cx| e.restore_history(false, cx));
                            receipt!(true);
                            assert_eq!(draft.text, path);
                        } else if case == "marked" {
                            assert_eq!(draft.text, path);
                            editor.update(cx, |e, cx| e.replace_text_in_range(None, "字", window, cx));
                            receipt!(true);
                            assert_eq!(draft.text, "/project/src字");
                        } else if case == "retype" {
                            editor.update(cx, |e, cx| e.replace_text_in_range(Some(0..12), path, window, cx));
                            receipt!(true);
                        }
                    }
                }
                assert!(actions.lock().unwrap().is_empty());
                assert!(!view.input.conflict && view.input.pending_edit.is_none());
                assert_eq!(draft.text, view.input.draft.read(cx).text);
            }).unwrap();
            samples.insert(case, frames);
        }
        if let Some(path) = std::env::var_os("MATOU_TEST_EDIT_FRAMES") {
            std::fs::write(std::path::PathBuf::from(path).with_extension("repair.json"),
                serde_json::to_vec(&samples).unwrap()).unwrap();
        }
    }

    #[::core::prelude::v1::test]
    fn repair_cancelled_insert_and_generation_rejection() {
        use matou_native_runtime::protocol::ConversationUpdate;
        let mut cx = TestAppContext::single();
        let actions = Arc::new(Mutex::new(Vec::new()));
        let sent = actions.clone();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_action = Some(Arc::new(move |action| {
                sent.lock().unwrap().push(action);
                true
            }));
            view
        });
        host.update(&mut cx, |view, window, cx| {
            let draft = |generation: &str, version, text: &str| ConversationDraft {
                view: Default::default(),
                generation: generation.into(), version, text: text.into(),
            };
            view.handle_runtime_update(ConversationUpdate::Draft(draft("g", 3, "")), cx);
            view.input.draft.update(cx, |e, cx| e.paste_text("A", cx));
            sync_editor(view, cx);
            let first = view.input.pending_edit.as_ref().unwrap().id;
            view.input.draft.update(cx, |e, cx| {
                e.paste_text("XYZ", cx);
                e.replace_text_in_range(Some(1..4), "", window, cx);
                e.paste_text("undone", cx);
                e.restore_history(false, cx);
            });
            view.handle_runtime_update(ConversationUpdate::DraftEdited {
                draft: draft("g", 4, "A"), request_id: Some(first), accepted: true,
            }, cx);
            assert_eq!(actions.lock().unwrap().len(), 1);
            assert!(view.input.pending_edit.is_none());
            view.input.draft.update(cx, |e, cx| e.replace_text_in_range(Some(0..1), "A", window, cx));
            sync_editor(view, cx);
            let second = view.input.pending_edit.as_ref().unwrap().id;
            view.handle_runtime_update(ConversationUpdate::DraftEdited {
                draft: draft("h", 1, "B"), request_id: Some(second), accepted: false,
            }, cx);
            assert!(view.input.pending_edit.is_none() && view.input.conflict);
            view.handle_runtime_update(ConversationUpdate::DraftEdited {
                draft: draft("g", 5, "A"), request_id: Some(first), accepted: true,
            }, cx);
            assert_eq!(view.input.authority.as_ref().unwrap().generation, "h");
            assert_eq!(view.input.draft.read(cx).text, "A");
        }).unwrap();
    }

    #[::core::prelude::v1::test]
    fn reconnect_keep_mine_needs_the_original_target_and_never_submits() {
        use matou_native_runtime::{
            conversation::{EventMeta, ProviderId},
            protocol::ConversationUpdate::Draft,
        };
        for target in [None, Some("other"), Some("original")] {
            let mut cx = TestAppContext::single();
            let actions = Arc::new(Mutex::new(Vec::new()));
            let log = actions.clone();
            let host = cx.add_window(|_, cx| {
                let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
                view.send_action = Some(Arc::new(move |action| {
                    log.lock().unwrap().push(action);
                    true
                }));
                view
            });
            host.update(&mut cx, |view, _, cx| {
                let ready = |id: &str| EventMeta {
                    provider: ProviderId::Codex, card_id: "card".into(), session_id: id.into(),
                    generation: 1, sequence: 1,
                };
                let snapshot = |generation: &str, text: &str| Draft(ConversationDraft {
                    view: Default::default(),
                    generation: generation.into(), version: 3, text: text.into(),
                });
                view.input.observe_ready(&ready("original"));
                view.handle_runtime_update(snapshot("old", "local"), cx);
                view.input.disconnected(cx);
                view.handle_runtime_update(snapshot("inspect", "remote"), cx);
                view.handle_runtime_update(snapshot("ready", "remote"), cx);
                if let Some(id) = target {
                    view.input.observe_ready(&ready(id));
                }
                view.set_engine(IDLE, cx);
                assert!(view.input.conflict);
                assert_eq!(view.input.draft.read(cx).text, "local");
                assert_eq!(view.input.authority.as_ref().unwrap().text, "remote");
                assert!(actions.lock().unwrap().is_empty());
                resolve_draft_conflict(view, true, cx);
                if target == Some("original") {
                    assert!(matches!(actions.lock().unwrap().as_slice(),
                        [ConversationAction::EditDraft { generation, text, .. }]
                        if generation == "ready" && text == "local"));
                } else {
                    send(view, cx);
                    assert!(actions.lock().unwrap().is_empty());
                }
                assert_eq!(view.input.draft.read(cx).text, "local");
            }).unwrap();
        }
    }

    #[::core::prelude::v1::test]
    fn immediate_edit_survives_clear_and_external_write_still_conflicts() {
        use matou_native_runtime::protocol::ConversationUpdate::{Draft, DraftEdited, Receipt};
        for order in ["clear", "edit", "ime", "same", "outside", "append"] {
            let mut cx = TestAppContext::single();
            let actions = Arc::new(Mutex::new(Vec::new()));
            let log = actions.clone();
            let host = cx.add_window(|_, cx| {
                let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
                view.engine = IDLE;
                view.input.sync_engine(IDLE);
                view.send_action = Some(Arc::new(move |action| {
                    log.lock().unwrap().push(action);
                    true
                }));
                view
            });
            host.update(&mut cx, |view, window, cx| {
                let draft = |version, text: &str| ConversationDraft {
                    view: Default::default(),
                    generation: "g".into(), version, text: text.into(),
                };
                let ack = |id, version, text, accepted| DraftEdited {
                    request_id: Some(id), draft: draft(version, text), accepted,
                };
                let receipt = || Receipt(SendReceipt {
                    accepted: true, destination: SendDestination::NewTurn,
                });
                view.handle_runtime_update(Draft(draft(3, "A")), cx);
                send(view, cx);
                assert!(view.input.awaiting_receipt());
                let next = if order == "same" { "A" } else { "中" };
                view.input.draft.update(cx, |e, cx| {
                    if order == "ime" {
                        e.replace_and_mark_text_in_range(Some(0..1), "zhong", None, window, cx);
                    } else if order=="append" {
                        e.replace_text_in_range(None, next, window, cx);
                        assert_eq!(e.text, next, "fast typing must not re-send the previous question");
                    } else {
                        e.replace_text_in_range(Some(0..1), next, window, cx);
                    }
                });
                // In the clear case the observer has not run yet.
                if order != "clear" { sync_editor(view, cx); }
                let outside = order == "outside";
                let snapshot = || Draft(draft(4, if outside { "other" } else { "" }));
                if order != "edit" {
                    view.handle_runtime_update(snapshot(), cx);
                    view.handle_runtime_update(snapshot(), cx);
                }
                let id = view.input.pending_edit.as_ref().unwrap().id;
                view.handle_runtime_update(ack(id + 42, 4, "other", false), cx);
                assert!(!view.input.conflict);
                if order == "edit" {
                    view.handle_runtime_update(ack(id, 4, next, true), cx);
                }
                view.handle_runtime_update(receipt(), cx);
                view.handle_runtime_update(receipt(), cx);
                if outside {
                    view.handle_runtime_update(ack(id, 4, "other", false), cx);
                    assert!(view.input.conflict);
                    assert_eq!(view.input.draft.read(cx).text, next);
                    assert_eq!(view.input.authority.as_ref().unwrap().text, "other");
                    send(view, cx);
                    assert_eq!(actions.lock().unwrap().len(), 2);
                    resolve_draft_conflict(view, false, cx);
                    assert_eq!(view.input.draft.read(cx).text, "other");
                } else if order == "ime" {
                    assert!(view.input.composing(cx));
                    view.handle_runtime_update(ack(id, 5, "A", true), cx);
                    assert!(view.input.composing(cx));
                    view.input.draft.update(cx, |e, cx| e.replace_text_in_range(None, next, window, cx));
                    sync_editor(view, cx);
                    let commit = view.input.pending_edit.as_ref().unwrap().id;
                    view.handle_runtime_update(ack(id, 5, "A", false), cx);
                    view.handle_runtime_update(ack(commit, 6, next, true), cx);
                } else if order != "edit" {
                    view.handle_runtime_update(ack(id, 5, next, true), cx);
                }
                if !outside {
                    view.handle_runtime_update(Draft(draft(3, "A")), cx);
                    if order != "edit" { view.handle_runtime_update(snapshot(), cx); }
                    view.handle_runtime_update(ack(id, 4, "", false), cx);
                    assert!(view.input.available(IDLE, false, cx), "{order}");
                    assert_eq!(view.input.draft.read(cx).text, next);
                }
                assert!(!view.input.conflict);
                assert_eq!(actions.lock().unwrap().iter().filter(|a|
                    matches!(a, ConversationAction::SubmitDraft { .. })).count(), 1);
            }).unwrap();
        }
    }

    #[::core::prelude::v1::test]
    fn same_text_batches_require_their_own_receipt() {
        use matou_native_runtime::protocol::ConversationUpdate;
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_action = Some(Arc::new(|_| true));
            view
        });
        host.update(&mut cx, |view, window, cx| {
            let draft = |version| ConversationDraft {
                view: Default::default(),
                generation: "g".into(), version, text: "A".into(),
            };
            let ack = |version, request_id, accepted| ConversationUpdate::DraftEdited {
                draft: draft(version), request_id, accepted,
            };
            view.handle_runtime_update(ConversationUpdate::Draft(draft(3)), cx);
            for _ in 0..2 {
                view.input.draft.update(cx, |e, cx| e.replace_text_in_range(Some(0..1), "A", window, cx));
                sync_editor(view, cx);
            }
            let first = view.input.pending_edit.as_ref().unwrap().id;
            view.handle_runtime_update(ack(4, Some(first), true), cx);
            let second = view.input.pending_edit.as_ref().unwrap().id;
            assert_ne!(first, second);
            for bad in [ack(4, Some(first), true), ack(4, Some(first), false), ack(5, None, true)] {
                view.handle_runtime_update(bad, cx);
                assert_eq!(view.input.pending_edit.as_ref().unwrap().id, second);
                assert!(!view.input.conflict);
            }
            view.handle_runtime_update(ack(5, Some(second), true), cx);
            assert!(view.input.pending_edit.is_none());
            let mut next = draft(5);
            next.generation = "new".into();
            view.handle_runtime_update(ConversationUpdate::Draft(next.clone()), cx);
            view.input.draft.update(cx, |e, cx| e.replace_text_in_range(Some(0..1), "A", window, cx));
            sync_editor(view, cx);
            view.handle_runtime_update(ack(5, Some(second), false), cx);
            assert!(view.input.pending_edit.is_some());
            view.handle_runtime_update(ConversationUpdate::DraftEdited {
                draft: next, accepted: true, request_id: None,
            }, cx);
            assert!(view.input.pending_edit.is_none());
            assert!(!view.input.conflict);
        }).unwrap();
    }

    #[::core::prelude::v1::test]
    fn native_draft_frames() {
        use matou_native_runtime::protocol::ConversationUpdate;
        let mut samples = std::collections::BTreeMap::new();
        for case in ["first", "last", "wrapped", "unwrapped", "retyped", "undo", "redo", "ime"] {
            let mut cx = TestAppContext::single();
            let actions = Arc::new(Mutex::new(Vec::new()));
            let sent = actions.clone();
            let host = cx.add_window(|_, cx| {
                let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
                view.send_action = Some(Arc::new(move |action| {
                    if matches!(action, ConversationAction::SetDraftView { .. }) { return true; }
                    sent.lock().unwrap().push(serde_json::to_value(action).unwrap());
                    true
                }));
                view
            });
            let mut frames = Vec::new();
            host.update(&mut cx, |view, window, cx| {
                let initial = match case {
                    "first" | "last" => "/project/src\n/project/src",
                    _ => "/project/*/src",
                };
                let mut draft = ConversationDraft {
                    view: Default::default(),
                    text: initial.into(), generation: "test".into(), version: 2,
                };
                view.handle_runtime_update(ConversationUpdate::Draft(draft.clone()), cx);
                assert!(actions.lock().unwrap().is_empty());
                let editor = view.input.draft.clone();
                editor.update(cx, |e, cx| {
                    match case {
                        "first" => e.replace_text_in_range(Some(0..13), "", window, cx),
                        "last" => e.replace_text_in_range(Some(12..25), "", window, cx),
                        "wrapped" | "unwrapped" => {
                            e.replace_text_in_range(Some(14..14), "\n尾", window, cx);
                            e.replace_text_in_range(Some(0..0), "~~~\n/*\n~~~\n", window, cx);
                        }
                        "ime" => {
                            e.replace_and_mark_text_in_range(Some(0..0), "cancel", None, window, cx);
                            e.replace_and_mark_text_in_range(None, "", None, window, cx);
                            assert_eq!(e.text, initial);
                            assert!(e.journal.as_ref().unwrap().pending.is_empty());
                            e.replace_and_mark_text_in_range(Some(0..0), "preedit", None, window, cx);
                        }
                        "undo" | "redo" => e.replace_text_in_range(Some(0..14), "ordinary", window, cx),
                        _ => e.replace_text_in_range(Some(0..14), initial, window, cx),
                    }
                });
                sync_editor(view, cx);
                assert_eq!(actions.lock().unwrap().len(), 1);
                editor.update(cx, |e, cx| match case {
                    "wrapped" | "unwrapped" => {
                        e.replace_text_in_range(Some(27..27), "\n```", window, cx);
                        e.replace_text_in_range(Some(0..0), "```\n", window, cx);
                        if case == "unwrapped" {
                            e.replace_text_in_range(Some(31..35), "", window, cx);
                            e.replace_text_in_range(Some(0..4), "", window, cx);
                        }
                    }
                    "ime" => {
                        e.replace_and_mark_text_in_range(None, "candidate", None, window, cx);
                        e.replace_text_in_range(None, "字🙂", window, cx);
                        e.replace_text_in_range(None, "a", window, cx);
                        e.replace_text_in_range(None, "b", window, cx);
                        e.paste_text("\n", cx);
                    }
                    "undo" | "redo" => {
                        e.restore_history(false, cx);
                        if case == "redo" { e.restore_history(true, cx); }
                    }
                    _ => {}
                });
                sync_editor(view, cx);
                assert_eq!(actions.lock().unwrap().len(), 1);
                for _ in 0..10 {
                    let Some(frame) = actions.lock().unwrap().pop() else { break };
                    let bytes = serde_json::to_vec(&frame).unwrap();
                    let ConversationAction::EditDraft { generation, version, text, edits, request_id, view: position, .. }
                        = serde_json::from_slice(&bytes).unwrap() else { panic!() };
                    assert_eq!(generation, draft.generation);
                    assert_eq!(version, draft.version);
                    assert!(!text.contains("preedit") && !text.contains("candidate"));
                    draft.view = position;
                    draft.text = text;
                    draft.version += u64::from(!edits.unwrap().is_empty());
                    frames.push(frame);
                    view.handle_runtime_update(ConversationUpdate::DraftEdited {
                        draft: draft.clone(), accepted: true, request_id,
                    }, cx);
                }
                assert!(view.input.pending_edit.is_none());
                assert_eq!(editor.read(cx).text, draft.text);
                assert!(!view.input.conflict);
                if case == "ime" {
                    assert_eq!(draft.text, "字🙂ab\n/project/*/src");
                    assert_eq!(frames.len(), 2);
                }
            }).unwrap();
            samples.insert(case, frames);
        }
        if let Some(path) = std::env::var_os("MATOU_TEST_EDIT_FRAMES") {
            std::fs::write(path, serde_json::to_vec(&samples).unwrap()).unwrap();
        }
    }

    #[::core::prelude::v1::test]
    fn draft_versions_protect_local_edits_and_acknowledgements_flush_the_latest_text() {
        use matou_native_runtime::protocol::ConversationUpdate;
        let mut cx = TestAppContext::single();
        let actions = Arc::new(Mutex::new(Vec::new()));
        let sent = actions.clone();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_action = Some(Arc::new(move |action| {
                sent.lock().unwrap().push(action);
                true
            }));
            view
        });
        let draft = |text: &str, version| ConversationDraft {
            view: Default::default(),
            generation: "g".into(),
            text: text.into(),
            version,
        };
        let receipt = |text, version, accepted| ConversationUpdate::DraftEdited {
            request_id: None,
            draft: draft(text, version),
            accepted,
        };
        host.update(&mut cx, |view, window, cx| {
            view.handle_runtime_update(ConversationUpdate::Draft(draft("A", 3)), cx);
            view.input.draft.update(cx, |editor, cx| editor.clear(cx));
            sync_editor(view, cx);
            view.input.draft.update(cx, |editor, cx| {
                editor.replace_text_in_range(None, "B", window, cx);
            });
            view.handle_runtime_update(ConversationUpdate::Draft(draft("old", 2)), cx);
            assert_eq!(view.input.draft.read(cx).text, "B");
            assert!(!view.input.conflict);
            view.handle_runtime_update(receipt("old", 2, true), cx);
            assert_eq!(actions.lock().unwrap().len(), 1);
            view.handle_runtime_update(receipt("", 4, true), cx);
            assert!(matches!(
                &actions.lock().unwrap()[1],
                ConversationAction::EditDraft { version: 4, text, .. } if text == "B"
            ));
            view.handle_runtime_update(receipt("B", 5, true), cx);
            view.handle_runtime_update(ConversationUpdate::Draft(draft("A", 3)), cx);
            assert_eq!(view.input.draft.read(cx).text, "B");
            assert!(!view.input.conflict);
            assert_eq!(view.input.authority.as_ref().unwrap().version, 5);
            view.handle_runtime_update(ConversationUpdate::Draft(draft("new", 6)), cx);
            assert_eq!(view.input.draft.read(cx).text, "new");
            view.input.draft.update(cx, |editor, cx| editor.clear(cx));
            sync_editor(view, cx);
            view.handle_runtime_update(receipt("remote", 7, false), cx);
            assert!(view.input.conflict);
            assert_eq!(view.input.draft.read(cx).text, "");
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn composer_grows_with_wrapped_text_and_scrolls_the_caret_into_view() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx)
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(440.), px(700.)));
        for (text, expected) in [
            (String::new(), 36.),
            ("one".into(), 36.),
            ("a\nb\nc".into(), 84.),
            ("long word ".repeat(700), 336.),
            ("short again".into(), 36.),
        ] {
            host.update(&mut cx, |view, window, cx| {
                view.input.draft.update(cx, |editor, cx| {
                    editor.clear(cx);
                    editor.replace_text_in_range(None, &text, window, cx);
                });
            })
            .unwrap();
            visual.update(|window, cx| window.draw(cx).clear());
            let area = visual.debug_bounds("conversation-draft-area").unwrap();
            assert_eq!(area.size.height, px(expected));
            host.update(&mut cx, |view, window, cx| {
                assert!(view.timeline_viewport().size.height >= px(48.));
                view.input.draft.update(cx, |editor, cx| {
                    let (bounds, offset, max_offset) = editor.document_viewport().unwrap();
                    let end = text.encode_utf16().count();
                    let caret = editor
                        .bounds_for_range(end..end, bounds, window, cx)
                        .unwrap();
                    assert!(
                        bounds.top() >= area.top() && bounds.bottom() <= area.bottom(),
                        "{bounds:?} outside {area:?}"
                    );
                    assert!(caret.top() >= bounds.top() && caret.bottom() <= bounds.bottom());
                    if expected == 336. {
                        assert!(offset > px(0.) && offset == max_offset);
                    }
                });
            })
            .unwrap();
        }
    }

    #[::core::prelude::v1::test]
    fn conversation_input_uses_the_native_editor_and_requires_a_separate_send_enter() {
        let commands = Arc::new(Mutex::new(Vec::new()));
        let log = commands.clone();
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_command = Some(Arc::new(move |cmd| {
                log.lock().unwrap().push(cmd);
                true
            }));
            view.engine = IDLE;
            view.input.sync_engine(IDLE);
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        host.update(&mut cx, |view, window, cx| {
            window.focus(&view.input.focus);
            view.input.draft.update(cx, |editor, cx| {
                editor.replace_and_mark_text_in_range(None, "zhong", Some(5..5), window, cx);
            });
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        visual.simulate_keystrokes("enter");
        assert!(commands.lock().unwrap().is_empty());

        host.update(&mut cx, |view, window, cx| {
            view.input.draft.update(cx, |editor, cx| {
                editor.replace_text_in_range(None, "中", window, cx);
            });
        })
        .unwrap();
        visual.simulate_keystrokes("shift-enter escape");
        host.update(&mut cx, |view, _, cx| {
            assert_eq!(view.input.draft.read(cx).text, "中\n");
        })
        .unwrap();
        visual.simulate_keystrokes("enter enter");
        assert!(
            matches!(&commands.lock().unwrap()[..], [WorkerCommand::Send(input)] if input.text == "中\n")
        );
        host.update(&mut cx, |view, _, cx| {
            view.input.receipt(
                SendReceipt {
                    accepted: false,
                    destination: SendDestination::NewTurn,
                },
                IDLE,
                cx,
            );
            assert_eq!(view.input.draft.read(cx).text, "中\n");
            assert_eq!(view.input.notice, Some("送达未确认"));
            view.engine = EngineState::Stopped;
            view.input.sync_engine(view.engine);
        })
        .unwrap();
        visual.simulate_keystrokes("shift-enter enter");
        assert_eq!(commands.lock().unwrap().len(), 1);
        host.update(&mut cx, |view, _, cx| {
            assert_eq!(view.input.draft.read(cx).text, "中\n\n");
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn conversation_input_receipts_have_distinct_feedback_and_preserve_edits_made_after_send() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx)
        });
        host.update(&mut cx, |view, _, cx| {
            for (destination, copy) in [
                (SendDestination::NextTurn, "已排队到下一回合"),
                (SendDestination::CurrentTurn, "已插话"),
            ] {
                view.input.pending = Some("已发送".into());
                view.input
                    .draft
                    .update(cx, |editor, _| editor.text = "稍后发送".into());
                view.input.receipt(
                    SendReceipt {
                        accepted: true,
                        destination,
                    },
                    IDLE,
                    cx,
                );
                assert_eq!(view.input.notice, Some(copy));
                assert_eq!(view.input.draft.read(cx).text, "稍后发送");
            }
        })
        .unwrap();
    }
}

#[cfg(test)]
pub(crate) mod reconnect_order_tests {
    use super::*;
    include!("../tests/mt-cmp-fourcards-1213/order.rs");
}
