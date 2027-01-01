use super::*;
use matou_native_runtime::protocol::ConversationAction;
use std::sync::atomic::{AtomicU64, Ordering};
pub(super) fn sequence() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}
impl Composer {
    pub(crate) fn has_selection(&self) -> bool {
        self.selected.is_some() || self.restored.is_some() || self.rich
    }
    pub(crate) fn engine_changed(&mut self, state: EngineState) {
        self.cancel_binding();
        if !matches!(state, EngineState::Ready { .. }) {
            if let Some(c) = &mut self.catalog {
                c.control.permission = None;
                c.control.permission_detail = None;
            }
            self.claude_turn = None;
            self.next_setting = None;
            self.applying_setting = None;
        }
        if matches!(state, EngineState::Recovering | EngineState::RecoveryFailed) {
            // Recovery locks the main editor, but an independent worker may
            // still need cleanup. Disconnect or a new session revokes its pool.
            self.reset_owner(false);
        }
        if !matches!(state, EngineState::Ready { waiting: false, .. }) {
            self.close()
        }
    }
    pub(super) fn dispatch(&mut self, locale: InterfaceLocale, req: ComposerRequest) -> bool {
        let ok = self.request.as_ref().is_some_and(|send| send(req));
        self.feedback = (!ok).then(|| {
            locale
                .text(
                    "当前版本未接入，草稿已保留",
                    "Unavailable in this version. Draft kept.",
                )
                .into()
        });
        ok
    }
    pub(super) fn all_skills(&self) -> bool {
        matches!(self.menu, Some(Menu::Browse))
            && self.catalog.as_ref().is_some_and(|c| {
                c.status == Status::Ready
                    && c.entries
                        .iter()
                        .filter(|e| e.kind == Kind::Skill && !e.exact_only)
                        .nth(6)
                        .is_some()
            })
    }
    pub(super) fn rows(&self, text: &str, cx: &App) -> Vec<usize> {
        let Some(c) = &self.catalog else {
            return vec![];
        };
        let word = match &self.menu {
            Some(Menu::Permissions) => {
                return c.entries.iter().enumerate()
                    .filter_map(|(i, e)| matches!(e.id.as_str(), "permission" | "permission-value").then_some(i)).collect();
            }
            Some(menu) if menu.is_model() => return menu.model_rows(&c.entries, cx),
            Some(Menu::Token(r)) => text.get(r.clone()).unwrap_or_default(),
            Some(Menu::Browse | Menu::Skills(_)) => "",
            _ => return vec![],
        };
        if word.starts_with('@') {
            return (0..self.results.len()).collect();
        }
        if c.status != Status::Ready {
            return vec![];
        }
        let all = self.all_skills();
        let skills = matches!(self.menu, Some(Menu::Skills(_)));
        let q = if let Some(Menu::Skills(input)) = &self.menu {
            input.read(cx).text.to_lowercase()
        } else {
            word.get(1..).unwrap_or_default().to_lowercase()
        };
        let slash = word.starts_with('/');
        // The plus menu contains local actions as well. Never flash those as
        // the agent's slash list while the initial project lookup is pending.
        if slash && self.card.is_some() && !self.commands.ready() {
            return vec![];
        }
        let mut skill_count = 0;
        let mut rows: Vec<_> = c
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                if matches!(e.id.as_str(), "model-value" | "effort-value" | "speed-value" | "permission-value")
                    || matches!(e.kind, Kind::Reference | Kind::Directory)
                    || (e.kind == Kind::File || e.id == "compact-task") && !matches!(self.menu, Some(Menu::Browse))
                    || (word.starts_with('$') || skills) && e.kind != Kind::Skill
                    || matches!(self.menu,Some(Menu::Browse)) && (
                        matches!(e.kind,Kind::Model | Kind::Permission | Kind::CopyReply)
                        || e.id == "card-action" && (e.native == "save-draft" && text.trim().is_empty() && self.tray.is_none()
                            || e.native == "files" && !c.references
                            || e.native == "handoff" && self.card.is_none()
                            || e.native == "instructions" && self.project_instructions_name.is_none()))
                {
                    return false;
                }
                if all && e.kind == Kind::Skill && !e.exact_only {
                    skill_count += 1;
                    if skill_count > 6 { return false; }
                }
                if e.id == "card-action" {
                    return matches!(self.menu,Some(Menu::Browse));
                }
                if e.id == "agent-panel" && !slash {
                    return false;
                }
                // The Codex skill menu is a distinct '$' namespace, even
                // while the CLI is starting or a menu refresh fails.
                if slash && c.dollar && self.card.is_some() && e.kind == Kind::Skill {
                    return false;
                }
                if slash && self.commands.ready() && !self.commands.includes(e) {
                    return false;
                }
                if word.starts_with('/') && c.dollar && e.kind == Kind::Skill && e.id != "codex-skill" {
                    // Search may explain a skill, never complete it as a slash command.
                    return e.id == "discovered" && e.exact_only
                        && word.get(1..).is_some_and(|name| e.matches(name));
                }
                if e.kind == Kind::CopyReply {
                    return matches!(self.menu, Some(Menu::Browse))
                        || slash && e.native=="copy" && self.commands.ready() && ("copy".contains(&q) || e.label.contains(&q))
                        || !q.is_empty() && e.matches(&q)
                            && !c.entries.iter().any(|other| other.id == "discovered" && other.kind != Kind::Skill && other.matches(&q));
                }
                if e.exact_only {
                    return !q.is_empty() && e.matches(word.get(1..).unwrap_or(&q));
                }
                q.is_empty()
                    || [&e.label, &e.native]
                        .into_iter()
                        .chain(e.aliases.iter())
                        .any(|n| n.to_lowercase().contains(&q))
            })
            .map(|(i, _)| i)
            .collect();
        rows.sort_by_key(|&i| {
            let e = &c.entries[i];
            if slash && self.commands.ready() {
                return (!e.matches(&q), 0, self.commands.rank(&e.native));
            }
            if matches!(self.menu, Some(Menu::Browse)) {
                let rank = match e.id.as_str() {
                    "file" | "session-plan" | "acp-plan" => 0,
                    "project-file" | "dsh-goal" | "codex-goal" | "native-goal" => 1,
                    "compact" | "compact-task" => 2,
                    "card-action" if e.native=="dictate" => 0,
                    "card-action" if e.native=="handoff" => 4,
                    "card-action" if e.native=="instructions" => 5,
                    "card-action" if e.native=="clear" => 6,
                    "dsh-feedback" | "codex-feedback" => 7,
                    _ => 3,
                };
                return (false, e.browse_group(), rank);
            }
            let order = if q.is_empty() {
                match e.id.as_str() {
                    "file" | "project-file" | "compact" | "compact-task" => 0,
                    "dsh-goal" | "codex-goal" | "native-goal" | "permission" => 1,
                    "session-plan" | "acp-plan" | "model" => 2,
                    "dsh-feedback" | "codex-feedback" | "dsh-archive" | "local-export" => 3,
                    _ => 4,
                }
            } else { 0 };
            (!e.matches(&q), e.group(), order)
        });
        rows
    }
    pub(super) fn entry(&self, i: usize) -> &Entry {
        if self.search.is_some() {
            &self.results[i]
        } else {
            &self.catalog.as_ref().unwrap().entries[i]
        }
    }
    pub(super) fn row_key(&self, i: usize) -> Key {
        if let Some(s) = &self.search {
            let e = &self.results[i];
            Key {
                connection: self.connection,
                scope: s.scope,
                revision: s.revision,
                source: e.source.clone(),
                version: e.version.clone(),
                id: e.id.clone(),
            }
        } else {
            self.key(i)
        }
    }
}
impl Entry {
    pub(super) fn browse_group(&self) -> u8 {
        match self.id.as_str() {
            "file" | "project-file" => 0,
            "card-action" if self.native == "files" => 0,
            "card-action" if self.native == "plan-mode" => 1,
            "session-plan" | "acp-plan" | "compact" | "compact-task" | "codex-review" | "dsh-goal"
            | "codex-goal" | "native-goal" => 1,
            "card-action" if matches!(self.native.as_str(), "dictate" | "save-draft") => 2,
            "claude-plugins" => 4,
            _ if self.kind == Kind::Skill => 4,
            _ => 3,
        }
    }

    pub(super) fn group(&self) -> u8 {
        if self.id=="card-action" {return 4;}
        match self.kind {
            Kind::File => 0,
            Kind::Command(_) if matches!(self.native.as_str(), "goal" | "plan" | "feedback") => 0,
            Kind::Skill => 2,
            Kind::Reference | Kind::Directory => 3,
            _ => 1,
        }
    }
}
impl ConversationView {
    pub(crate) fn install_composer(&mut self, snap: ComposerSnapshot, cx: &mut Context<Self>) {
        if self.provider.map(|p| p.id()) != Some(snap.provider) || self.composer.request.is_none() {
            return;
        }
        let had_next = self.composer.next_setting.is_some();
        self.composer.install(snap);
        self.resume_file_preview(cx);
        if had_next && self.composer.next_setting.is_none() {
            self.cancel_next_setting();
        } else {
            self.reconcile_next_setting();
        }
        if self.composer.material_recover && self.composer.material_pending.is_none() {
            self.material_recovery(cx);
        }
        cx.notify();
    }
    pub(super) fn locked(&self) -> bool {
        self.history_open
            || self.strip_blocked
            || self.strip_read_only
            || self.switch_in_progress
            || self.request_in_flight.is_some()
            || self.pinned_request.is_some()
            || !matches!(self.engine, EngineState::Ready { waiting: false, .. })
            || self
                .composer
                .catalog
                .as_ref()
                .is_some_and(|c| c.control.waiting || c.control.frozen)
    }
    /// Integration may look up a definitive outcome using the captured owner
    /// and operation IDs. Never feed a late delivery event into this path.
    pub fn unconfirmed_operations(&self) -> &[Submit] {
        &self.composer.unconfirmed
    }
    pub fn acknowledge_checked_operation(&mut self, checked: &Submit, cx: &mut Context<Self>) {
        self.composer.unconfirmed.retain(|op| op != checked);
        cx.notify();
    }
    pub(super) fn unresolved_draft(&self) -> Option<&Submit> {
        let d = self.input.authority.as_ref()?;
        self.composer.unconfirmed.iter().find(|op| {
            op.generation == d.generation && op.version == d.version && op.consumes_draft()
        })
    }
    pub(crate) fn permission_reverified(&mut self) {
        self.composer.unconfirmed.retain(|op| !op.changes_policy());
        if matches!(&self.composer.transition, ModeTransition::Unconfirmed(op)
            if matches!(op.kind, TransitionKind::Permission | TransitionKind::EnterPlan
                | TransitionKind::ExitPlan | TransitionKind::ExitPlanForGoal)) {
            self.composer.transition = ModeTransition::Idle;
        }
    }
    pub(crate) fn composer_can_send(&self) -> bool {
        !self.voice_active() && self.composer.file_retry.is_none() && self.input_ready(false)
    }
    pub(super) fn can_prepare_files(&self) -> bool {
        (!self.composer.material_wait || self.composer.material_missing)
            && self.input_available(false)
    }
    pub(crate) fn can_submit_operation(&self, op: Option<&Submit>) -> bool {
        if op.is_some_and(Submit::controls_goal_readonly) {
            return !self.locked() && self.composer.pending.is_none()
                && self.composer.submitted.is_none() && self.composer.catalog.is_some();
        }
        !self.voice_active() && self.composer.file_retry.is_none() && self.input_ready(op.is_some_and(Submit::pauses_goal))
    }
    pub(super) fn input_ready(&self, allow_pause: bool) -> bool {
        !self.composer.material_wait && self.input_available(allow_pause)
    }
    fn input_available(&self, allow_pause: bool) -> bool {
        if self.input.loading_history_edit()
            || self.composer.preparing_files.is_some()
            || self.composer.material_pending.is_some()
            || self.unresolved_draft().is_some()
            || self.composer.unconfirmed.iter().any(Submit::changes_policy)
        {
            return false;
        }
        if self.composer.catalog.is_none() {
            return !self.composer.has_selection() && self.composer.submitted.is_none();
        }
        !self.locked()
            && self.composer.pending.is_none()
            && self.composer.submitted.is_none()
            && self
                .composer
                .catalog
                .as_ref()
                .is_some_and(|c| c.control.blocked.is_none() || allow_pause && c.provider == ProviderId::Dsh)
    }
    pub(crate) fn composer_can_stop(&self) -> bool {
        self.composer.catalog.as_ref().is_none_or(|c| {
            !self.locked()
                && self.composer.stop_id.is_none()
                && c.control.can_stop
                && c.control.expected_turn.is_some()
        })
    }
    pub(crate) fn route_composer_stop(&mut self, cx: &mut Context<Self>) -> Option<bool> {
        let c = self.composer.catalog.as_ref()?;
        if !self.composer_can_stop() {
            return Some(false);
        }
        let op_id = sequence();
        let req = ComposerRequest::Stop {
            op_id,
            scope: c.scope,
            revision: c.revision,
            expected_turn: c.control.expected_turn.clone()?,
        };
        let ok = self.composer.dispatch(self.strip_locale, req);
        if ok {
            self.composer.stop_id = Some(op_id);
        }
        cx.notify();
        Some(ok)
    }
    pub(super) fn open_skills(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.composer.all_skills() || self.locked() {
            return;
        }
        self.composer.close();
        let input = self.menu_search(self.strip_locale.text("搜索技能", "Search skills"), w, cx);
        self.composer.menu = Some(Menu::Skills(input));
        cx.notify();
    }
    pub(in crate::conversation_view) fn refresh_composer_editors(&self, cx: &mut Context<Self>) {
        self.refresh_aside_skins(cx);
        let search = self.composer.menu.as_ref().and_then(Menu::search);
        let goal = self.composer.goal_editor.as_ref().map(|(_, editor)| editor);
        let note = self.composer.feedback_form.as_ref().map(|form| &form.editor);
        for editor in search.into_iter().chain(goal).chain(note) {
            editor.update(cx, |e, cx| {
                e.set_composer_skin(&self.skin);
                cx.notify();
            });
        }
    }
    pub(super) fn menu_search(
        &mut self, placeholder: &str, w: &mut Window, cx: &mut Context<Self>,
    ) -> Entity<crate::rename_input::RenameInput> {
        let input = cx.new(|cx| {
            let mut e = crate::rename_input::RenameInput::session_loader_search(placeholder, cx);
            e.set_composer_skin(&self.skin);
            e
        });
        let mut last = String::new();
        cx.observe(&input, move |v, input, cx| {
            if v.composer.menu.as_ref().and_then(Menu::search) != Some(&input)
                || input.read(cx).text == last { return; }
            last.clone_from(&input.read(cx).text);
            v.composer.activate(0);
            v.composer.navigated = false;
            v.composer.scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        })
        .detach();
        w.focus(&input.read(cx).focus);
        input
    }
    fn menu_focus(&self, cx: &App) -> Option<FocusHandle> {
        Some(self.composer.menu.as_ref()?.search()
            .map_or_else(|| self.input.focus.clone(), |e| e.read(cx).focus.clone()))
    }
    pub(crate) fn menu_handles_tab(&self, reverse: bool, window: &Window, cx: &App) -> bool {
        if let Some(form) = &self.composer.feedback_form {
            return form.ring(cx).iter().any(|handle| handle.is_focused(window));
        }
        (!reverse || self.composer.menu.as_ref().is_some_and(|m| m.is_model() || matches!(m, Menu::Usage(_))))
            && self.menu_focus(cx).is_some_and(|focus| focus.is_focused(window))
    }
    pub(crate) fn sync_composer_focus(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.sync_feedback_focus(w, cx);
        let Some(focus) = self.menu_focus(cx) else { return };
        if self.composer.blur.is_none() {
            self.composer.blur = Some(cx.on_blur(&focus, w, |v, _, cx| {
                v.composer.close();
                cx.notify();
            }));
        }
        if self.composer.menu.is_some() && (!focus.is_focused(w) || self.locked()) {
            self.composer.close();
        }
    }
    pub(super) fn cancel_choice(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.composer.selected.is_none()
            && let Some(task) = self.composer.typed_plan_task(&self.input.draft.read(cx).text,self.strip_locale)
            && let Some(token) = task.token {
            self.composer.close();
            self.input.draft.update(cx, |editor,cx| {
                editor.mark_composer_token(token,false);
                editor.remove_composer_token(cx);
            });
            w.focus(&self.input.focus);
            cx.notify();
            return;
        }
        if matches!(self.composer.mode_pill(), Some(ModePill::Plan)) {
            self.composer.restored = None;
            self.composer.close();
            if let Some(exit) = self.plan_exit_goal_op() {
                self.confirm_policy(exit);
            }
            w.focus(&self.input.focus);
            cx.notify();
            return;
        }
        self.composer.cancel_binding();
        self.composer.close();
        if (self.composer.selected.as_ref().is_some_and(|ch| ch.token.is_some())
            || self.composer.restored.as_ref().is_some_and(|ch| ch.token.is_some()))
            && !self
                .input
                .draft
                .update(cx, |e, cx| e.remove_composer_token(cx))
        {
            self.composer.feedback = Some(
                self.strip_locale
                    .text(
                        "原文已改动，请删除或重新选择指令",
                        "Text changed. Delete the command or select it again.",
                    )
                    .into(),
            );
        } else {
            self.composer.selected = None;
            self.composer.restored = None;
            self.composer.feedback = None;
            crate::conversation_input::sync_editor(self, cx);
        }
        w.focus(&self.input.focus);
        cx.notify();
    }

