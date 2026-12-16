//! Drafts retain a description of a choice, never its authority to run.
use super::*;
use matou_native_runtime::protocol::{DraftChoice, DraftView};

impl Composer {
    pub(crate) fn draft_view(&self, editor: &crate::rename_input::RenameInput) -> DraftView {
        let mut choice = match &self.selected {
            Some(selected) => Some(Box::new(DraftChoice {
                name: selected.native.clone(),
                source: if selected.key.id.ends_with("-skill") {
                    selected.key.source.clone()
                } else {
                    "command".into()
                },
                token: selected.token.clone(),
                use_body: selected.use_body,
            })),
            None => self.restored.clone(),
        };
        if let Some(c) = &mut choice && c.token.is_some() {
            c.token = editor.composer_token().and_then(Result::ok);
        }
        DraftView {
            caret: editor.composer_cursor().filter(|&at| at != editor.text.len()),
            choice,
        }
    }
}

impl ConversationView {
    pub(super) fn select_choice(&mut self, choice: Choice, cx: &mut Context<Self>) {
        self.composer.restored = None;
        self.composer.selected = Some(choice);
        crate::conversation_input::sync_editor(self, cx);
    }

    pub(in crate::conversation_view) fn restore_draft_view(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.input.authority.as_ref() else { return };
        if self.composer.selected.is_some() || self.input.composing(cx)
            || self.input.draft.read(cx).text != draft.text
        {
            return;
        }
        let view = &draft.view;
        // Ready may replace the editor created by Inspect. Its visual tag
        // survives but the new text editor needs its caret and token again.
        if self.composer.restored.is_some() && self.composer.restored != view.choice { return; }
        if view.caret.is_none() && view.choice.is_none() { return; }
        self.composer.restored = view.choice.clone();
        self.input.draft.update(cx, |editor, _| {
            if let Some(at) = view.caret { editor.restore_composer_caret(at); }
            if let Some(c) = view.choice.as_ref() && let Some(range) = c.token.clone() {
                editor.mark_composer_token(range, c.source != "command");
            }
        });
    }

    /// An explicit click can bind a unique skill with the same source and
    /// spelling. Its ticket always comes from the current card's live catalog.
    pub(super) fn reselect_skill(&mut self, saved: &DraftChoice, w: &mut Window, cx: &mut Context<Self>) {
        if self.composer.restored.as_deref() != Some(saved) || self.locked()
            || self.input.composing(cx) || self.composer.submitted.is_some()
        { return; }
        if saved.source == "command" {
            self.browse(w, cx);
            return;
        }
        let key = self.composer.catalog.as_ref().and_then(|catalog| {
            let mut found = catalog.entries.iter().enumerate().filter(|(_, e)|
                e.kind == Kind::Skill && e.source == saved.source && e.native == saved.name);
            let (index, _) = found.next()?;
            if found.next().is_some() { return None; }
            let key = self.composer.key(index);
            self.composer.lookup(&key)?;
            if let Some(r) = saved.token.as_ref() {
                let editor = self.input.draft.read(cx);
                let prefix = if catalog.dollar { '$' } else { '/' };
                if editor.composer_token() != Some(Ok(r.clone()))
                    || editor.text.get(r.clone())?.strip_prefix(prefix)? != saved.name
                { return None; }
            }
            Some(key)
        });
        self.composer.close();
        self.composer.pending = None;
        if let Some(key) = key {
            self.select_choice(Choice {
                key, native: saved.name.clone(), token: saved.token.clone(), use_body: saved.use_body,
            }, cx);
            self.composer.feedback = None;
        } else if saved.source == "plugin"
            && let Some(i) = self.composer.catalog.as_ref().and_then(|c|
                c.entries.iter().position(|e| e.id == "claude-plugins"))
            && let Some(op) = self.setting_op(self.composer.key(i))
        {
            self.confirm_plugin_reload(op);
        } else {
            self.composer.feedback = Some(self.strip_locale.text(
                "原技能暂不可用，请从加号重新选择", "Saved skill unavailable. Choose a skill from +.",
            ).into());
        }
        w.focus(&self.input.focus);
        cx.notify();
    }
}
