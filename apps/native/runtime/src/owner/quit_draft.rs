//! Only the explicitly negotiated, orderly shutdown calls this path.
use super::*;

/// A single clean, unused run. A saved draft alone is not evidence that its
/// history can be replaced. The next successful startup consumes this proof
/// by recording a new run and binding.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct Unused {
    run: String,
    binding: String,
    native: String,
}

#[derive(Default)]
pub(super) struct Changes {
    edited: bool,
    cleared: bool,
    pub(super) unknown: bool,
    pub(super) changed_target: bool,
    // ACP can resume the original ID even if a user has never sent a
    // message. Only renew the preceding clean run's proof for this ID.
    pub(super) resumed_empty: bool,
}

impl Changes {
    pub(super) fn changed(&mut self, empty: bool) {
        self.edited = true;
        self.cleared |= empty;
        // An explicit clear retires an earlier unknown delivery. Subsequent
        // text starts a new draft, never an implicit retry.
        if empty {
            self.unknown = false;
        }
    }
}

impl ShellOwner {
    pub(super) fn is_unused_card(
        &self, id: &str, record: &ConversationModeRecord, binding: Option<&ProviderBinding>,
    ) -> Result<bool> {
        let (Some(unused), Some(binding)) = (&record.unused, binding) else { return Ok(false) };
        if record.identity.is_some() || record.backfill.is_some() || record.switch_error().is_some()
            || record.conversation_mode != ConversationMode::Conversation
            || !binding.resumable || binding.restore_state != "none"
            || binding.id != unused.binding || binding.provider_session_id != unused.native
        {
            return Ok(false);
        }
        Ok(self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM session_runs r WHERE r.id = ?1 AND r.session_id = ?2
              AND r.status = 'exited' AND r.exit_code = 0 AND r.signal IS NULL
              AND r.ordinal = (SELECT MAX(ordinal) FROM session_runs WHERE session_id = ?2))",
            rusqlite::params![unused.run, id], |row| row.get(0),
        )?)
    }

    pub(crate) fn shutdown_conversations(&mut self, orderly: bool) -> Result<()> {
        for card in self.conversation_cards.values() {
            card.worker.request_shutdown();
        }
        let mut errors = Vec::new();
        for (id, card) in &mut self.conversation_cards {
            if let Err(error) = card.worker.join_shutdown() {
                errors.push(format!("{id}: {error}"));
                continue;
            }
            if orderly && let Some(run) = card.conversation_run_id.as_deref() {
                // Leave an unconfirmed stop for crash recovery. On clean exit
                // use the same non-activity transition as a terminal worker.
                let command = command(
                    format!("conversation-finish-{run}"),
                    "session.run-exit",
                    format!("conversation:{id}:{run}"),
                );
                match sessions::finish_run_on_shutdown(&mut self.connection, &command, run, 0, None, now()) {
                    Ok(_) => card.conversation_run_id = None,
                    Err(error) => errors.push(format!("{id}: {error}")),
                }
            }
        }
        for (id, worker) in &self.retired_workers {
            if let Err(error) = worker.join() {
                errors.push(format!("{id}: {error}"));
            }
        }
        ensure!(errors.is_empty(), "stop conversations: {}", errors.join("; "));
        Ok(())
    }

    pub(crate) fn save_quit_drafts(&self, root: &Path) -> Result<()> {
        if !self.composer_v1 {
            return Ok(());
        }
        let mut failures = 0;
        for (id, card) in &self.conversation_cards {
            if self.save_quit_draft(root, id, card).is_err() {
                failures += 1;
            }
        }
        ensure!(failures == 0, "退出时有 {failures} 张卡片的草稿保存失败");
        Ok(())
    }

    fn save_quit_draft(&self, root: &Path, id: &str, card: &ConversationCard) -> Result<()> {
        let changes = &card.quit_draft;
        let unused = self.restore_verification_v1 && !self.conversation_fixtures
            && !card.submitted && card.binding_recorded
            && (card.resume_expected.is_none() || changes.resumed_empty)
            && !card.composer.busy(&card.draft)
            && !card.composer.permission_locked()
            && (card.gate.previous.is_none() || card.gate.unused || changes.resumed_empty)
            && matches!(card.state, EngineState::Ready { idle: true, .. })
            && !card.gate.locked()
            && match card.spec.provider {
                ProviderId::Codex => card.gate.managed_codex.is_some(),
                ProviderId::Claude => card.gate.current.as_ref().is_some_and(|b| b.transcript == Some(false)),
                ProviderId::Antigravity => card.gate.current.as_ref().is_some_and(|b|
                    b.facts.confirmed && card.identity.as_deref() == Some(b.facts.id.as_str())),
                _ => false,
            };
        if (!changes.edited && !unused)
            || changes.changed_target
            || changes.unknown
            || self.conversation_handoff_blocks(id)
            || card.has_unresolved_submit()
            || card.pending.is_some()
            || card.composer.busy(&card.draft)
            || card.spec.card_id != id
            || card.worker_failed
        {
            return Ok(());
        }
        let Some(identity) = card.identity.as_deref().filter(|s| !s.trim().is_empty()) else {
            return Ok(());
        };
        let Some(stored) = self.session(id)? else {
            return Ok(());
        };
        let Some(binding) = self.environment_provider_binding(id, &stored.kind)? else { return Ok(()) };
        if stored.archived_at.is_some()
            || stored.kind != provider_kind(card.spec.provider)
            || !card.ready_identity_matches(id, Some(identity))
            || !binding.resumable || binding.provider_session_id != identity
        {
            return Ok(());
        }
        let mut record = ConversationModeRecord::load(root, id)?;
        if record.conversation_mode != ConversationMode::Conversation
            || record.switch_error().is_some()
            || record
                .identity
                .as_deref()
                .is_some_and(|saved| saved != identity)
            || record
                .draft
                .as_ref()
                .is_some_and(|old| old.version > card.draft.version)
        {
            return Ok(());
        }
        // Preserve text and the missing-material guard in one atomic write.
        // A loose anchor without a matching selection isn't a confirmed draft.
        record.unused = if unused && record.identity.is_none() && record.backfill.is_none() {
            card.conversation_run_id.clone().map(|run| Unused {
                run, binding: binding.id, native: identity.to_owned(),
            })
        } else { None };
        if !changes.edited {
            return record.save(root, id);
        }
        let reattach = card.materials.needs_reattachment();
        if card.composing || (card.materials.occupied() && !reattach) {
            if !changes.cleared {
                return Ok(());
            }
            record.draft = None;
            record.reattach_materials = false;
        } else {
            record.draft = (reattach || !card.draft.text.is_empty() || card.draft.view.choice.is_some())
                .then(|| card.draft.clone());
            record.reattach_materials = reattach;
        }
        record.save(root, id)
    }
}

impl ConversationModeRecord {
    // Losing the runtime binding must not turn a saved draft into a fresh
    // session. Inspect still returns the local text on the recovery error.
    pub(super) fn requires_verified_restore(&self) -> bool {
        self.identity.is_some() || self.unused.is_some() || self.reattach_materials
            || self.draft.as_ref().is_some_and(|d| !d.text.is_empty() || d.view.choice.is_some())
    }
}