    pub(crate) fn composer_edited(&mut self, cx: &mut Context<Self>) {
        let editor = self.input.draft.read(cx);
        // Removing the slash token notifies the editor on the next GPUI
        // update. That notification belongs to the panel just opened.
        if editor.text.is_empty()
            && matches!(
                self.composer.menu,
                Some(
                    Menu::CommandPanel(_)
                        | Menu::Efforts
                        | Menu::Speeds
                        | Menu::Models
                        | Menu::Permissions
                )
            )
        {
            return;
        }
        if !editor.composing() && let Some(saved) = &mut self.composer.restored
            && saved.token.is_some()
        {
            match editor.composer_token() {
                Some(Ok(range)) => saved.token = Some(range),
                None => self.composer.restored = None,
                Some(Err(())) => {}
            }
        }
        if !editor.composing()
            && let Some(ch) = &mut self.composer.selected
            && ch.token.is_some()
        {
            match editor.composer_token() {
                Some(Ok(range)) => ch.token = Some(range),
                Some(Err(())) => {
                    // A changed spelling cannot authorize a send or removal.
                    // Still offer completions so the user can select it again.
                    self.composer.cancel_binding();
                    self.composer.close();
                }
                None => {
                    self.composer.selected = None;
                    self.composer.cancel_binding();
                    self.composer.feedback = None;
                    self.composer.close();
                    return;
                }
            }
        }
        let Some(c) = &self.composer.catalog else {
            return;
        };
        let (dollar, references) = (c.dollar, c.references);
        let e = self.input.draft.read(cx);
        let dirty = e.journal.as_ref().is_some_and(|j| !j.pending.is_empty());
        if dirty || e.composing() {
            if !self.composer.pending.as_ref().is_some_and(|op| op.is_session_switch() || op.controls_goal_readonly()) {
                self.composer.cancel_binding();
            }
            self.composer.feedback = None;
        }
        let token = e
            .composer_cursor()
            .and_then(|pos| trigger(&e.text, pos))
            .filter(|r| match e.text.as_bytes()[r.start] {
                b'$' => dollar,
                b'@' => references,
                _ => true,
            });
        if !dirty {
            if matches!(&self.composer.menu,Some(Menu::Token(r)) if token.as_ref()!=Some(r)) {
                self.composer.close()
            }
            return;
        }
        let continuing = matches!(&self.composer.menu,Some(Menu::Token(old)) if token.as_ref().is_some_and(|t|t.start==old.start));
        self.composer.close();
        if self.locked() {
            return;
        }
        let Some(token) = token else { return };
        let Some((matou_native_runtime::protocol::DraftEdit::Replace { .. }, insert)) =
            e.journal.as_ref().and_then(|j| j.pending.back())
        else {
            return;
        };
        if insert.contains(['\n', '\r'])
            || !e.composer_typing() && insert.chars().count() > 1 && insert.is_ascii()
                && !(token.start==0 && token.end==e.text.len() && insert.starts_with('/'))
        {
            return;
        }
        if e.composer_token() == Some(Ok(token.clone())) && self.composer.selected.as_ref().is_some_and(|ch| {
            ch.token.as_ref() == Some(&token)
                && self
                    .composer
                    .lookup(&ch.key)
                    .is_some_and(|entry| entry.matches(&e.text[token.start + 1..token.end]))
        }) {
            return;
        }
        let starts_slash = matches!(e.text.as_bytes().get(token.start), Some(b'/') | Some(b'$'))
            && (!continuing || token.len() == 1);
        self.composer.menu = Some(Menu::Token(token));
        if starts_slash {
            self.composer.request_commands();
        }
        self.sync_composer_draft(cx);
    }
    pub(crate) fn sync_composer_draft(&mut self, cx: &mut Context<Self>) {
        self.resume_file_preview(cx);
        let Some(d) = &self.input.authority else {
            return;
        };
        if self
            .composer
            .pending
            .as_ref()
            .is_some_and(|p| !p.is_session_switch() && !p.controls_goal_readonly() && (p.version != d.version || p.generation != d.generation))
        {
            self.composer.cancel_binding()
        }
        if matches!(&self.composer.menu, Some(Menu::Confirm(op)) if !op.is_session_switch() && !op.controls_goal_readonly() && (op.generation!=d.generation || op.version!=d.version))
        {
            self.composer.close();
        }
        if self
            .composer
            .search
            .as_ref()
            .is_some_and(|s| s.generation != d.generation || s.version != d.version)
        {
            self.composer.search = None;
            self.composer.results.clear();
            self.composer.search_status = None;
            self.composer.search_coverage = Default::default();
        }
        let Some(Menu::Token(range)) = &self.composer.menu else {
            return;
        };
        let editor = self.input.draft.read(cx);
        let text = &editor.text;
        if editor.composer_cursor() != Some(range.end)
            || trigger(text, range.end).as_ref() != Some(range)
        {
            self.composer.close();
            return;
        }
        if text != &d.text || !text[range.clone()].starts_with('@') {
            return;
        }
        if self.composer.search_status != Some(Status::Failed)
            && self.composer.search.as_ref().is_some_and(|s| {
                s.range == *range && s.generation == d.generation && s.version == d.version
            })
        {
            return;
        }
        let Some(c) = &self.composer.catalog else {
            return;
        };
        self.composer.folders.clear();
        let s = Search {
            directory: None,
            other: false,
            scope: c.scope,
            revision: c.revision,
            seq: sequence(),
            range: range.clone(),
            word: text[range.clone()].into(),
            generation: d.generation.clone(),
            version: d.version,
        };
        self.request_paths(s);
    }

    fn request_paths(&mut self, s: Search) {
        self.composer.results.clear();
        self.composer.search_coverage = Default::default();
        self.composer.scroll.set_offset(point(px(0.), px(0.)));
        self.composer.search = Some(s.clone());
        self.composer.search_status = Some(
            if self.composer.dispatch(
                self.strip_locale,
                ComposerRequest::Material(Material::Search(s)),
            ) {
                Status::Loading
            } else {
                Status::Failed
            },
        );
    }
    pub(super) fn browse_folder(&mut self, key: Option<&Key>, cx: &mut Context<Self>) {
        let Some(mut search) = self.composer.search.clone() else { return };
        if self.locked() || self.input.composing(cx) || self.composer.material_pending.is_some()
            || (self.composer.material_wait && !self.composer.material_missing)
            || self.composer.submitted.is_some()
            || self.input.authority.as_ref().is_none_or(|d| {
                d.generation != search.generation || d.version != search.version
                    || d.text != self.input.draft.read(cx).text
            })
        {
            return;
        }
        if let Some(key) = key {
            let Some((_, row)) = self.composer.results.iter().enumerate().find(|(i, row)| {
                row.kind == Kind::Directory && row.disabled.is_none() && &self.composer.row_key(*i) == key
            }) else { return };
            self.composer.folders.push((row.id.clone(), row.label.clone()));
        } else if self.composer.folders.pop().is_none() {
            return;
        }
        search.directory = self.composer.folders.last().map(|(id, _)| id.clone());
        search.seq = sequence();
        self.request_paths(search);
        cx.notify();
    }
    /// The material owner keeps the handles and bytes, the desktop owns placement.
    pub fn set_material_tray(
        &mut self,
        render: impl Fn(&mut Context<Self>) -> AnyElement + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.composer.catalog.is_some() {
            self.composer.tray = Some(Arc::new(render));
            cx.notify()
        }
    }
    pub fn composer_material(&mut self, intent: Material, cx: &mut Context<Self>) -> bool {
        if self.locked() || self.composer.catalog.is_none() || self.input.composing(cx) {
            return false;
        }
        self.composer.cancel_binding();
        self.composer.close();
        let accepted = self
            .composer
            .dispatch(self.strip_locale, ComposerRequest::Material(intent));
        cx.notify();
        accepted
    }
    pub fn composer_results(
        &mut self,
        search: Search,
        status: Status,
        items: Vec<Entry>,
        coverage: matou_native_runtime::protocol::ReferenceCoverage,
        cx: &mut Context<Self>,
    ) {
        if self.composer.search.as_ref() != Some(&search) || self.locked() {
            return;
        }
        if !self.input.authority.as_ref().is_some_and(|d| {
            d.generation == search.generation
                && d.version == search.version
                && d.text == self.input.draft.read(cx).text
        }) {
            return;
        }
        self.composer.results = items
            .into_iter()
            .filter(|e| matches!(e.kind, Kind::Reference | Kind::Directory) && !e.exact_only)
            .collect();
        if status != Status::Ready {
            self.composer.results.clear()
        }
        self.composer.search_status = Some(status);
        self.composer.search_coverage = coverage;
        self.composer.activate(0);
        cx.notify();
    }
    fn request_first_hint(&self) -> &'static str {
        self.strip_locale.text("先处理上方请求", "Respond to the request above first.")
    }
    pub(super) fn browse(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.context_popover_open = false;
        let open = self.composer.menu != Some(Menu::Browse);
        self.composer.close();
        if self.locked() {
            self.composer.feedback = Some(self.request_first_hint().into());
        } else if open && !self.input.composing(cx) {
            w.focus(&self.input.focus);
            self.composer.menu = Some(Menu::Browse);
            if let Some(c) = &self.composer.catalog
                && c.status == Status::Loading
            {
                self.composer
                    .dispatch(self.strip_locale, ComposerRequest::Refresh(c.scope));
            }
        }
        cx.notify();
    }
    pub(super) fn permission_idle(&self) -> bool {
        matches!(self.engine, EngineState::Ready { idle: true, waiting: false, root_running: false, background_tasks: 0 })
            && self.composer_can_send() && self.composer.unconfirmed.is_empty()
            && self.composer.next_setting.is_none()
    }
    fn open_setting(&mut self, key: Key, cx: &mut Context<Self>) {
        if key.id == "permission" && self.composer.catalog.as_ref()
            .is_some_and(|c| c.entries.iter().any(|e| e.id == "permission-value"))
        {
            self.composer.close();
            if self.permission_idle() {
                self.composer.menu = Some(Menu::Permissions);
            } else {
                self.composer.feedback = Some(self.strip_locale.text(
                    "请等当前任务和待确认操作结束后再调整权限",
                    "Wait for tasks and pending requests to finish before changing permissions.",
                ).into());
            }
        } else if key.id == "model"
            && self
                .composer
                .catalog
                .as_ref()
                .is_some_and(|c| c.entries.iter().any(|e| e.id == "model-value"))
        {
            self.composer.close();
            self.composer.menu = Some(Menu::Models);
        } else {
            self.composer
                .dispatch(self.strip_locale, ComposerRequest::Open(key));
        }
        cx.notify();
    }
    pub(super) fn choose(&mut self, key: Key, tab: bool, w: &mut Window, cx: &mut Context<Self>) {
        if key.id == "model"
            && matches!(self.engine, EngineState::Ready { waiting: true, .. })
            && self.composer.catalog.as_ref().is_some_and(|c| c.provider == ProviderId::Claude)
        {
            self.composer.close();
            self.composer.feedback = Some(self.request_first_hint().into());
            cx.notify();
            return;
        }
        if self.locked() || self.input.composing(cx) || self.composer.submitted.is_some() {
            return;
        }
        if (key.id.starts_with("permission") || key.id == "session-plan") && self.composer.pending.is_some() { return; }
        self.composer.cancel_binding();
        self.composer.feedback = None;
        let editor = self.input.draft.read(cx);
        let token = match &self.composer.menu {
            Some(Menu::Token(r)) => {
                if editor.composer_cursor() != Some(r.end)
                    || trigger(&editor.text, r.end).as_ref() != Some(r)
                {
                    return;
                }
                Some(r.clone())
            }
            _ => None,
        };
        if let Some(s) = self.composer.search.clone() {
            if s.other || key.source != "path" {
                return;
            }
            if tab && self.composer.results.iter().any(|e| e.id == key.id && e.kind == Kind::Directory) {
                self.browse_folder(Some(&key), cx);
                return;
            }
            if self
                .composer
                .results
                .iter()
                .enumerate()
                .any(|(i, e)| self.composer.row_key(i) == key && e.disabled.is_none())
                && editor.text.get(s.range.clone()) == Some(s.word.as_str())
                && self.composer.material_pending.is_none()
                && (!self.composer.material_wait || self.composer.material_missing)
                && self.composer.dispatch(
                    self.strip_locale,
                    ComposerRequest::Material(Material::Select(s.clone(), key)),
                )
            {
                self.composer.material_pending = Some(s.seq);
                self.composer.close()
            }
            cx.notify();
            return;
        }
        if key.id == "permission" && matches!(self.composer.menu, Some(Menu::Permissions)) {
            self.composer.close();
            w.focus(&self.input.focus);
            cx.notify();
            return;
        }
        if key.id == "permission-value" || (key.id == "session-plan" && token.is_none()) {
            let visible = match self.composer.menu {
                Some(Menu::Permissions) => key.id == "permission-value",
                Some(Menu::Browse) => key.id == "session-plan",
                _ => false,
            };
            if !visible || self.composer.lookup(&key).is_none() { return; }
            let Some(op) = self.setting_op(key) else { return };
            self.composer.close();
            self.choose_plan_or_policy(op,cx);
            w.focus(&self.input.focus);
            cx.notify();
            return;
        }
        if matches!(
            key.id.as_str(),
            "model-value" | "effort-value" | "speed-value"
        ) {
            if !self.composer.visible_model_choice(&key, cx) {
                return;
            }
            if self.composer.lookup(&key).is_none() {
                self.composer.close();
                w.focus(&self.input.focus);
                cx.notify();
                return;
            }
            let Some(d) = self.input.authority.as_ref() else {
                return;
            };
            let c = self.composer.catalog.as_ref().unwrap();
            if matches!(c.provider, ProviderId::Codex | ProviderId::Claude)
                && matches!(self.engine, EngineState::Ready { root_running: true, .. })
            {
                if key.id == "speed-value" {
                    return;
                }
                let turn = if c.provider == ProviderId::Claude {
                    self.composer.claude_turn.clone()
                } else {
                    c.control.expected_turn.clone()
                };
                let Some(turn) = turn else { return };
                let marker = self.strip_locale.text("下轮生效", "Next turn");
                self.composer.next_setting = Some(NextSetting {
                    label: format!("{marker} · {}", key.version),
                    key,
                    generation: d.generation.clone(),
                    turn,
                    ended_at_revision: None,
                });
            } else {
                self.bind_setting(key);
            }
            self.composer.close();
            w.focus(&self.input.focus);
            cx.notify();
            return;
        }
        let Some(e) = self.composer.lookup(&key).cloned() else {
            return;
        };
        if e.id == "card-action" {
            if !tab && matches!(self.composer.menu,Some(Menu::Browse)) {
                self.open_card_action(&e.native, w, cx);
            }
            return;
        }
        if e.id == "agent-panel" && !tab {
            if token.as_ref().is_some_and(|r| {
                !editor.text[..r.start].trim().is_empty() || !editor.text[r.end..].trim().is_empty()
            }) {
                self.composer.feedback = Some(
                    self.strip_locale
                        .text(
                            "请单独使用这条指令，草稿已保留",
                            "Use this command on its own. Draft kept.",
                        )
                        .into(),
                );
            } else {
                self.open_agent_panel(key, cx);
            }
            w.focus(&self.input.focus);
            cx.notify();
            return;
        }
        if e.kind == Kind::CopyReply {
            if !tab && self.composer.menu.is_some() && self.composer.rows(&editor.text, cx).iter()
                .any(|&i| self.composer.row_key(i) == key) {
                self.copy_reply(w, cx);
            }
            return;
        }
        if matches!(e.kind, Kind::Export | Kind::Archive | Kind::Diff) && (!tab || token.is_none()) {
            if let Some(range) = &token && (!editor.text[..range.start].trim().is_empty()
                || !editor.text[range.end..].trim().is_empty()) {
                self.composer.feedback = Some(self.strip_locale.text(
                    "请单独使用这条指令，草稿已保留", "Use this command on its own. Draft kept.",
                ).into());
            } else if e.kind == Kind::Diff {
                self.open_diff(key, cx);
            } else {
                self.open_export(key, cx);
            }
            w.focus(&self.input.focus);
            cx.notify();
            return;
        }
        if matches!(e.id.as_str(),"dsh-feedback"|"codex-feedback") && token.is_none() {
            if let Some(op) = self.setting_op(key) { self.open_feedback(op, cx); }
            return;
        }
        if matches!(e.id.as_str(), "acp-usage" | "claude-plugins") && token.is_none() {
            if !matches!(self.composer.menu, Some(Menu::Browse)) { return; }
            let Some(op) = self.setting_op(key) else { return };
            self.composer.close();
            if op.binding.key.id == "claude-plugins" {
                self.confirm_plugin_reload(op);
            } else {
                self.query_usage(op);
            }
            w.focus(&self.input.focus);
            cx.notify();
            return;
        }
        if e.id == "compact-task" || e.id == "acp-plan" && token.is_none() {
            if token.is_some() || !matches!(self.composer.menu, Some(Menu::Browse)) { return; }
            let key = if e.id == "compact-task" { Key { id: "compact".into(), ..key } } else { key };
            if self.composer.lookup(&key).is_none() { return; }
            self.composer.close();
            self.composer.feedback = None;
            let native = self.composer.lookup(&key).unwrap().native.clone();
            self.select_choice(Choice { native, key, token: None, use_body: true }, cx);
            w.focus(&self.input.focus);
            cx.notify();
            return;
        }
        if e.id == "codex-review" && token.is_none() {
            if let Some(op) = self.setting_op(key) {
                self.composer.close();
                self.open_review(op, cx);
                w.focus(&self.input.focus);
            }
            return;
        }
        if key.is_goal() && token.is_none() {
            if e.disabled.is_none() && matches!(self.composer.menu, Some(Menu::Browse)) {
                self.composer.close();
                self.select_goal_draft(cx);
                w.focus(&self.input.focus);
            }
            return;
        }
        if let Some(t) = &token {
            let prefix = if e.kind == Kind::Skill && self.composer.catalog.as_ref().unwrap().dollar
            {
                "$"
            } else {
                "/"
            };
            let word = if e.id == "session-plan" && e.version == "plan-off" {
                "/plan off".to_owned()
            } else {
                format!("{prefix}{}", e.native)
            };
            let end = t.start + word.len();
            if tab || !matches!(e.kind, Kind::Model | Kind::Permission | Kind::File) {
                let skill = e.kind == Kind::Skill;
                if editor.text[t.clone()] != word {
                    self.input
                        .draft
                        .update(cx, |e, cx| e.complete_word(t.clone(), &word, cx));
                }
                if self.input.draft.read(cx).text.get(t.start..end) != Some(&word) {
                    return;
                }
                let end = if e.id == "session-plan" { t.start + "/plan".len() } else { end };
                self.input
                    .draft
                    .update(cx, |e, _| e.mark_composer_token(t.start..end, skill));
                self.select_choice(Choice {
                    native: e.native,
                    key,
                    token: Some(t.start..end),
                    use_body: false,
                }, cx);
                self.composer.close();
                w.focus(&self.input.focus);
                cx.notify();
                return;
            }
        }
        self.composer.cancel_binding();
        self.composer.close();
        w.focus(&self.input.focus);
        if key.id == "compact" {
            self.composer.feedback = None;
        }
        match e.kind {
            Kind::Model | Kind::Permission => {
                self.open_setting(key, cx);
                if matches!(self.composer.menu, Some(Menu::Models | Menu::Permissions))
                    && let Some(range) = token
                    && range.start == 0
                    && range.end == self.input.draft.read(cx).text.len()
                {
                    self.composer.selected = None;
                    self.composer.restored = None;
                    self.input
                        .draft
                        .update(cx, |e, cx| e.complete_word(range, "", cx));
                }
            }
            Kind::File => {
                self.pick_materials(e.id == "project-file", cx);
            }
            _ => {
                self.select_choice(Choice {
                    native: e.native,
                    key,
                    token: None,
                    use_body: false,
                }, cx)
            }
        }
        cx.notify();
    }
    pub(super) fn switch_this_card_to_terminal(&mut self, cx: &mut Context<Self>) {
        self.composer.close();
        self.composer.selected = None;
        self.composer.restored = None;
        self.composer.feedback = None;
        let current = self.input.draft.read(cx).text.clone();
        if matches!(current.trim(), "/terminal" | "/cli") {
            self.input
                .draft
                .update(cx, |e, cx| e.complete_word(0..current.len(), "", cx));
            self.sync_composer_draft(cx);
        }
        if self.agent_card_action.is_some() {
            self.composer.continuation.deferred =
                Some(crate::conversation_view::AgentCardAction::SwitchToTerminal);
        }
        cx.notify();
    }

    pub(crate) fn route_composer(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        if self.composer.feedback_form.is_some() || matches!(self.composer.menu, Some(Menu::Confirm(_))) {
            return true;
        }
        match self.composer.mode_pill() {
            Some(ModePill::ExitingPlanForGoal) => {
                self.composer.feedback = Some(self.strip_locale.text("正在退出计划模式…", "Leaving plan mode…").into());
                return true;
            }
            Some(ModePill::Intent(DraftIntent::GoalDraft)) => {
                if !self.submit_goal_objective(cx) {
                    self.composer.feedback = Some(self.strip_locale.text("目标尚不可用，草稿已保留", "Goal unavailable. Draft kept.").into());
                }
                return true;
            }
            _ => {}
        }
        let Some(c) = &self.composer.catalog else {
            return self.composer.has_selection();
        };
        let expected_turn = c.control.expected_turn.clone();
        let (connection, scope, revision) = (c.connection, c.scope, c.revision);
        if matches!(self.composer.menu, Some(Menu::Confirm(_) | Menu::Usage(_))) {
            return true;
        }
        self.composer.close();
        if text.trim_start().split_whitespace().next() == Some("/review")
            && let Some(reason) = self.composer.catalog.as_ref().and_then(|c| c.entries.iter()
                .find(|e| e.id == "codex-review")?.disabled.as_ref())
        {
            self.composer.feedback = Some(reason.clone());
            cx.notify();
            return true;
        }
        if let Some(token) = self
            .composer
            .selected
            .as_ref()
            .and_then(|ch| ch.token.as_ref())
            && self.input.draft.read(cx).composer_token() != Some(Ok(token.clone()))
        {
            self.composer.feedback = Some(
                self.strip_locale
                    .text(
                        "原文已改动，请删除或重新选择指令",
                        "Text changed. Delete the command or select it again.",
                    )
                    .into(),
            );
            cx.notify();
            return true;
        }
        match self.composer.plan(self.strip_locale, text) {
            Ok(Plan::Open(key)) if matches!(key.id.as_str(), "local-export" | "dsh-archive") => self.open_export(key, cx),
            Ok(Plan::Open(key)) if key.id == "local-diff" => self.open_diff(key, cx),
            Ok(Plan::Text) if self.composer.rich && expected_turn.is_none() => {
                let Some(d) = &self.input.authority else {
                    return true;
                };
                let key = Key {
                    connection,
                    scope,
                    revision,
                    source: "owner".into(),
                    id: "materials".into(),
                    version: "1".into(),
                };
                self.bind(Submit {
                    selected_skill_token: false,
                    feedback: None,
                    goal: None,
                    op_id: sequence(),
                    expected_turn: None,
                    generation: d.generation.clone(),
                    version: d.version,
                    binding: Binding {
                        key,
                        token: None,
                        args: 0..0,
                        consume: 0..text.len(),
                        follow_up: false,
                    },
                });
            }
            Ok(_) if self.composer.rich => {
                self.composer.feedback = Some(
                    self.strip_locale
                        .text("请单独发送材料", "Send materials separately.")
                        .into(),
                )
            }
            Ok(Plan::Text) if expected_turn.is_some() => {
                let Some(d) = &self.input.authority else {
                    return true;
                };
                let key = Key {
                    connection,
                    scope,
                    revision,
                    source: "turn".into(),
                    id: "steer".into(),
                    version: "1".into(),
                };
                self.bind(Submit {
                    selected_skill_token: false,
                    feedback: None,
                    goal: None,
                    op_id: sequence(),
                    expected_turn,
                    generation: d.generation.clone(),
                    version: d.version,
                    binding: Binding {
                        key,
                        token: None,
                        args: 0..text.len(),
                        consume: 0..text.len(),
                        follow_up: false,
                    },
                });
            }
            Ok(Plan::Text) => return false,
            Err(msg) => self.composer.feedback = Some(msg.into()),
            Ok(Plan::Open(key)) if key.id == "local-copy" => self.copy_command(cx),
            Ok(Plan::Open(key)) if key.id == "agent-panel" => self.open_agent_panel(key, cx),
            Ok(Plan::Open(k)) => {
                self.open_setting(k, cx);
            }
            Ok(Plan::Bind(binding)) => {
                let Some(d) = &self.input.authority else {
                    return true;
                };
                let op = Submit {
                    selected_skill_token: self.composer.selected.as_ref().is_some_and(|choice| {
                        choice.key == binding.key && choice.token.is_some() && choice.token == binding.token
                            && self.composer.lookup(&choice.key).is_some_and(|e| e.kind == Kind::Skill)
                    }),
                    feedback: None,
                    goal: None,
                    op_id: sequence(),
                    expected_turn,
                    generation: d.generation.clone(),
                    version: d.version,
                    binding,
                };
                if op.binding.key.is_goal() {
                    self.open_goal(op, cx);
                } else if matches!(
                    op.binding.key.id.as_str(),
                    "dsh-feedback" | "codex-feedback"
                ) {
                    self.open_feedback(op, cx);
                } else if op.binding.key.id == "codex-review" {
                    self.open_review(op, cx);
                } else if op.binding.key.source == "mcp" {
                    if self.permission_idle() && !self.composer.rich {
                        self.composer.activate(0);
                        self.composer.menu = Some(Menu::Confirm(op));
                    } else {
                        self.composer.feedback = Some(self.strip_locale.text(
                            "请在会话空闲时单独请求 MCP 提示词", "Request the MCP prompt on its own when idle."
                        ).into());
                    }
                } else if op.binding.key.id == "claude-plugins" {
                    self.confirm_plugin_reload(op);
                } else if op.binding.key.id == "acp-usage" {
                    self.query_usage(op);
                } else if op.binding.key.id == "acp-plan" {
                    if self.permission_idle() && !self.composer.rich {
                        self.composer.activate(0);
                        self.composer.menu = Some(Menu::Confirm(op));
                    } else {
                        self.composer.feedback = Some(self.strip_locale.text(
                            "请等本轮结束并移除附件后再发送计划任务",
                            "Finish this turn and remove attachments before sending a plan task."
                        ).into());
                    }
                } else if op.changes_policy() {
                    self.confirm_policy(op);
                } else if op.binding.follow_up {
                    self.composer.activate(2);
                    self.composer.menu = Some(Menu::Confirm(op))
                } else {
                    self.bind(op)
                }
            }
        }
        cx.notify();
        true
    }
    pub(super) fn confirm_plugin_reload(&mut self, op: Submit) {
        if !self.permission_idle() {
            self.composer.feedback = Some(self.strip_locale.text(
                "请等当前任务结束后再加载插件", "Wait for this task to finish before reloading plugins."
            ).into());
        } else if self.composer.rich && op.binding.token.is_some() {
            self.composer.feedback = Some(self.strip_locale.text(
                "请从加号菜单重新加载插件，保留附件", "Reload plugins from + to keep attachments."
            ).into());
        } else {
            self.composer.feedback = None;
            self.composer.activate(0);
            self.composer.menu = Some(Menu::Confirm(op));
        }
    }
    fn query_usage(&mut self, op: Submit) {
        if !self.permission_idle() {
            self.composer.feedback = Some(self.strip_locale.text(
                "请等当前任务结束再查看用量", "Wait for this task to finish before checking usage."
            ).into());
        } else if self.composer.rich && op.binding.token.is_some() {
            self.composer.feedback = Some(self.strip_locale.text(
                "请从加号菜单查看用量，附件会保留", "Open Session usage from + to keep your attachments."
            ).into());
        } else {
            self.bind(op)
        }
    }

    pub(super) fn select_goal_draft(&mut self, cx: &mut Context<Self>) {
        if self.composer.transition.in_flight() || self.composer.submitted.is_some() { return; }
        if self.composer.current_goal().is_some() {
            self.composer.feedback=Some(self.strip_locale.text("请先在上方处理现有目标。","Manage the existing goal above first.").into());
            return;
        }
        if self.composer.facts.plan.active() {
            if let Some(exit) = self.plan_exit_goal_op() {
                self.composer.select_goal_after_exit = Some(exit.op_id);
                self.confirm_policy(exit);
            }
            return;
        }
        let Some(catalog) = &self.composer.catalog else { return };
        let Some(index) = catalog.entries.iter().position(|entry|
            entry.disabled.is_none() && matches!(entry.id.as_str(), "dsh-goal" | "native-goal" | "codex-goal")
        ) else { return };
        let key = self.composer.key(index);
        self.select_choice(Choice { native: "goal".into(), key, token: None, use_body: true }, cx);
    }

    pub(super) fn choose_plan_or_policy(&mut self, op: Submit, cx: &mut Context<Self>) {
        if matches!(op.binding.key.version.as_str(), "plan" | "plan-on") && self.composer.facts.goal_active()
        {
            let Some((key, goal)) = self.composer.current_goal() else {
                return;
            };
            if !goal.allows(matou_native_runtime::protocol::GoalChoice::Pause) {
                self.composer.feedback = Some(
                    self.strip_locale
                        .text("请先停止当前目标。", "Stop the current goal first.")
                        .into(),
                );
                return;
            }
            self.composer.confirm_plan_after_pause = Some((op.op_id, key));
            cx.notify();
            self.composer.activate(0);
            self.composer.menu = Some(Menu::Confirm(op));
        } else {
            self.confirm_policy(op);
        }
    }

    // Only the combined action's explicit confirmation can interrupt a goal.
    pub(super) fn pause_then_enter_plan(&mut self, plan: Key, cx: &mut Context<Self>) {
        use matou_native_runtime::protocol::{GoalChoice, GoalDecision};
        if !self.composer.facts.goal_active() || self.composer.lookup(&plan).is_none()
            || !matches!(plan.id.as_str(), "permission-value" | "session-plan")
            || !matches!(plan.version.as_str(), "plan" | "plan-on") { return; }
        let Some((goal, view)) = self.composer.current_goal() else { return };
        if !view.allows(GoalChoice::Pause) { return; }
        let Some(mut pause) = self.setting_op(goal) else { return };
        pause.goal = Some(GoalDecision::Confirm(GoalChoice::Pause));
        self.composer.enter_plan_after_pause = Some((pause.op_id, plan));
        self.submit_goal_control(pause, cx);
    }

    fn finish_mode_switch(&mut self, op_id: u64, applied: bool, cx: &mut Context<Self>) {
        if self.composer.select_goal_after_exit == Some(op_id) {
            self.composer.select_goal_after_exit = None;
            if applied && self.composer.selected.is_none()
                && self.composer.facts.can_start_goal(&self.composer.transition)
            {
                self.select_goal_draft(cx);
            }
        }
        if let Some((_, plan)) = self.composer.enter_plan_after_pause.take_if(|(id, _)| *id == op_id) {
            if !applied || !self.composer.facts.goal.as_ref().is_some_and(|g|
                g.phase == matou_native_runtime::protocol::GoalPhase::Paused) { return; }
            let Some(catalog) = self.composer.catalog.as_ref().filter(|c|
                c.connection == plan.connection && c.scope == plan.scope) else { return };
            if let Some(index) = catalog.entries.iter().position(|e| e.id == plan.id
                && e.version == plan.version && e.disabled.is_none())
                && let Some(op) = self.setting_op(self.composer.key(index)) {
                self.confirm_policy(op);
            }
        }
    }

    pub(super) fn confirm_policy(&mut self, op: Submit) {
        let op_id = op.op_id;
        if !self.permission_idle() {
            self.composer.feedback = Some(self.strip_locale.text(
                "请等当前任务结束再切换模式", "Wait for this task to finish before switching modes."
            ).into());
        } else if op.binding.key.id == "session-plan" && self.composer.rich {
            self.composer.feedback = Some(self.strip_locale.text(
                "请先移除附件再切换计划模式", "Remove the attachments before changing plan mode."
            ).into());
        } else if !op.binding.sends_plan_task() && self.composer.catalog.as_ref().and_then(|catalog| {
            self.composer.facts.permission.and_then(|fact| fact.policy_change(
                catalog.provider, &op.binding.key.id, &op.binding.key.source, &op.binding.key.version,
                self.composer.facts.plan.prior_permission(),
            ))
        }).is_some_and(|change| !change.requires_confirmation())
        {
            self.composer.feedback = None;
            self.bind(op);
        } else {
            self.composer.activate(0);
            self.composer.menu = Some(Menu::Confirm(op));
            return;
        }
        if self.composer.pending.as_ref().is_none_or(|p| p.op_id != op_id) {
            self.composer.cancel_goal_exit(op_id);
        }
    }

    fn open_review(&mut self, op: Submit, cx: &mut Context<Self>) {
        if !self.permission_idle() || self.composer.rich {
            self.composer.feedback = Some(self.strip_locale.text(
                "请等本轮结束并移除附件后再审查", "Finish this turn and remove attachments before reviewing."
            ).into());
        } else if op.binding.review_target(&self.input.draft.read(cx).text).is_none() {
            self.composer.feedback = Some(self.strip_locale.text(
                "请用 /review、/review --base 分支、/review --commit 提交号，或在同一行写审查要求",
                "Use /review, /review --base branch, /review --commit SHA, or give one line of review instructions."
            ).into());
        } else {
            self.composer.feedback = None;
            self.bind(op);
        }
        cx.notify();
    }
    fn bind_setting(&mut self, key: Key) {
        if let Some(op) = self.setting_op(key) { self.bind(op); }
    }
    pub(super) fn setting_op(&self, key: Key) -> Option<Submit> {
        let d = self.input.authority.as_ref()?;
        Some(Submit {
            selected_skill_token: false,
            feedback: None,
            goal: None,
            op_id: sequence(),
            generation: d.generation.clone(),
            version: d.version,
            expected_turn: None,
            binding: Binding {
                key,
                token: None,
                args: 0..0,
                consume: 0..0,
                follow_up: false,
            },
        })
    }

    pub(in crate::conversation_view) fn observe_setting_turn(
        &mut self,
        envelope: &matou_native_runtime::conversation::EventEnvelope,
    ) {
        use matou_native_runtime::conversation::ConversationEvent;
        if envelope.meta.provider == ProviderId::Claude {
            match &envelope.event {
                ConversationEvent::TurnStarted { turn_id } => self.composer.claude_turn = Some(turn_id.clone()),
                ConversationEvent::Ready => self.composer.claude_turn = None,
                ConversationEvent::TurnEnded { turn_id, .. }
                    if self.composer.claude_turn.as_ref() == Some(turn_id) =>
                {
                    self.composer.claude_turn = None;
                }
                _ => {}
            }
        }
        let Some(next) = &mut self.composer.next_setting else { return };
        match &envelope.event {
            ConversationEvent::TurnEnded { turn_id, .. }
                if matches!(envelope.meta.provider, ProviderId::Codex | ProviderId::Claude)
                    && self.composer.catalog.as_ref().is_some_and(|c| c.provider == envelope.meta.provider)
                    && *turn_id == next.turn =>
            {
                next.ended_at_revision = self.composer.catalog.as_ref().map(|c| c.revision);
            }
            ConversationEvent::Ready | ConversationEvent::TurnStarted { .. } => {
                self.cancel_next_setting();
            }
            _ => {}
        }
    }

    fn cancel_next_setting(&mut self) {
        self.composer.next_setting = None;
        self.composer.feedback = Some(self.strip_locale.text(
            "会话或模型选项已变化，未应用下轮设置",
            "Session or model options changed. Next-turn setting discarded.",
        ).into());
    }

    // An approval can temporarily hide the turn ID. Only the matching
    // TurnEnded plus an idle catalog may release a queued choice.
    pub(in crate::conversation_view) fn reconcile_next_setting(&mut self) {
        let Some(c) = &self.composer.catalog else { return };
        if c.provider == ProviderId::Claude
            && matches!(self.engine, EngineState::Ready { waiting: false, .. })
            && self.composer.feedback.as_deref() == Some(self.request_first_hint())
        {
            self.composer.feedback = None;
        }
        let Some(next) = &self.composer.next_setting else { return };
        let mut key = next.key.clone();
        key.revision = c.revision;
        if !matches!(c.provider, ProviderId::Codex | ProviderId::Claude)
            || self.input.authority.as_ref().is_none_or(|d| d.generation != next.generation)
            || self.composer.lookup(&key).is_none()
            || c.control.expected_turn.as_ref().is_some_and(|turn| turn != &next.turn)
        {
            self.cancel_next_setting();
            return;
        }
        if c.control.expected_turn.is_some()
            || (c.provider == ProviderId::Claude && !matches!(self.engine, EngineState::Ready { idle: true, .. }))
            || !matches!(self.engine, EngineState::Ready { root_running: false, waiting: false, .. })
        {
            return;
        }
        // The idle state can arrive before its catalog, especially after
        // approval hid expected_turn. Never bind a pre-refresh Claude grant.
        if c.provider == ProviderId::Claude && next.ended_at_revision == Some(c.revision) {
            return;
        }
        if next.ended_at_revision.is_none() || !self.composer_can_send() {
            self.cancel_next_setting();
            return;
        }
        let next = self.composer.next_setting.take().unwrap();
        self.bind_setting(key);
        if let Some(op) = &self.composer.pending {
            self.composer.applying_setting = Some((op.op_id, next.label));
        }
    }

    pub(super) fn bind(&mut self, op: Submit) {
        if !op.controls_goal_readonly() && self
            .composer
            .unconfirmed
            .iter()
            .any(|old| old.blocks_retry(&op))
        {
            self.composer.feedback = Some(
                self.strip_locale
                    .text(
                        "上次操作尚未确认，请核对会话",
                        "Previous operation unconfirmed. Check the conversation.",
                    )
                    .into(),
            );
            return;
        }
        if self
            .composer
            .dispatch(self.strip_locale, ComposerRequest::Submit(op.clone()))
        {
            if let Some(mut mode) = op.mode_operation(self.composer.card.as_deref().unwrap_or_default()) {
                if self.composer.exiting_plan_for_goal(op.op_id) || self.composer.select_goal_after_exit == Some(op.op_id) {
                    mode.kind = TransitionKind::ExitPlanForGoal;
                }
                self.composer.transition = ModeTransition::Binding(mode);
            }
            self.composer.pending = Some(op)
        }
    }
    pub(super) fn confirm_tail(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(Menu::Confirm(op)) = self.composer.menu.take() else {
            return;
        };
        let op_id = op.op_id;
        self.apply_confirmation(op, i, cx);
        if self.composer.pending.as_ref().is_none_or(|p| p.op_id != op_id) {
            self.composer.cancel_goal_exit(op_id);
        }
    }

    fn apply_confirmation(&mut self, mut op: Submit, i: usize, cx: &mut Context<Self>) {
        if self.composer.lookup(&op.binding.key).is_none() {
            cx.notify();
            return;
        }
        if let Some((_, goal)) = self.composer.confirm_plan_after_pause.take_if(|(id,_)|*id==op.op_id) {
            if i==1 && !self.locked() && self.composer.current_goal().is_some_and(|(key,_)|key==goal) {
                self.pause_then_enter_plan(op.binding.key,cx);
            }
            cx.notify();
            return;
        }
        if op.binding.key.is_goal() {
            self.choose_goal(op, i, cx);
            cx.notify();
            return;
        }
        if i < 2
            && self.composer_can_send()
            && self.input.authority.as_ref().is_some_and(|d| {
                op.is_session_switch() || d.generation == op.generation
                    && d.version == op.version
                    && d.text == self.input.draft.read(cx).text
            })
        {
            if op.binding.key.source == "mcp" {
                if i == 1 && self.permission_idle() && !self.composer.rich
                    && self.composer.lookup(&op.binding.key).is_some_and(|e|
                        e.id == "claude-skill" && matou_native_runtime::protocol::claude_mcp_prompt(&e.native).is_some())
                {
                    self.bind(op);
                }
                cx.notify();
                return;
            }
            if op.binding.key.id == "claude-plugins" {
                if i == 1 && self.permission_idle()
                    && (op.binding.token.is_none() || !self.composer.rich)
                    && op.binding.valid_standalone(&self.input.draft.read(cx).text)
                {
                    self.bind(op);
                }
                cx.notify();
                return;
            }
            if op.changes_policy() || op.binding.key.id == "acp-plan" {
                if i == 1 && self.permission_idle() && self.composer.lookup(&op.binding.key).is_some()
                    && (op.binding.key.id != "acp-plan" || !self.composer.rich)
                {
                    if op.changes_policy() && !op.binding.sends_plan_task() { op.confirm_policy(); }
                    self.bind(op);
                }
                cx.notify();
                return;
            }
            if i == 0 {
                op.binding.consume.end = op.binding.args.end
            } else {
                op.binding.follow_up = false;
                op.binding.args = 0..0
            }
            self.bind(op);
        }
        cx.notify();
    }
    /// Callback only for the exact operation the owner has bound. Never resubmit a newer draft.
    pub fn composer_bound(&mut self, op_id: u64, accepted: bool, cx: &mut Context<Self>) {
        if self
            .composer
            .pending
            .as_ref()
            .is_none_or(|p| p.op_id != op_id)
        {
            return;
        }
        let op = self.composer.pending.take().unwrap();
        if accepted
            && self.can_submit_operation(Some(&op))
            && (self.composer.lookup(&op.binding.key).is_some()
                || matches!(op.binding.key.id.as_str(), "steer" | "materials")
                    && self.composer.catalog.as_ref().is_some_and(|c| {
                        c.scope == op.binding.key.scope
                            && c.revision == op.binding.key.revision
                            && c.connection == op.binding.key.connection
                    }))
            && self
                .input
                .authority
                .as_ref()
                .is_some_and(|d| op.is_session_switch() || op.controls_goal_readonly() || d.generation == op.generation && d.version == op.version)
            && self
                .composer
                .catalog
                .as_ref()
                .is_some_and(|c| op.controls_goal_readonly() || c.control.expected_turn == op.expected_turn)
        {
            if op.controls_goal_readonly() {
                let sent = self.send_action.as_ref().is_some_and(|send| send(
                    ConversationAction::SubmitDraft {
                        operation: Some(op.clone()), generation: op.generation.clone(), version: op.version,
                    },
                ));
                if sent { self.composer_submitted(Some(op)); }
            } else {
                crate::conversation_input::submit(self, Some(op), cx);
            }
        } else {
            self.composer.feedback = Some(
                self.strip_locale
                    .text(
                        "操作未提交，草稿已保留",
                        "Action not submitted. Draft kept.",
                    )
                    .into(),
            );
        }
        if self.composer.submitted.as_ref().is_none_or(|op| op.op_id != op_id) {
            self.goal_restart_binding_failed(op_id);
            self.composer.cancel_goal_exit(op_id);
        }
        // Dispatch may have failed synchronously. Only composer_submitted
        // can cross the boundary, never the acknowledgement of a bind.
        self.composer.transition.cancel_binding();
        cx.notify();
    }
    /// Sent once by the integration layer after a correlated business result.
    /// The owner alone supplies the resulting text through the normal draft event.
    pub fn composer_result(
        &mut self,
        op_id: u64,
        applied: bool,
        message: String,
        cx: &mut Context<Self>,
    ) {
        if self.composer.submitted.as_ref().is_none_or(|op| {
            op.op_id != op_id
                || self.composer.catalog.as_ref().is_none_or(|c| {
                    c.connection != op.binding.key.connection || c.scope != op.binding.key.scope
                })
        }) {
            return;
        }
        let op = self.composer.submitted.take().unwrap();
        if applied
            && matches!(
                op.binding.key.id.as_str(),
                "dsh-feedback" | "codex-feedback"
            )
            && let Some(form) = &mut self.composer.feedback_form
            && form.op.op_id == op_id
        {
            form.finished = true;
        }
        if self.composer.applying_setting.as_ref().is_some_and(|(id, _)| *id == op_id) {
            self.composer.applying_setting = None;
        }
        if applied
            && self.input.authority.as_ref().is_some_and(|d| {
                d.generation == op.generation
                    && (d.version == op.version
                        || op.consumes_draft() && d.version == op.version.saturating_add(1))
            })
            && self
                .composer
                .selected
                .as_ref()
                .is_some_and(|ch| ch.key == op.binding.key)
        {
            self.composer.selected = None;
            crate::conversation_input::sync_editor(self, cx);
        }
        if !applied && op.binding.key.source == "mcp" { self.composer.refresh_prompt_choice(); }
        self.composer.feedback = Some(message);
        cx.notify();
    }
    pub(crate) fn composer_submitted(&mut self, bound: Option<Submit>) {
        self.composer.close();
        if let Some(op) = bound {
            let compact = op.binding.key.id == "compact";
            self.composer.transition.commit(&op.receipt(self.composer.card.as_deref().unwrap_or_default()));
            self.composer.submitted = Some(op);
            self.composer.feedback = (!compact).then(|| {
                self.strip_locale.text("已提交，等待结果", "Submitted. Waiting for the result.").into()
            });
        }
    }
    pub(crate) fn composer_key(
        &mut self,
        e: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if e.keystroke.key=="escape" && self.cancel_focused_ime(w,cx) { return true; }
        #[cfg(target_os="macos")]
        if e.keystroke.key == "escape" && self.composer.menu.is_none()
            && self.drawer_token().is_some() && self.composer.drawer.0.borrow().recording_focus {
            if !self.step_back_drawer_transient(cx) {
                self.dismiss_drawer(cx);
            }
            cx.stop_propagation();
            return true;
        }
        #[cfg(target_os="macos")]
        if self.input.focus.is_focused(w) && self.voice_active() && self.composer.menu.is_none() && e.keystroke.key=="escape" && !self.input.composing(cx) {
            w.prevent_default();
            cx.stop_propagation();
            self.stop_voice(cx);
            return true;
        }
        if self.composer.menu.is_none() {
            if self.composer.vim == crate::rename_input::composer_vim::Mode::Off
                || self.input.composing(cx)
            {
                return false;
            }
            let handled = self
                .input
                .draft
                .update(cx, |input, cx| self.composer.vim.handle(input, e, w, cx));
            if handled {
                w.prevent_default();
                cx.stop_propagation();
                cx.notify();
            }
            return handled;
        }
        if self.input.composing(cx)
            || self.composer.menu.as_ref().and_then(Menu::search).is_some_and(|e| e.read(cx).composing())
        {
            return false;
        }
        if matches!(self.composer.menu, Some(Menu::CommandPanel(_))) {
            return self.agent_panel_key(e, w, cx);
        }
        if matches!(self.composer.menu, Some(Menu::Usage(_))) {
            self.composer.close();
            cx.notify();
            if matches!(e.keystroke.key.as_str(), "escape" | "enter" | "tab") {
                w.prevent_default();
                cx.stop_propagation();
                return true;
            }
            return false;
        }
        if self.composer.menu.as_ref().is_some_and(Menu::is_model)
            && self.model_navigation(e, w, cx) {
            return true;
        }
        if e.keystroke.modifiers.shift {
            if e.keystroke.key == "enter" {
                self.composer.close()
            }
            return false;
        }
        let key = e.keystroke.key.as_str();
        if self.composer.search.is_some() && !e.keystroke.modifiers.control
            && !e.keystroke.modifiers.alt && !e.keystroke.modifiers.platform
        {
            let back = matches!(key, "left" | "escape") && !self.composer.folders.is_empty();
            let enter = key == "right" && self.composer.results.get(self.composer.active)
                .is_some_and(|e| e.kind == Kind::Directory);
            if back || enter {
                w.prevent_default();
                cx.stop_propagation();
                if !e.is_held {
                    let folder = enter.then(|| self.composer.row_key(self.composer.active));
                    self.browse_folder(folder.as_ref(), cx);
                }
                return true;
            }
        }
        let confirm = matches!(self.composer.menu, Some(Menu::Confirm(_)));
        if !matches!(key, "up" | "down" | "enter" | "tab" | "escape")
            && !(confirm && matches!(key, "left" | "right"))
        {
            return false;
        }
        w.prevent_default();
        cx.stop_propagation();
        if e.is_held && !matches!(key, "up" | "down" | "left" | "right") {
            return true;
        }
        let text = &self.input.draft.read(cx).text;
        let rows = self.composer.rows(text, cx);
        let len = if let Some(Menu::Confirm(op)) = &self.composer.menu && self.composer.lookup(&op.binding.key).is_none() {
            1
        } else if let Some(Menu::Confirm(op)) = &self.composer.menu && op.binding.key.is_goal() {
            self.goal_panel(op, &text).buttons.len()
        } else if matches!(&self.composer.menu, Some(Menu::Confirm(op)) if op.changes_policy()
            || op.binding.key.id == "acp-plan") {
            2
        } else if confirm {
            3
        } else {
            rows.len() + usize::from(self.composer.all_skills())
        };
        let i = self.composer.active;
        match key {
            "enter"
                if rows.is_empty()
                    && self.composer.commands.failed
                    && matches!(&self.composer.menu,Some(Menu::Token(r)) if text.as_bytes().get(r.start)==Some(&b'/')) =>
            {
                self.composer.request_commands();
            }
            "enter" if rows.is_empty() && matches!(&self.composer.menu, Some(Menu::Token(r)) if text.get(r.clone()).is_some_and(|w| w.starts_with('$')))
                && self.composer.skill_status() == Status::Failed => {
                if let (Some(c), Some((sequence,_))) = (&self.composer.catalog, &self.composer.discovery) {
                    self.composer.dispatch(self.strip_locale, ComposerRequest::RetryDiscovery {scope:c.scope,sequence:*sequence});
                }
            }
            "escape" if matches!(self.composer.menu, Some(Menu::Skills(_))) => self.browse(w, cx),
            "escape" => self.composer.close(),
            "enter" | "tab" if i == rows.len() && self.composer.all_skills() => {
                self.open_skills(w, cx)
            }
            "up" | "down" | "left" | "right" if len > 0 => {
                let forward = matches!(key, "down" | "right");
                let next = match (i, forward) {
                    (Composer::RESELECT, true) => 0,
                    (Composer::RESELECT, false) => len - 1,
                    (_, true) => (i + 1) % len,
                    (_, false) => (i + len - 1) % len,
                };
                self.composer.activate(next);
                self.composer.navigated = true;
            }
            "enter" | "tab" if i == Composer::RESELECT => {
                self.composer.feedback = Some(self.strip_locale
                    .text("原操作已失效，请重新选择", "Operation expired. Select again.").into());
            }
            "tab" if confirm => self.composer.activate((i + 1) % len),
            "enter" if confirm => self.confirm_tail(i, cx),
            "enter" | "tab" if i < rows.len() && matches!(self.composer.menu, Some(Menu::Models)) => {
                self.open_model_list(i, w, cx);
            }
            "enter" | "tab" if i < rows.len() && self.composer.menu.as_ref().is_some_and(Menu::is_model) => {
                self.choose(self.composer.row_key(rows[i]), false, w, cx);
            }
            "enter" | "tab" if i < rows.len() => {
                let selected = self.composer.entry(rows[i]);
                let ambiguous = rows
                    .iter()
                    .filter(|&&row| {
                        let other = self.composer.entry(row);
                        other.native == selected.native
                            && (other.kind == Kind::Skill) == (selected.kind == Kind::Skill)
                    })
                    .count()
                    > 1;
                if let Some(reason) = &selected.disabled {
                    self.composer.feedback = Some(reason.clone());
                } else if !self.composer.navigated && ambiguous {
                    self.composer.feedback = Some(
                        self.strip_locale
                            .text("请选择具体来源", "Choose a source")
                            .into(),
                    );
                } else if key == "enter"
                    && !self.composer.navigated
                    && self.composer.search.is_none()
                    && let Some(Menu::Token(r)) = &self.composer.menu
                    && let Some(q) = text.get(r.start + 1..r.end)
                    && !q.is_empty()
                    && !self.composer.entry(rows[i]).matches(q)
                {
                    self.composer.feedback = Some(
                        self.strip_locale
                            .text(
                                "请用方向键或 Tab 确认候选",
                                "Use the arrow keys or Tab to confirm a match.",
                            )
                            .into(),
                    );
                } else {
                    self.choose(self.composer.row_key(rows[i]), key == "tab", w, cx);
                }
            }
            _ => {}
        }
        cx.notify();
        true
    }
}

impl ConversationView {
    pub(crate) fn receive_composer(
        &mut self,
        event: matou_native_runtime::protocol::ComposerUpdate,
        cx: &mut Context<Self>,
    ) {
        use matou_native_runtime::protocol::{ComposerUpdate, OperationOutcome};
        let locale = self.strip_locale;
        match event {
            ComposerUpdate::Drafts{rows,notice,changed}=>self.receive_drafts(rows,notice,changed,cx),
            ComposerUpdate::TitleSynced{scope,confirmed}=>{
                if self.composer.catalog.as_ref().is_some_and(|c|c.scope==scope){
                    self.composer.feedback=Some(if confirmed {
                        self.strip_locale.text("卡片和 Claude 会话均已改名","Renamed the card and Claude session")
                    } else {
                        self.strip_locale.text("卡片已改名，未确认 Claude 会话名称","Card renamed. Claude session name unconfirmed.")
                    }.into());
                    cx.notify();
                }
            }
            ComposerUpdate::McpInventory {
                scope,
                request_id,
                entries,
            } => {
                if self
                    .composer
                    .catalog
                    .as_ref()
                    .is_some_and(|c| c.scope == scope)
                    && self.composer.inspector.reading == Some(request_id)
                    && self.drawer_request(DrawerKind::Details, request_id)
                {
                    self.composer.inspector.reading = None;
                    self.composer.inspector.inventory = Some(entries);
                    cx.notify();
                }
            }
            ComposerUpdate::SkillText{scope,request_id,body}=>self.skill_read(scope, request_id,body,cx),
            ComposerUpdate::Continuation(state) => self.receive_continuation(state, cx),
            ComposerUpdate::Archive { scope, request_id, staged } => {
                self.complete_archive(scope, request_id, staged, cx);
            }
            ComposerUpdate::Change{scope,request_id,result}=>self.review_result(scope,request_id,result,cx),
            ComposerUpdate::Diff { scope, request_id, changes } => {
                if self.drawer_request(DrawerKind::GitDiff, request_id)
                    && self.composer.catalog.as_ref().is_some_and(|c| c.scope == scope)
                    && self.composer.diff.is_none() {
                    self.composer.diff = Some(diff::Preview::new(changes, locale));
                    cx.notify();
                }
            }
            ComposerUpdate::SentImages { scope, images } => {
                if self.composer.catalog.as_ref().is_some_and(|c| c.scope == scope) {
                    self.composer.sent_images.bind(images);
                    cx.notify();
                }
            }
            ComposerUpdate::CommandPanel {
                scope,
                request_id,
                state,
            } => {
                if self.composer.receive_panel(scope, request_id, state) {
                    cx.notify();
                }
            }
            ComposerUpdate::Commands {
                scope,
                sequence,
                menu,
            } => {
                if self
                    .composer
                    .catalog
                    .as_ref()
                    .is_some_and(|c| c.scope == scope)
                    && self.composer.commands.accept(sequence, menu)
                {
                    if self.composer.navigated {
                        self.composer.refresh_discovery(
                            locale,
                            &self.input.draft.read(cx).text,
                            cx,
                        );
                    } else {
                        self.composer.project_discovery(locale);
                        self.composer.active = 0;
                    }
                    cx.notify();
                }
            }
            ComposerUpdate::Discovery { scope, sequence, snapshot } => {
                if self.composer.catalog.as_ref().is_some_and(|c| c.scope == scope)
                    && self.composer.discovery.as_ref().is_none_or(|(seq,_)| *seq < sequence) {
                    self.composer.discovery = Some((sequence, snapshot));
                    self.composer.refresh_discovery(locale, &self.input.draft.read(cx).text, cx);
                    self.advance_goal_restart(cx);
                    cx.notify();
                }
            }
            ComposerUpdate::Catalog {
                readback, plan,
                provider,
                scope,
                revision,
                compact,
                steer,
                interrupt,
                models,
                reasoning,
                speed,
                permission,
                codex_approval_change,
                codex_plan_change,
                codex_profiles,
                review_scope,
                codex_feedback,
                codex_goal,
                references,
                files,
                turn,
            } => {
                if self.provider.map(|p| p.id()) != Some(provider) || self.composer.request.is_none()
                    || self.composer.catalog.as_ref().is_some_and(|old| old.revision >= revision) {
                    return;
                }
                // The receipt correlates a transition, not the authority of the snapshot.
                if let Some(receipt) = readback
                    && receipt.scope == scope && receipt.connection == self.composer.connection
                    && self.composer.submitted.as_ref().is_some_and(|op|
                        op.receipt(self.composer.card.as_deref().unwrap_or_default()) == receipt)
                {
                    self.composer.transition.await_readback(&receipt);
                }
                let raw_permission = permission;
                let permission_unrestricted = raw_permission.is_some_and(|fact| fact.is_unrestricted());
                let change = permission.filter(|_| provider != ProviderId::Codex || codex_approval_change)
                    .and_then(|fact| fact.plan_change(provider));
                use matou_native_runtime::protocol::CodexProfile;
                let profile = permission
                    .filter(|_| provider == ProviderId::Codex && codex_approval_change)
                    .and_then(|fact| fact.codex_profile());
                let presets: Vec<_> = codex_profiles.into_iter()
                    .filter(|target| profile.is_some_and(|current| current != *target)).collect();
                let multi_targets = raw_permission
                    .filter(|_| {
                        matches!(
                            provider,
                            ProviderId::Claude | ProviderId::Dsh | ProviderId::Antigravity
                        )
                    })
                    .map(|fact| (fact.permission_mode_id(provider), fact.permission_targets(provider)))
                    .and_then(|(cur, all)| cur.filter(|_| !all.is_empty()).map(|c| (c, all)));
                let codex_plan = permission.filter(|_| provider == ProviderId::Codex).and_then(|p| p.planning());
                let (permission, permission_detail) = permission
                    .filter(|_| matches!(self.engine, EngineState::Ready { .. }))
                    .and_then(|fact| {
                        if provider == ProviderId::Codex && let Some((source, _)) = change {
                            let policy = if source == "on-request" { locale.text("按需审批", "On request") }
                                else { locale.text("不受信任命令需审批", "Untrusted commands") };
                            let sandbox = if codex_plan == Some(true) {
                                locale.text("计划 · 只读", "Plan · Read only")
                            } else { locale.text("只读沙箱", "Read-only sandbox") };
                            let label = format!("{sandbox} · {policy}");
                            return Some((label, locale.text("审批人：你。只读不代表操作没有副作用。",
                                "Reviewer: you. Read-only does not rule out side effects.").into()));
                        }
                        permission_labels(provider, fact, locale)
                    })
                    .map(|(label, description)| {
                        let mut detail = format!("{label} · {description}");
                        if change.is_none() && presets.is_empty() && multi_targets.is_none() {
                            detail.push_str(if provider == ProviderId::Codex {
                                locale.text("\n无法在此确认切换后的权限。", "\nPermission changes cannot be verified here.")
                            } else {
                                locale.text(" 无法在此切换。", " Switching is unavailable here.")
                            });
                        }
                        (label, detail)
                    })
                    .unzip();
                let mut entries = if compact {
                    vec![Entry {
                        id: "compact".into(),
                        source: match provider {
                            ProviderId::Dsh => "dsh/compact",
                            ProviderId::Claude => "claude/compact",
                            _ => "thread/compact/start",
                        }.into(),
                        version: "1".into(),
                        label: locale.text("压缩上下文", "Compact context").into(),
                        native: "compact".into(),
                        aliases: vec![],
                        detail: if provider == ProviderId::Claude {
                            locale.text("指令后可写摘要重点", "Optional summary instructions")
                        } else {
                            locale.text("仅当前会话，不接受参数", "This session, no arguments")
                        }.into(),
                        kind: Kind::Command(if provider == ProviderId::Claude { Args::Optional } else { Args::None }),
                        disabled: None,
                        exact_only: false,
                    }]
                } else {
                    vec![]
                };
                let codex_goal = codex_goal.filter(|g| provider == ProviderId::Codex && g.token_goal()
                    && !g.ticket.is_empty() && codex_approval_change && permission.is_some());
                if let Some(view) = &codex_goal {
                    entries.push(Entry {
                        id: "codex-goal".into(), native: "goal".into(), source: "thread/goal".into(),
                        label: locale.text("目标", "Goal").into(), version: view.ticket.clone(), aliases: vec![],
                        detail: goal::summary(view, locale), kind: Kind::Command(Args::Optional),
                        disabled: None, exact_only: false,
                    });
                }
                if codex_plan_change
                    && codex_approval_change
                    && permission.is_some()
                    && let Some(active) = codex_plan
                {
                    entries.push(Entry::plan(active, "codex-plan".into(), locale));
                }
                if let Some(access) = review_scope.filter(|_| provider == ProviderId::Codex) {
                    use matou_native_runtime::protocol::ReviewAccess;
                    let (scope, disabled) = match access {
                        ReviewAccess::Ready(scope) => (scope, None),
                        ReviewAccess::SandboxUnavailable => (String::new(), Some(locale.text(
                            "请先在 Codex 中完成 Windows 沙箱设置，再重连",
                            "Finish Windows sandbox setup in Codex, then reconnect."
                        ).to_owned())),
                    };
                    entries.push(Entry {
                        id: "codex-review".into(),
                        source: "review/start".into(),
                        version: scope,
                        label: locale.text("审查代码", "Review code").into(),
                        native: "review".into(),
                        aliases: vec![],
                        detail: disabled.clone().unwrap_or_else(|| locale.text(
                            "当前改动、--base、--commit 或审查要求",
                            "Changes, --base, --commit or instructions").into()),
                        kind: Kind::Command(Args::Optional),
                        disabled,
                        exact_only: false,
                    });
                }
                let reasoning = reasoning.filter(|r| {
                    r.option == "effort"
                        && models.is_some()
                        && (r.current.is_empty() || r.values.contains(&r.current))
                });
                let confirmed_model = models.as_ref().map(|m| m.current.clone());
                let confirmed_effort = reasoning.as_ref().filter(|r| !r.current.is_empty()).map(|r| r.current.clone());
                let unset = reasoning.as_ref().is_some_and(|r| r.current.is_empty());
                let current = models.as_ref().map(|m| match &reasoning {
                    Some(r) if !unset => format!("{} · {}", m.current, r.current),
                    _ => m.current.clone(),
                });
                let plural = matches!(provider, ProviderId::Codex | ProviderId::Claude);
                if let (Some((current_mode, all_targets)), Some(current_label)) = (multi_targets, &permission) {
                    let mut emitted_current = false;
                    for &target in all_targets {
                        let label = permission_target_label(target, locale);
                        if target == current_mode {
                            emitted_current = true;
                            entries.push(Entry {
                                id: "permission".into(),
                                source: current_mode.into(),
                                version: current_mode.into(),
                                label: locale.text("权限", "Permissions").into(),
                                native: if plural { "permissions" } else { "permission" }.into(),
                                aliases: if plural { vec!["permission".into()] } else { vec![] },
                                detail: label.into(),
                                kind: Kind::Permission,
                                disabled: None,
                                exact_only: false,
                            });
                        } else {
                            entries.push(Entry {
                                id: "permission-value".into(),
                                source: current_mode.into(),
                                version: target.into(),
                                label: label.into(),
                                native: label.into(),
                                aliases: vec![],
                                detail: locale.text("仅当前会话", "This session only").into(),
                                kind: Kind::Permission,
                                disabled: None,
                                exact_only: false,
                            });
                        }
                    }
                    if !emitted_current {
                        entries.push(Entry {
                            id: "permission".into(),
                            source: current_mode.into(),
                            version: current_mode.into(),
                            label: locale.text("权限", "Permissions").into(),
                            native: if plural { "permissions" } else { "permission" }.into(),
                            aliases: if plural { vec!["permission".into()] } else { vec![] },
                            detail: current_label.clone(),
                            kind: Kind::Permission,
                            disabled: None,
                            exact_only: false,
                        });
                    }
                } else if let (Some(source), Some(_)) = (profile, &permission)
                    && !presets.is_empty()
                {
                    let canonical = [
                        CodexProfile::ReadOnly,
                        CodexProfile::Workspace,
                        CodexProfile::Unrestricted,
                        CodexProfile::FullAccess,
                    ];
                    for target in canonical {
                        if target == source {
                            let label = codex_profile_label(source, locale).0;
                            entries.push(Entry {
                                id: "permission".into(),
                                source: source.id().into(),
                                version: source.id().into(),
                                label: locale.text("权限", "Permissions").into(),
                                native: "permissions".into(),
                                aliases: vec!["permission".into()],
                                detail: label.into(),
                                kind: Kind::Permission,
                                disabled: None,
                                exact_only: false,
                            });
                        } else if presets.contains(&target) {
                            let (label, detail) = codex_profile_label(target, locale);
                            entries.push(Entry {
                                id: "permission-value".into(),
                                source: source.id().into(),
                                version: target.id().into(),
                                label: label.into(),
                                native: label.into(),
                                aliases: vec![],
                                detail: detail.into(),
                                kind: Kind::Permission,
                                disabled: None,
                                exact_only: false,
                            });
                        }
                    }
                    if let Some((chg_src, chg_target)) = change {
                        let next = permission_target_label(chg_target, locale);
                        entries.push(Entry {
                            id: "permission-value".into(),
                            source: chg_src.into(),
                            version: chg_target.into(),
                            label: next.into(),
                            native: next.into(),
                            aliases: vec![],
                            detail: locale.text("仅当前会话", "This session only").into(),
                            kind: Kind::Permission,
                            disabled: None,
                            exact_only: false,
                        });
                    }
                } else if let (Some((source, target)), Some(current)) = (change, &permission) {
                    entries.push(Entry {
                        id: "permission".into(),
                        source: source.into(),
                        version: source.into(),
                        label: locale.text("权限", "Permissions").into(),
                        native: if plural { "permissions" } else { "permission" }.into(),
                        aliases: if plural { vec!["permission".into()] } else { vec![] },
                        detail: current.clone(),
                        kind: Kind::Permission,
                        disabled: None,
                        exact_only: false,
                    });
                    let next = permission_target_label(target, locale);
                    entries.push(Entry {
                        id: "permission-value".into(),
                        source: source.into(),
                        version: target.into(),
                        label: next.into(),
                        native: next.into(),
                        aliases: vec![],
                        detail: locale.text("仅当前会话", "This session only").into(),
                        kind: Kind::Permission,
                        disabled: None,
                        exact_only: false,
                    });
                }
                if let Some(m) = models {
                    entries.push(Entry {
                        id: "model".into(),
                        source: m.source.clone(),
                        version: m.option.clone(),
                        label: locale.text("模型", "Model").into(),
                        native: "model".into(),
                        aliases: vec![],
                        detail: if unset {
                            format!("{} · {}", m.current, locale.text("未指定", "Not set"))
                        } else {
                            current.clone().unwrap_or_default()
                        },
                        kind: Kind::Model,
                        disabled: None,
                        exact_only: false,
                    });
                    for value in m.values {
                        let current = value == m.current;
                        entries.push(Entry {
                            id: "model-value".into(),
                            source: m.source.clone(),
                            version: value.clone(),
                            label: value.clone(),
                            native: value,
                            aliases: vec![],
                            detail: locale.text("仅当前会话", "This session only").into(),
                            kind: Kind::Model,
                            disabled: current
                                .then(|| locale.text("当前模型", "Current model").into()),
                            exact_only: false,
                        });
                    }
                }
                let speed = speed.filter(|r| {
                    provider == ProviderId::Codex
                        && r.option == "serviceTier"
                        && r.values.contains(&r.current)
                        && r.values.iter().any(|v| v == "priority")
                        && r.values.iter().any(|v| v == "default")
                });
                let confirmed_speed = speed.as_ref().map(|r| r.current.clone());
                if let Some(r) = speed {
                    for value in r.values {
                        let label = match value.as_str() {
                            "default" => locale.text("标准", "Standard"),
                            "priority" => locale
                                .text("快速 · 可能消耗更多额度", "Fast · May use more credits"),
                            _ => continue,
                        };
                        entries.push(Entry {
                            id: "speed-value".into(),
                            source: r.source.clone(),
                            version: value.clone(),
                            disabled: (value == r.current)
                                .then(|| locale.text("当前速度", "Current speed").into()),
                            native: value,
                            label: label.into(),
                            detail: String::new(),
                            kind: Kind::Model,
                            exact_only: false,
                            aliases: vec![],
                        });
                    }
                }
                if let Some(r) = reasoning {
                    for value in r.values.into_iter().filter(|v| !v.is_empty()) {
                        let selected = value == r.current;
                        let title = locale.text("推理等级", "Effort");
                        entries.push(Entry {
                            id: "effort-value".into(),
                            source: r.source.clone(),
                            version: value.clone(),
                            label: format!("{title} · {value}"),
                            native: value,
                            aliases: vec![],
                            detail: locale
                                .text("当前模型 · 下轮", "Current model · Next turn")
                                .into(),
                            kind: Kind::Model,
                            disabled: selected
                                .then(|| locale.text("当前档位", "Current level").into()),
                            exact_only: false,
                        });
                    }
                }
                if self.agent_card_action.is_some() {
                    continuation::add_card_actions(&mut entries, locale);
                    if matches!(provider, ProviderId::Claude | ProviderId::Antigravity)
                        && entries.iter().any(|e|e.id=="permission-value" && (e.version=="plan" || e.source=="plan")) {
                        entries.push(Entry {
                            id:"card-action".into(), source:"card:plan-mode".into(), version:"1".into(),
                            label:locale.text("计划模式","Plan mode").into(),native:"plan-mode".into(),
                            aliases:vec![],detail:locale.text("当前会话","This session").into(),
                            kind:Kind::Command(Args::None),disabled:None,exact_only:false,
                        });
                    }
                }
                if files {
                    entries.push(Entry {
                        id: "file".into(),
                        source: "owner".into(),
                        version: "1".into(),
                        label: locale.text("添加图片", "Add images").into(),
                        native: "file".into(),
                        aliases: vec![],
                        detail: locale.text("最多 4 张，大图自动压缩", "Up to 4, large images auto-compressed").into(),
                        kind: Kind::File,
                        disabled: None,
                        exact_only: false,
                    });
                }
                if references {
                    entries.push(Entry {
                        id: "project-file".into(),
                        source: "owner".into(),
                        version: "1".into(),
                        label: locale.text("引用项目文件", "Reference project files").into(),
                        native: "project-file".into(),
                        aliases: vec![],
                        detail: locale.text("仅发送路径", "Paths only").into(),
                        kind: Kind::File,
                        disabled: None,
                        exact_only: false,
                    });
                }
                let label = locale.text("复制上一条回复", "Copy last reply");
                entries.push(Entry {
                    id: "local-copy".into(),
                    source: locale.text("本卡", "This card").into(),
                    version: String::new(),
                    label: label.into(), native: label.into(),
                    aliases: vec!["复制上一条回复".into(), "copy last reply".into()],
                    detail: locale.text("仅助手正文", "Assistant text only").into(),
                    kind: Kind::CopyReply, disabled: Some(String::new()), exact_only: false,
                });
                entries.push(Entry {
                    id: "local-export".into(),
                    source: locale.text("本卡", "This card").into(),
                    version: "1".into(),
                    label: locale.text("导出对话", "Export chat").into(),
                    native: if provider == ProviderId::Dsh { locale.text("导出对话", "Export chat") } else { "export" }.into(),
                    aliases: vec!["导出".into(), "导出对话".into()],
                    detail: "Markdown".into(),
                    kind: Kind::Export, disabled: None, exact_only: false,
                });
                entries.push(Entry {
                    id: "local-diff".into(),
                    source: locale.text("本卡", "This card").into(),
                    version: "1".into(),
                    label: locale.text("查看 Git 差异", "View Git diff").into(), native: "diff".into(),
                    aliases: vec!["差异".into(), "查看改动".into()],
                    detail: locale.text("仅已跟踪文件", "Tracked files").into(),
                    kind: Kind::Diff, disabled: None, exact_only: false,
                });
                self.install_composer(
                    ComposerSnapshot {
                        connection: self.composer.connection,
                        provider,
                        scope,
                        revision,
                        status: Status::Ready,
                        entries,
                        dollar: provider == ProviderId::Codex,
                        references,
                        control: ControlState {
                            model: current,
                            confirmed_model,
                            confirmed_effort,
                            confirmed_speed,
                            permission,
                            permission_detail,
                            permission_unrestricted,
                            codex_planning: codex_plan == Some(true),
                            codex_goal,
                            codex_feedback,
                            can_stop: interrupt,
                            blocked: (turn.is_some() && !steer).then(|| {
                                locale
                                    .text("当前轮不支持指导", "Guidance unavailable for this turn.")
                                    .into()
                            }),
                            expected_turn: turn,
                            ..Default::default()
                        },
                    },
                    cx,
                );
                if let Some(permission) = raw_permission {
                    self.composer.facts.observe_permission(permission);
                    if plan.active() && self.composer.facts.plan.active() {
                        self.composer.facts.plan = plan;
                    }
                }
                self.composer.project_discovery(locale);
                self.advance_goal_restart(cx);
                self.refresh_local_actions();
                if self.composer.commands.needs_load()
                    && self
                        .composer
                        .catalog
                        .as_ref()
                        .is_some_and(|c| c.status == Status::Ready)
                    && matches!(&self.composer.menu,Some(Menu::Token(r))
                        if self.input.draft.read(cx).text.as_bytes().get(r.start)==Some(&b'/'))
                {
                    self.composer.request_commands();
                }
            }
            ComposerUpdate::References(search, results, coverage) => {
                let entries = results
                    .into_iter()
                    .filter(|r| !search.other && r.source == "path")
                    .map(|r| Entry {
                        id: r.id,
                        version: search.seq.to_string(),
                        label: r.label.clone(),
                        native: r.label,
                        source: r.source,
                        aliases: vec![],
                        detail: String::new(),
                        kind: if r.directory { Kind::Directory } else { Kind::Reference },
                        disabled: None,
                        exact_only: false,
                    })
                    .collect();
                self.composer_results(search, Status::Ready, entries, coverage, cx);
            }
            ComposerUpdate::MaterialRejected { scope, request_id } => {
                if self
                    .composer
                    .catalog
                    .as_ref()
                    .is_some_and(|c| c.scope == scope)
                    && self.composer.material_pending == Some(request_id)
                {
                    self.composer.material_pending = None;
                    let file_preview = self.composer.file_preview.take().filter(|(id, _)| *id == request_id);
                    if file_preview.is_some() {
                        self.composer.thumbnails.pending.clear();
                        self.composer.file_retry = Some(request_id);
                    }
                    if self.composer.material_wait || self.composer.rich {
                        self.material_recovery(cx)
                    }
                    self.composer.feedback = Some(if matches!(file_preview, Some((_, true))) {
                        locale.text(
                            "引用未加入，请重新选择项目内可访问的文件",
                            "References not added. Choose accessible files in this project.",
                        ).into()
                    } else {
                        locale
                            .text(
                                "材料请求已失效，草稿已保留",
                                "Materials request expired. Draft kept.",
                            )
                            .into()
                    });
                    cx.notify()
                }
            }
            ComposerUpdate::Materials(view) => self.receive_materials(view, cx),
            ComposerUpdate::Stopped { op_id, outcome } => {
                if self.composer.stop_id != Some(op_id) {
                    return;
                }
                self.composer.stop_id = None;
                self.input.sync_engine(self.engine);
                self.composer.feedback = Some(
                    match outcome {
                        OperationOutcome::Usage(_) | OperationOutcome::McpMissingArguments(_)
                        | OperationOutcome::Mismatch | OperationOutcome::Applied | OperationOutcome::NoHistory
                        | OperationOutcome::CompactionInterrupted | OperationOutcome::CompactedTaskUnknown => return,
                        OperationOutcome::Accepted => locale.text("当前轮已结束", "Turn ended."),
                        OperationOutcome::Unknown => locale.text(
                            "未确认停止，请核对会话",
                            "Stop unconfirmed. Check the conversation.",
                        ),
                        OperationOutcome::Rejected => locale.text(
                            "未停止，当前轮或待答已变化",
                            "Stop rejected. Check the current turn and requests.",
                        ),
                    }
                    .into(),
                );
                cx.notify();
            }
            ComposerUpdate::Bound { receipt, op_id, accepted } => {
                if self.composer.pending.as_ref().is_some_and(|op| op.op_id == op_id
                    && op.receipt(self.composer.card.as_deref().unwrap_or_default()) == receipt) {
                    self.composer_bound(op_id, accepted, cx);
                }
            }
            ComposerUpdate::Result { receipt, op_id, outcome } => {
                if receipt.op_id != op_id || receipt.connection != self.composer.connection
                    || !self.composer.submitted.iter().chain(self.composer.unconfirmed.iter())
                        .any(|op| op.receipt(self.composer.card.as_deref().unwrap_or_default()) == receipt)
                { return; }
                if outcome == OperationOutcome::Accepted
                    && let Some((id, view)) = self.composer.late_material
                    && id == op_id
                    && let Some(index) = self.composer.unconfirmed.iter().position(|op| {
                        op.op_id == id
                            && op.binding.key.id == "materials"
                            && self
                                .input
                                .authority
                                .as_ref()
                                .is_some_and(|draft| draft.generation == op.generation)
                            && self.composer.catalog.as_ref().is_some_and(|c| {
                                c.connection == op.binding.key.connection
                                    && c.scope == op.binding.key.scope
                            })
                    })
                {
                    self.composer.late_material = None;
                    self.composer.unconfirmed.remove(index);
                    if self.composer.material_view == view
                        && self.composer.material_pending.is_none()
                        && !self.composer.material_recover
                        && !self.composer.rich
                    {
                        self.composer.material_wait = false;
                        self.composer.tray = None;
                        self.composer.thumbnails = Default::default();
                    }
                    if self.composer.submitted.is_none() {
                        self.composer.feedback = Some(
                            locale
                                .text("上次材料已送达", "Previous materials delivered.")
                                .into(),
                        );
                    }
                    cx.notify();
                    return;
                }
                let Some(original) = self.composer.submitted.as_ref().filter(|op| {
                    op.op_id == op_id
                        && self.composer.catalog.as_ref().is_some_and(|c| {
                            c.connection == op.binding.key.connection
                                && c.scope == op.binding.key.scope
                        })
                }) else {
                    return;
                };
                if original.mode_operation(&receipt.card_id).is_some()
                    && !self.composer.transition.settle(&receipt, outcome) {
                    return;
                }
                if let OperationOutcome::Usage(usage) = outcome {
                    if original.binding.key.id != "acp-usage" { return; }
                    let summary = format!("{} {} tokens", locale.text("会话累计", "Session total"), usage.tokens);
                    self.composer_result(op_id, true, summary, cx);
                    if self.composer.menu.is_none() {
                        self.composer.feedback = None;
                        self.composer.menu = Some(Menu::Usage(usage));
                    }
                    return;
                }
                if let OperationOutcome::McpMissingArguments(n) = outcome {
                    if original.binding.key.source != "mcp" { return; }
                    let message = if locale == InterfaceLocale::Chinese {
                        format!("还缺 {n} 个必填参数，请在指令后用空格分隔填写")
                    } else if n == 1 {
                        "Add the missing argument after the command.".to_owned()
                    } else {
                        format!("Add {n} missing arguments separated by spaces.")
                    };
                    self.composer_result(op_id, false, message, cx);
                    return;
                }
                let setting = matches!(
                    original.binding.key.id.as_str(),
                    "model-value"
                        | "effort-value"
                        | "speed-value"
                        | "permission-value"
                        | "session-plan"
                );
                if outcome == OperationOutcome::Applied
                    && matches!(original.goal, Some(matou_native_runtime::protocol::GoalDecision::InlineEdit(_)))
                {
                    self.composer.goal_editor = None;
                }
                if let Some(op) = self.composer.submitted.as_ref()
                    && op.op_id == op_id
                    && (outcome == OperationOutcome::Unknown && op.binding.key.id != "claude-plugins"
                        || (outcome == OperationOutcome::Accepted
                            && op.binding.key.id == "compact"))
                {
                    if op.binding.key.id == "materials"
                        && self.provider.is_some_and(|p| {
                            p.id() == matou_native_runtime::conversation::ProviderId::Antigravity
                        })
                    {
                        self.composer.late_material = Some((op_id, self.composer.material_view));
                    }
                    self.composer.unconfirmed.push(op.clone());
                }
                let material = self
                    .composer
                    .submitted
                    .as_ref()
                    .is_some_and(|op| op.op_id == op_id && op.binding.key.id == "materials");
                let message = match outcome {
                    OperationOutcome::Usage(_) | OperationOutcome::McpMissingArguments(_) => return,
                    OperationOutcome::Accepted if original.binding.key.source == "mcp" =>
                        locale.text("已将提示词交给模型", "MCP prompt sent to the model."),
                    OperationOutcome::Rejected if original.binding.key.source == "mcp" && original.binding.args.is_empty() =>
                        locale.text("未取得可用提示词，请检查服务或参数。草稿已保留", "No prompt received. Check the service or arguments. Draft kept."),
                    OperationOutcome::Rejected if original.binding.key.source == "mcp" =>
                        locale.text("未发送给模型，服务可能已收到参数。草稿已保留", "Not sent to the model. The server may have received arguments. Draft kept."),
                    _ if original.binding.key.source == "mcp" =>
                        locale.text("提示词送达未确认。请先核对会话，避免重复请求", "MCP delivery unconfirmed. Check the session before retrying."),
                    OperationOutcome::Applied if original.binding.key.id == "claude-plugins" => {
                        if self.composer.restored.as_ref().is_some_and(|s| s.source == "plugin") {
                            locale.text("插件已加载，请重新确认技能", "Plugins reloaded. Confirm the skill again.")
                        } else {
                            locale.text("已重新加载当前会话的插件", "Session plugins reloaded.")
                        }
                    }
                    OperationOutcome::Rejected if original.binding.key.id == "claude-plugins" =>
                        locale.text("未加载，可能影响缓存或操作已失效", "Reload skipped. Cache impact or expired action."),
                    _ if original.binding.key.id == "claude-plugins" =>
                        locale.text("无法确认所有插件已加载，草稿已保留", "Plugin reload unconfirmed. Draft kept."),
                    _ if original.binding.key.id == "acp-usage" => locale.text(
                        "未能读取本次用量，草稿已保留", "Could not read session usage. Draft kept."),
                    OperationOutcome::CompactedTaskUnknown => locale.text(
                        "已压缩，任务送达未确认。文字已保留，请先核对会话",
                        "Compacted. Task delivery unconfirmed. Check the conversation before retrying.",
                    ),
                    OperationOutcome::CompactionInterrupted => locale.text("已停止压缩，草稿已保留", "Compaction stopped. Draft kept."),
                    OperationOutcome::NoHistory => locale.text("暂无可压缩的新内容，草稿已保留", "No new content to compact. Draft kept."),
                    OperationOutcome::Applied if original.binding.key.id=="codex-feedback" =>
                        locale.text("Codex 已确认收到本次反馈","Codex confirmed this feedback."),
                    OperationOutcome::Applied if original.binding.key.id == "dsh-feedback" =>
                        if original.binding.key.version.starts_with("local:") {
                            locale.text("反馈已记录在本地", "Feedback recorded locally.")
                        } else {
                            locale.text("DSH 已记录反馈，未确认送达", "DSH recorded feedback. Delivery unconfirmed.")
                        },
                    OperationOutcome::Unknown if matches!(original.binding.key.id.as_str(),"dsh-feedback"|"codex-feedback") =>
                        locale.text("反馈结果未确认，草稿已保留。请勿重复提交", "Feedback unconfirmed. Draft kept. Do not resubmit."),
                    OperationOutcome::Applied if original.binding.key.id == "compact" && original.binding.follow_up =>
                        locale.text("已压缩，后续任务已送达", "Compacted. Follow-up delivered."),
                    OperationOutcome::Applied if original.binding.key.id == "compact" =>
                        locale.text("当前会话已压缩", "Session history compacted."),
                    OperationOutcome::Accepted if original.binding.key.id=="native-goal" =>
                        locale.text("目标已提交。可停止当前轮，未确认目标完成。","Objective sent. You can stop the turn. Completion is unconfirmed."),
                    OperationOutcome::Applied if original.goal.is_some() =>
                        goal::feedback(original.goal.as_ref().unwrap().choice(), locale),
                    OperationOutcome::Applied if original.binding.sends_plan_task() =>
                        locale.text("已进入计划模式，任务已发送", "Plan mode on. Task sent."),
                    OperationOutcome::Applied if original.binding.key.id == "session-plan" =>
                        if original.binding.key.version == "plan-off" {
                            locale.text("已退出计划模式，权限不变", "Plan mode off. Permissions unchanged.")
                        } else {
                            locale.text("已进入计划模式，权限不变", "Plan mode on. Permissions unchanged.")
                        },
                    OperationOutcome::Unknown if original.goal.is_some() =>
                        locale.text("目标变更未确认，请先查看 /goal", "Goal change unconfirmed. Check /goal first."),
                    OperationOutcome::Applied => locale.text(
                        "本会话设置已生效，下轮使用",
                        "Setting applied for this session’s next turn.",
                    ),
                    OperationOutcome::Mismatch => locale.text(
                        "读回设置与选择不一致，请核对当前值",
                        "The current setting differs from your selection.",
                    ),
                    OperationOutcome::Unknown if original.binding.sends_plan_task()
                        || original.binding.key.id == "acp-plan" => locale.text(
                        "计划任务未确认，草稿已保留。请先核对记录和权限，避免重复发送",
                        "Plan task unconfirmed. Draft kept. Check history and permissions before retrying.",
                    ),
                    OperationOutcome::Unknown if original.changes_policy() => locale.text(
                        "权限未确认，已暂停发送。请重试核验，草稿已保留",
                        "Permission unconfirmed. Sending paused. Retry verification. Draft kept.",
                    ),
                    OperationOutcome::Unknown if setting => locale.text(
                        "本会话设置未确认，请核对当前值",
                        "Session setting unconfirmed. Check the current value.",
                    ),
                    OperationOutcome::Accepted if original.binding.key.id == "acp-plan" => {
                        locale.text("计划任务已发送，会话模式不变", "Plan task sent. Session mode unchanged.")
                    }
                    OperationOutcome::Accepted if original.binding.key.id == "codex-review" => {
                        locale.text("审查请求已受理", "Review request accepted.")
                    }
                    OperationOutcome::Accepted if original.binding.key.id == "acp-skill" => {
                        locale.text("已请求读取所选技能", "Requested the selected skill file.")
                    }
                    OperationOutcome::Unknown if original.binding.key.id == "acp-skill" => {
                        locale.text("未核实技能来源，草稿已保留，请先查看会话", "Skill source unconfirmed. Draft kept. Check the session.")
                    }
                    OperationOutcome::Accepted if matches!(original.binding.key.id.as_str(), "codex-skill" | "dsh-skill" | "claude-skill") => {
                        locale.text("技能请求已受理", "Skill request accepted.")
                    }
                    OperationOutcome::Accepted if material => {
                        self.composer.material_wait = false;
                        self.composer.rich = false;
                        self.composer.tray = None;
                        self.composer.sent_images.accept(std::mem::take(&mut self.composer.thumbnails));
                        if self.provider.is_some_and(|p| {
                            p.id() == matou_native_runtime::conversation::ProviderId::Claude
                        }) {
                            locale.text("本地已受理材料", "Materials accepted locally.")
                        } else {
                            locale.text("材料已送达", "Materials delivered.")
                        }
                    }
                    OperationOutcome::Accepted
                        if self
                            .composer
                            .submitted
                            .as_ref()
                            .is_some_and(|op| op.expected_turn.is_some()) =>
                    {
                        locale.text("指导已送达当前轮", "Guidance delivered to this turn.")
                    }
                    OperationOutcome::Accepted if original.binding.key.id == "compact" => locale.text(
                        "压缩请求已受理，效果尚未确认",
                        "Compaction accepted. Outcome unconfirmed.",
                    ),
                    OperationOutcome::Accepted => locale.text("请求已受理", "Request accepted."),
                    OperationOutcome::Rejected if original.changes_policy() => {
                        locale.text("权限更改未获接受，草稿已保留", "Permission change rejected. Draft kept.")
                    }
                    OperationOutcome::Rejected
                        if self.composer.applying_setting.as_ref().is_some_and(|(id, _)| *id == op_id) =>
                    {
                        locale.text("下轮设置被拒绝，仍使用原设置", "Next-turn setting rejected. Previous setting kept.")
                    }
                    OperationOutcome::Rejected => {
                        locale.text("未送达，草稿已保留", "Not delivered. Draft kept.")
                    }
                    OperationOutcome::Unknown => locale.text(
                        "送达未确认，请核对会话",
                        "Delivery unconfirmed. Check the conversation.",
                    ),
                };
                self.composer_result(
                    op_id,
                    matches!(outcome, OperationOutcome::Accepted | OperationOutcome::Applied | OperationOutcome::CompactedTaskUnknown),
                    message.into(),
                    cx,
                );
                self.finish_mode_switch(op_id, outcome == OperationOutcome::Applied, cx);
                self.goal_restart_result(op_id, &outcome, cx);
            }
        }
    }
}

pub(crate) fn permission_labels(
    provider: ProviderId,
    fact: matou_native_runtime::protocol::PermissionFact,
    locale: InterfaceLocale,
) -> Option<(String, String)> {
    use matou_native_runtime::protocol::{ApprovalPolicy, ClaudeMode, PermissionFact, Reviewer, SandboxScope};
    let text = |zh, en| locale.text(zh, en);
    let (label, description) = match (provider, fact) {
        (ProviderId::Dsh, PermissionFact::Dsh { workspace_write, full_access, plan }) => {
            let name = match (full_access, workspace_write, plan) {
                (true, _, false) => text("无限制", "Unrestricted"),
                (true, _, true) => text("计划 · 无限制", "Plan · Unrestricted"),
                (false, false, false) => text("只读", "Read only"),
                (false, true, false) => text("工作区可写", "Workspace write"),
                (false, false, true) => text("计划 · 只读", "Plan · Read only"),
                (false, true, true) => text("计划 · 工作区可写", "Plan · Workspace write"),
            };
            let desc = if full_access {
                text("当前会话跳过沙箱隔离且免审批。计划模式单独设置。", "Unrestricted without approval prompts. Plan mode is independent.")
            } else {
                text("当前会话使用按需审批。计划模式单独设置。", "Approval on request. Plan mode is independent.")
            };
            (name, desc)
        }
        (ProviderId::Antigravity, PermissionFact::Antigravity(mode)) => {
            use matou_native_runtime::protocol::AgMode;
            let label = match mode {
                AgMode::Auto => text("自动审批", "Auto"),
                AgMode::Plan => text("计划模式", "Plan mode"),
                AgMode::Default => text("默认审批", "Default"),
                AgMode::AcceptEdits => text("自动接受编辑", "Accept edits"),
                AgMode::BypassPermissions => text("跳过权限检查", "Bypass permissions"),
            };
            let desc = if mode == AgMode::BypassPermissions {
                text(
                    "当前会话跳过全部权限检查与审批提示。",
                    "All permission checks and approval prompts are bypassed in this session.",
                )
            } else {
                text("当前会话的权限模式。", "Current session permission mode.")
            };
            (label, desc)
        }
        (ProviderId::Claude, PermissionFact::Claude(mode)) => {
            let label = match mode {
                ClaudeMode::Default => text("默认审批", "Default"),
                ClaudeMode::AcceptEdits => text("自动接受编辑", "Accept edits"),
                ClaudeMode::Plan => text("计划模式", "Plan mode"),
                ClaudeMode::DontAsk => text("不询问", "Don’t ask"),
                ClaudeMode::BypassPermissions => text("跳过权限检查", "Bypass permissions"),
                ClaudeMode::Auto => text("自动审批", "Auto mode"),
            };
            (label, text("仅报告了模式，无法核实具体写入范围和审批规则。", "Only the mode is known. Write scope and approval rules are unverified."))
        }
        (ProviderId::Codex, PermissionFact::Codex { sandbox, approval, reviewer, plan }) => {
            let label = match (sandbox, approval) {
                (SandboxScope::Unrestricted, ApprovalPolicy::Never) => text("无限制", "Unrestricted"),
                (SandboxScope::ReadOnly, _) => text("只读沙箱", "Read-only sandbox"),
                (SandboxScope::Workspace { extra_roots: true, .. }, _) => text("工作区及其他目录", "Workspace + other folders"),
                (SandboxScope::Workspace { .. }, _) => text("工作区可写", "Workspace write"),
                (SandboxScope::Unrestricted, _) => text("无沙箱限制", "No sandbox limits"),
                (SandboxScope::External, _) => text("外部沙箱", "External sandbox"),
            };
            let scope = match sandbox {
                SandboxScope::Workspace { temp: true, .. } => text("临时目录也可能可写", "Temp folders may also be writable"),
                SandboxScope::External => text("写入范围由外部环境决定", "Write scope depends on the environment"),
                _ => text("会话沙箱策略", "Session sandbox policy"),
            };
            let policy = match approval {
                ApprovalPolicy::OnRequest => text("按需申请审批", "Approval on request"),
                ApprovalPolicy::Untrusted => text("不受信任的命令需审批", "Untrusted commands require approval"),
                ApprovalPolicy::Never => text("不请求审批", "Never request approval"),
            };
            let reviewer = match reviewer {
                Reviewer::User => text("审批人：你", "Reviewer: you"),
                Reviewer::AutoReview => text("自动审查", "Automatic review"),
                Reviewer::Guardian => text("由审查助手审批", "Guardian review"),
            };
            let label = if plan { format!("{} · {label}", text("计划", "Plan")) } else { label.into() };
            return Some((label, format!("{scope} · {policy} · {reviewer}")));
        }
        _ => return None,
    };
    Some((label.into(), description.into()))
}

pub(super) fn is_unrestricted_permission_target(version: &str) -> bool {
    matou_native_runtime::protocol::PolicyChange::dangerous_target(version)
}

fn permission_target_label(target: &str, locale: InterfaceLocale) -> &'static str {
    match target {
        "default" => locale.text("默认审批", "Default"),
        "acceptEdits" | "accept-edits" => locale.text("自动接受编辑", "Accept edits"),
        "plan" => locale.text("计划模式", "Plan mode"),
        "auto" => locale.text("自动审批", "Auto"),
        "bypassPermissions" => locale.text("跳过权限检查", "Bypass permissions"),
        "read-only" => locale.text("只读", "Read only"),
        "workspace-write" => locale.text("工作区可写", "Workspace write"),
        "danger-full-access" => locale.text("无限制", "Unrestricted"),
        "on-request" => locale.text("按需审批", "Approval on request"),
        "untrusted" => locale.text("不受信任的命令需审批", "Untrusted commands require approval"),
        _ => locale.text("默认审批", "Default"),
    }
}

fn codex_profile_label(
    profile: matou_native_runtime::protocol::CodexProfile,
    locale: InterfaceLocale,
) -> (&'static str, &'static str) {
    use matou_native_runtime::protocol::CodexProfile;
    match profile {
        CodexProfile::ReadOnly => (
            locale.text("只读", "Read only"),
            locale.text("不允许写入或联网", "No writes or network"),
        ),
        CodexProfile::Workspace => (
            locale.text("工作区可写", "Workspace write"),
            locale.text("工作区和临时目录", "Workspace and temp folders"),
        ),
        CodexProfile::Unrestricted => (
            locale.text("无沙箱限制", "Unrestricted"),
            locale.text("可访问文件和网络", "File and network access"),
        ),
        CodexProfile::FullAccess => (
            locale.text("无限制", "Full access"),
            locale.text("无沙箱限制且免审批", "No sandbox limits or prompts"),
        ),
    }
}
