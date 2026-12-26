//! User-owned card drafts and the explicit next-message queue. Only the
//! volatile queue may send. Disk contains plain drafts, never live tickets,
//! file capabilities, image bytes, timers or instructions to auto-resume.
use super::*;
use crate::protocol::{ComposerUpdate, DraftAction, DraftSlot, DraftStatus};
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    id: String,
    text: String,
    view: crate::protocol::DraftView,
    reattach: bool,
    uncertain: bool,
}

#[derive(Default)]
pub(super) struct Outbox {
    path: Option<PathBuf>,
    rows: Vec<Saved>,
    ordered: VecDeque<String>,
    sending: Option<String>,
    steer: Option<mpsc::Receiver<crate::protocol::OperationOutcome>>,
    turn: Option<String>,
    ready: bool,
    generation: Option<u64>,
    failed: bool,
}

impl Outbox {
    pub(super) fn load(root: &Path, id: &str) -> Self {
        let path = conversation_mode_path(root, id).with_extension("drafts");
        let rows = match std::fs::File::open(&path) {
            Ok(file) => serde_json::from_reader(file).ok(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Some(vec![]),
            _ => None,
        };
        Self {
            path: Some(path),
            failed: rows.is_none(),
            rows: rows.unwrap_or_default(),
            ..Default::default()
        }
    }
    fn save(&self, rows: &[Saved]) -> Result<()> {
        ensure!(!self.failed, "暂存列表读取失败。请检查本机存储。");
        ensure!(
            rows.len() <= 24 && rows.iter().map(|r| r.text.len()).sum::<usize>() <= 1024 * 1024,
            "暂存空间已满，请先清理不用的草稿。"
        );
        let parent = self
            .path
            .as_deref()
            .and_then(Path::parent)
            .context("当前会话不支持暂存。")?;
        std::fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(&mut file, rows)?;
        file.as_file().sync_all()?;
        file.persist(self.path.as_ref().unwrap())?;
        Ok(())
    }
    pub(super) fn has_saved(&self) -> bool {
        self.failed || !self.rows.is_empty()
    }
    // Editing an earlier prompt may have temporarily displaced a newer
    // draft. Preserve that text before replacing the underlying worker.
    pub(super) fn preserve(&self, draft: &ConversationDraft) -> Result<()> {
        let mut rows = self.rows.clone();
        if rows
            .iter()
            .any(|r| r.text == draft.text && r.view == draft.view && !r.reattach)
        {
            return Ok(());
        }
        rows.push(Saved {
            id: Uuid::new_v4().to_string(),
            text: draft.text.clone(),
            view: draft.view.clone(),
            reattach: false,
            uncertain: false,
        });
        self.save(&rows)
    }

    pub(super) fn active(&self) -> bool {
        !self.ordered.is_empty() || self.sending.is_some()
    }

    pub(super) fn steering(&self) -> bool { self.steer.is_some() }
    pub(super) fn sending(&self) -> bool {
        self.sending.is_some()
    }

    pub(super) fn update(&self, notice: Option<&str>) -> ConversationUpdate {
        let mut rows = Vec::new();
        for item in &self.rows {
            let status = if self.sending.as_deref() == Some(&item.id) {
                DraftStatus::Sending
            } else if item.uncertain {
                DraftStatus::Unconfirmed
            } else if self.ordered.contains(&item.id) {
                DraftStatus::Queued
            } else {
                DraftStatus::Saved
            };
            rows.push(DraftSlot {
                id: item.id.clone(),
                text: item.text.chars().take(156).collect(),
                reattach: item.reattach,
                status,
            });
        }
        let notice = if self.failed {
            Some("暂存列表读取失败。请检查本机存储。")
        } else {
            notice
        };
        ConversationUpdate::Composer(ComposerUpdate::Drafts {
            rows,
            notice: notice.map(str::to_owned),
            changed: false,
        })
    }
    fn stop(&mut self) {
        self.ordered.clear();
        self.sending = None;
        self.steer = None;
        self.turn = None;
        self.generation = None;
        self.ready = false;
    }

    fn settle(&mut self, accepted: bool) -> ConversationUpdate {
        if accepted && let Some(id) = self.sending.take() {
            let mut rows = self.rows.clone();
            rows.retain(|r| r.id != id);
            if self.save(&rows).is_ok() {
                self.rows = rows;
                return self.update(Some("已送达当前会话"));
            }
        }
        self.stop();
        self.update(Some("上一条的接收状态未确认。其余消息已暂存，请先核对。"))
    }

    fn settle_steer(&mut self, outcome: crate::protocol::OperationOutcome) -> ConversationUpdate {
        use crate::protocol::OperationOutcome;
        if outcome == OperationOutcome::Accepted {
            return self.settle(true);
        }
        if outcome == OperationOutcome::Rejected {
            let mut rows = self.rows.clone();
            if let Some(id) = &self.sending {
                if let Some(row) = rows.iter_mut().find(|row| &row.id == id) {
                    row.uncertain = false;
                }
            }
            if self.save(&rows).is_ok() {
                self.rows = rows;
                self.stop();
                return self.update(Some("插话未送达，消息已恢复为暂存。"));
            }
        }
        self.stop();
        self.update(Some("插话接收状态未确认，请先核对。其余消息已暂存。"))
    }
}

impl ConversationCard {
    fn steer_queued(&mut self, id: String, expected_turn: String) -> Result<Vec<ConversationUpdate>> {
        ensure!(self.worker.supports_steer && self.worker.models.lock().unwrap().steer
            && matches!(self.state, EngineState::Ready { root_running: true, waiting: false, .. })
            && self.composer.turn.as_ref() == Some(&expected_turn)
            && self.outbox.turn.as_ref() == Some(&expected_turn)
            && self.outbox.generation == Some(self.worker_generation)
            && self.outbox.sending.is_none() && self.outbox.steer.is_none()
            && self.pending.is_none() && self.outbox.ordered.contains(&id),
            "本轮或队列已变化，消息已保留。");
        self.validate_delivery()?;
        let mut rows = self.outbox.rows.clone();
        let row = rows.iter_mut().find(|row| row.id == id).context("这条记录已更新。")?;
        ensure!(!row.uncertain && !row.reattach && row.view.choice.is_none()
            && !row.text.trim_start().starts_with(['/', '$', '@']), "只支持插话普通文字。");
        self.check_text(&row.text, false, &[], &[])?;
        let meta = conversation::EventMeta {
            card_id: self.spec.card_id.clone(), provider: self.spec.provider,
            session_id: self.identity.clone().filter(|id| !id.is_empty()).context("当前会话尚未就绪。")?,
            generation: self.worker_generation, sequence: 0,
        };
        let text = row.text.clone();
        row.uncertain = true;
        // Extract first, then persist; failed persistence restores the exact position.
        let index = self.outbox.ordered.iter().position(|queued| queued == &id)
            .context("这条消息已不在队列中。")?;
        self.outbox.ordered.remove(index);
        if let Err(error) = self.outbox.save(&rows) {
            self.outbox.ordered.insert(index, id);
            return Err(error);
        }
        self.outbox.rows = rows;
        self.outbox.sending = Some(id.clone());
        let operation = conversation::CheckedOperation::turn(meta,
            format!("queued-steer-{id}-{}", Uuid::new_v4()), expected_turn, Some(text));
        match self.worker.operation(operation) {
            Ok(reply) => self.outbox.steer = Some(reply),
            Err(_) => return Ok(vec![self.outbox.settle_steer(crate::protocol::OperationOutcome::Unknown)]),
        }
        Ok(vec![self.outbox.update(Some("正在插话…"))])
    }

    fn draft_slot(&self) -> Saved {
        Saved {
            id: Uuid::new_v4().to_string(),
            text: self.draft.text.clone(),
            view: self.draft.view.clone(),
            reattach: self.materials.needs_reattachment(),
            uncertain: false,
        }
    }

    pub(super) fn manage_drafts(
        &mut self,
        scope: u64,
        generation: &str,
        version: u64,
        action: DraftAction,
    ) -> Result<Vec<ConversationUpdate>> {
        ensure!(
            self.hud_ready()
                && !self.continuation.replacing()
                && self.composer.scope == scope
                && self.composer.subscribed()
                && scope != 0
                && !self.composing,
            "草稿已变化，请重试。"
        );
        if matches!(action, DraftAction::List) {
            return Ok(vec![self.outbox.update(None)]);
        }
        ensure!(
            !self.continuation.staged()
                && !self.continuation.needs_text()
                && self.draft.generation == generation
                && self.draft.version == version
                && self.pending.is_none()
                && !self.has_unresolved_submit()
                && !self.composer.busy(&self.draft)
                && !self.composer.permission_locked(),
            "草稿正在更新，暂时无法更换。"
        );
        if let DraftAction::SteerQueued { id, expected_turn } = action {
            return self.steer_queued(id, expected_turn);
        }
        let mut rows = self.outbox.rows.clone();
        let mut restored = None;
        let mut change = false;
        let mut queue = None;
        let mut remove = None;
        let current = self.draft_slot();
        let has_current = !current.text.trim().is_empty() || current.reattach;
        let notice = match action {
            DraftAction::List => unreachable!(),
            DraftAction::SteerQueued { .. } => unreachable!(),
            DraftAction::Save | DraftAction::Queue => {
                ensure!(has_current, "请先输入消息。");
                let queued = action == DraftAction::Queue;
                if queued {
                    let active = self
                        .composer
                        .turn
                        .as_ref()
                        .context("本轮已结束，草稿已保留。")?;
                    ensure!(
                        matches!(
                            self.state,
                            EngineState::Ready {
                                root_running: true,
                                waiting: false,
                                ..
                            }
                        ) && !self.materials.occupied()
                            && self.draft.view.choice.is_none()
                            && !self.draft.text.trim_start().starts_with(['/', '$', '@']),
                        "只支持排队普通文字。请单独确认附件、指令和审批。"
                    );
                    self.check_text(
                        &current.text,
                        false,
                        &self.append_offsets,
                        &self.history.uncertain,
                    )?;
                    queue = Some((active.clone(), current.id.clone()));
                }
                let notice = if queued {
                    "已加入本卡队列。断开后转为暂存。"
                } else if current.reattach {
                    "已暂存文字。取回后请重新选择附件。"
                } else {
                    "已暂存到本卡。"
                };
                rows.push(current);
                change = true;
                notice
            }
            DraftAction::Take(ref id)
            | DraftAction::Remove(ref id)
            | DraftAction::Withdraw(ref id) => {
                ensure!(
                    self.outbox.sending.as_ref() != Some(id),
                    "消息正在发送，无法撤回。"
                );
                let index = rows
                    .iter()
                    .position(|r| &r.id == id)
                    .context("这条记录已更新。")?;
                remove = Some(id.clone());
                match action {
                    DraftAction::Take(_) => {
                        restored = Some(rows.remove(index));
                        if has_current {
                            rows.push(current);
                        }
                        change = true;
                        if has_current {
                            "已取回。原草稿已暂存。"
                        } else {
                            "已放回输入框。"
                        }
                    }
                    DraftAction::Withdraw(_) => {
                        ensure!(self.outbox.ordered.contains(id), "这条消息已不在队列中。");
                        "已撤回并暂存。"
                    }
                    _ => {
                        rows.remove(index);
                        "已移除暂存草稿。"
                    }
                }
            }
        };
        self.outbox.save(&rows)?;
        self.outbox.rows = rows;
        if let Some(id) = remove {
            self.outbox.ordered.retain(|r| r != &id);
        }
        if let Some((turn, id)) = queue {
            self.outbox.generation = Some(self.worker_generation);
            self.outbox.turn = Some(turn);
            self.outbox.ordered.push_back(id);
            self.outbox.ready = false;
        }
        let mut results = vec![self.outbox.update(Some(notice))];
        if change {
            self.materials.revoke();
            let reattach = restored.as_ref().is_some_and(|r| r.reattach);
            self.materials = materials::Tray::restored(reattach);
            self.set_draft(
                restored
                    .as_ref()
                    .map(|r| r.text.clone())
                    .unwrap_or_default(),
            );
            if let Some(old) = restored {
                self.draft.view = old.view;
            }
            self.quit_draft
                .changed(!reattach && self.draft.text.is_empty());
            results.push(ConversationUpdate::Draft(self.draft.clone()));
            if let ConversationUpdate::Composer(ComposerUpdate::Drafts { changed, .. }) =
                &mut results[0]
            {
                *changed = true;
            }
            if reattach {
                results.push(ConversationUpdate::Composer(ComposerUpdate::Materials(
                    self.materials.redacted(self.composer.scope, &self.draft),
                )));
            }
        }
        Ok(results)
    }

    /// Native completion is the only trigger. Polling alone, Ready after a
    /// reconnect, or a local Stop never authorizes delivery of another turn.
    pub(super) fn advance_queue(&mut self, updates: &mut Vec<ConversationUpdate>) {
        use conversation::ConversationEvent as Event;
        if let Some(reply) = &self.outbox.steer {
            let outcome = match reply.try_recv() {
                Ok(outcome) => Some(outcome),
                Err(mpsc::TryRecvError::Disconnected) => Some(crate::protocol::OperationOutcome::Unknown),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(outcome) = outcome {
                self.outbox.steer = None;
                updates.push(self.outbox.settle_steer(outcome));
            }
        }
        if !self.outbox.active() {
            return;
        }
        let mut pause = self.outbox.generation != Some(self.worker_generation)
            || self.worker_failed
            || self.gate.locked()
            || matches!(
                self.state,
                EngineState::RecoveryFailed
                    | EngineState::Stopping
                    | EngineState::Stopped
                    | EngineState::StopUnconfirmed
            );
        let mut settled = None;
        for update in updates.iter() {
            match update {
                ConversationUpdate::Envelope(envelope) => match &envelope.event {
                    Event::TurnStarted { turn_id } => {
                        if self.outbox.sending.is_some() || self.outbox.turn.is_none() {
                            self.outbox.turn = Some(turn_id.clone());
                        }
                        self.outbox.ready = false;
                    }
                    Event::TurnEnded {
                        turn_id, reason, ..
                    } if self.outbox.turn.as_ref() == Some(turn_id) => {
                        if *reason == conversation::TurnEndReason::Completed {
                            self.outbox.ready = true;
                            self.outbox.turn = None;
                        } else {
                            pause = true;
                        }
                    }
                    Event::Error { .. } | Event::TurnStoppedLocally { .. } | Event::Ready => {
                        pause = true
                    }
                    _ => {}
                },
                ConversationUpdate::Receipt(receipt)
                    if self.outbox.sending.is_some() && self.outbox.steer.is_none() => {
                    settled = Some(receipt.accepted)
                }
                ConversationUpdate::Error { .. } if self.outbox.sending.is_some() => pause = true,
                _ => {}
            }
        }
        if let Some(accepted) = settled {
            updates.push(self.outbox.settle(accepted));
        }
        if !self.outbox.active() {
            return;
        }
        if self.outbox.steer.is_some() {
            // Remember turn completion while awaiting the checked acknowledgement,
            // but a generic send receipt can never settle this queued insertion.
            if pause {
                self.outbox.ordered.clear();
                self.outbox.ready = false;
            }
            return;
        }
        if pause {
            self.outbox.stop();
            updates.push(self.outbox.update(Some("队列已暂停，剩余消息已转为暂存。")));
            return;
        }
        if !self.outbox.ready
            || self.outbox.sending.is_some()
            || self.pending.is_some()
            || !matches!(
                self.state,
                EngineState::Ready {
                    idle: true,
                    waiting: false,
                    ..
                }
            )
            || self.composer.permission_locked()
            || self.composer.busy(&self.draft)
        {
            return;
        }
        let Some(id) = self.outbox.ordered.pop_front() else {
            return;
        };
        self.outbox.ready = false;
        let mut rows = self.outbox.rows.clone();
        let Some(row) = rows.iter_mut().find(|r| r.id == id) else {
            return;
        };
        row.uncertain = true;
        let text = row.text.clone();
        // Mark uncertain on disk before handing bytes to a provider.
        if self.outbox.save(&rows).is_err() || self.check_text(&text, false, &[], &[]).is_err() {
            self.outbox.stop();
            updates.push(self.outbox.update(Some("消息校验失败，队列已转为暂存。")));
            return;
        }
        self.outbox.rows = rows;
        self.outbox.sending = Some(id);
        if self.submit(text, None, SendIntent::NewTurn, false).is_err() {
            updates.push(self.outbox.settle(false));
        } else {
            updates.push(self.outbox.update(Some("正在发送下一条…")));
        }
    }
}

#[cfg(all(test, feature = "conversation-fake"))]
mod tests {
    use super::*;
    use crate::protocol::OperationOutcome;
    use conversation::*;

    // Keep the real worker/controller arbitration; this adapter only adds the
    // provider's checked-turn receipt to the existing deterministic fake.
    struct SteerAdapter(fake::FakeAdapter);
    impl Adapter for SteerAdapter {
        fn set_generation(&mut self, n: u64) { self.0.set_generation(n) }
        fn start(&mut self, spec: StartSpec) -> Result<String, AdapterError> { self.0.start(spec) }
        fn resume(&mut self, id: String) -> Result<String, AdapterError> { self.0.resume(id) }
        fn send(&mut self, input: SendInput) -> Result<SendReceipt, AdapterError> { self.0.send(input) }
        fn supports_steer(&self) -> bool { true }
        fn execute_checked(&mut self, op: &CheckedOperation) -> Result<DispatchAck, AdapterError> {
            let CheckedAction::Turn { guidance: Some(text), .. } = op.action() else {
                return Err(AdapterError::unsupported("checked-turn"));
            };
            let receipt = self.0.send(SendInput { text: text.clone(), attachments: vec![], intent: SendIntent::SteerCurrent })?;
            Ok(op.ack(receipt.accepted, None))
        }
        fn answer_approval(&mut self, meta: &EventMeta, id: &str, decision: ApprovalDecision) -> Result<(), AdapterError> {
            self.0.answer_approval(meta, id, decision)
        }
        fn answer_question(&mut self, meta: &EventMeta, id: &str, answers: Vec<QuestionAnswer>) -> Result<(), AdapterError> {
            self.0.answer_question(meta, id, answers)
        }
        fn interrupt(&mut self) -> Result<(), AdapterError> { self.0.interrupt() }
        fn list_commands(&self) -> Vec<CommandDescriptor> { self.0.list_commands() }
        fn set_model(&mut self, value: &str) -> Result<(), AdapterError> { self.0.set_model(value) }
        fn set_permission_mode(&mut self, value: &str) -> Result<(), AdapterError> { self.0.set_permission_mode(value) }
        fn shutdown(&mut self) -> Result<(), AdapterError> { self.0.shutdown() }
        fn poll(&mut self, timeout: std::time::Duration) -> Result<Vec<EventEnvelope>, AdapterError> { self.0.poll(timeout) }
    }

    fn queued(root: &Path, id: &str) -> Result<ShellOwner> {
        let mut owner = super::super::submit_tests::fixture(root, id, ProviderId::Codex)?;
        let card = owner.conversation_cards.get_mut(id).unwrap();
        card.worker.shutdown()?;
        let fake = fake::FakeAdapter::scripted(vec![]);
        card.demo_calls = fake.calls();
        (card.worker, card.events) = ConversationWorker::spawn(id.into(), ProviderId::Codex, Box::new(SteerAdapter(fake)));
        card.state = EngineState::Starting;
        card.worker.send_command(ConversationWorkerCommand::Start(card.spec.clone()))?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !matches!(card.state, EngineState::Ready { .. }) {
            assert!(std::time::Instant::now() < deadline);
            card.poll_events(false, 64);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        card.subscribe();
        card.submit("start".into(), None, SendIntent::NewTurn, false)?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while card.pending.is_some() || card.composer.turn.is_none() {
            assert!(std::time::Instant::now() < deadline);
            card.poll_events(false, 64);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        card.state = EngineState::Ready { idle: false, root_running: true, waiting: false, background_tasks: 0 };
        card.composer.turn = Some("turn-1".into());
        card.worker.supports_steer = true;
        card.worker.models.lock().unwrap().steer = true;
        card.outbox = Outbox::load(root, id);
        card.outbox.rows = vec![Saved { id: "queued".into(), text: "keep every word".into(),
            view: card.draft.view.clone(), reattach: false, uncertain: false }];
        card.outbox.ordered.push_back("queued".into());
        card.outbox.turn = Some("turn-1".into());
        card.outbox.generation = Some(card.worker_generation);
        card.outbox.save(&card.outbox.rows)?;
        Ok(owner)
    }

    fn steer(card: &mut ConversationCard) -> Result<Vec<ConversationUpdate>> {
        card.manage_drafts(card.composer.scope, &card.draft.generation.clone(), card.draft.version,
            DraftAction::SteerQueued { id: "queued".into(), expected_turn: "turn-1".into() })
    }

    #[test]
    fn a10_steer_guards_are_atomic() -> Result<()> {
        for case in ["ended", "new-turn", "queue-turn", "queue-generation", "sending", "pending", "unsupported", "model", "waiting", "not-queued", "uncertain", "reattach", "command", "invalid-text", "save-failed", "valid"] {
            let root = tempfile::tempdir()?;
            let id = Uuid::new_v4().to_string();
            let mut owner = queued(root.path(), &id)?;
            let card = owner.conversation_cards.get_mut(&id).unwrap();
            match case {
                "ended" => card.composer.turn = None,
                "new-turn" => card.composer.turn = Some("new-turn".into()),
                "queue-turn" => card.outbox.turn = Some("previous-turn".into()),
                "queue-generation" => card.outbox.generation = Some(card.worker_generation + 1),
                "sending" => card.outbox.sending = Some("queued".into()),
                "pending" => card.pending = Some(PendingConversationSend { control_id: None, key: None,
                    draft_to_clear: None, reply: mpsc::channel().1 }),
                "unsupported" => card.worker.supports_steer = false,
                "model" => card.worker.models.lock().unwrap().steer = false,
                "waiting" => card.state = EngineState::Ready { idle: false, root_running: true, waiting: true, background_tasks: 0 },
                "not-queued" => card.outbox.ordered.clear(),
                "uncertain" => card.outbox.rows[0].uncertain = true,
                "reattach" => card.outbox.rows[0].reattach = true,
                "command" => card.outbox.rows[0].text = "/compact".into(),
                "invalid-text" => card.outbox.rows[0].text.clear(),
                "save-failed" => {
                    card.outbox.path = Some(root.path().to_path_buf());
                    card.outbox.ordered.push_front("first".into());
                    card.outbox.ordered.push_back("last".into());
                }
                _ => (),
            }
            let disk_path = conversation_mode_path(root.path(), &id).with_extension("drafts");
            let disk = std::fs::read(&disk_path)?;
            if case == "valid" {
                steer(card)?;
                assert_eq!(card.outbox.sending.as_deref(), Some("queued"));
                assert!(card.outbox.ordered.is_empty());
                assert!(Outbox::load(root.path(), &id).rows[0].uncertain);
                assert!(steer(card).is_err());
            } else {
                assert!(steer(card).is_err(), "{case}");
                assert_eq!(std::fs::read(&disk_path)?, disk, "{case}");
                assert!(card.demo_calls.lock().unwrap().sent.len() == 1, "{case}");
                assert_eq!(card.outbox.rows[0].uncertain, case == "uncertain", "{case}");
                if case == "save-failed" {
                    assert_eq!(card.outbox.ordered.iter().map(String::as_str).collect::<Vec<_>>(),
                        ["first", "queued", "last"]);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn a10_steer_outcomes_preserve_rejected_and_unknown_without_retry() -> Result<()> {
        for outcome in [OperationOutcome::Accepted, OperationOutcome::Rejected, OperationOutcome::Unknown] {
            let root = tempfile::tempdir()?;
            let id = Uuid::new_v4().to_string();
            let mut owner = queued(root.path(), &id)?;
            let card = owner.conversation_cards.get_mut(&id).unwrap();
            card.outbox.rows[0].uncertain = true;
            card.outbox.sending = Some("queued".into());
            card.outbox.ordered.push_back("other".into());
            card.outbox.save(&card.outbox.rows)?;
            let (tx, rx) = mpsc::channel();
            card.outbox.steer = Some(rx);
            tx.send(outcome.clone())?;
            card.advance_queue(&mut vec![]);
            assert!(card.outbox.sending.is_none());
            let disk = Outbox::load(root.path(), &id);
            if outcome == OperationOutcome::Accepted {
                assert!(disk.rows.is_empty());
            } else {
                assert_eq!(disk.rows[0].text, "keep every word");
                assert_eq!(disk.rows[0].uncertain, outcome == OperationOutcome::Unknown);
                assert!(card.outbox.ordered.is_empty());
            }
            card.advance_queue(&mut vec![]);
            assert!(card.demo_calls.lock().unwrap().sent.len() == 1);
        }
        Ok(())
    }

    #[test]
    fn a10_steer_checked_delivery_accepts_once_and_rejects_cross_turn() -> Result<()> {
        for cross_turn in [false, true] {
            let root = tempfile::tempdir()?;
            let id = Uuid::new_v4().to_string();
            let mut owner = queued(root.path(), &id)?;
            let card = owner.conversation_cards.get_mut(&id).unwrap();
            if cross_turn {
                // Owner has not yet seen the worker's replacement turn: the execution
                // point must still reject a matching Owner-side stale expectation.
                card.composer.turn = Some("old-ended-turn".into());
                card.outbox.turn = Some("old-ended-turn".into());
                card.manage_drafts(card.composer.scope, &card.draft.generation.clone(), card.draft.version,
                    DraftAction::SteerQueued { id: "queued".into(), expected_turn: "old-ended-turn".into() })?;
            } else {
                steer(card)?;
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while card.outbox.sending.is_some() {
                assert!(std::time::Instant::now() < deadline);
                card.advance_queue(&mut vec![]);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            let disk = Outbox::load(root.path(), &id);
            if cross_turn {
                assert_eq!(disk.rows[0].text, "keep every word");
                assert!(!disk.rows[0].uncertain);
                assert_eq!(card.demo_calls.lock().unwrap().sent.len(), 1);
            } else {
                assert!(disk.rows.is_empty());
                let calls = card.demo_calls.lock().unwrap();
                assert_eq!(calls.sent.len(), 2);
                assert_eq!(calls.sent[1].intent, SendIntent::SteerCurrent);
                assert_eq!(calls.sent[1].text, "keep every word");
            }
        }
        Ok(())
    }

    #[test]
    fn a10_steer_disconnected_reply_is_unconfirmed_and_ignores_other_receipts() -> Result<()> {
        let root = tempfile::tempdir()?;
        let id = Uuid::new_v4().to_string();
        let mut owner = queued(root.path(), &id)?;
        let card = owner.conversation_cards.get_mut(&id).unwrap();
        card.outbox.rows[0].uncertain = true;
        card.outbox.sending = Some("queued".into());
        card.outbox.save(&card.outbox.rows)?;
        let (tx, rx) = mpsc::channel();
        card.outbox.steer = Some(rx);
        card.advance_queue(&mut vec![ConversationUpdate::Receipt(SendReceipt {
            accepted: true, destination: SendDestination::CurrentTurn,
        })]);
        assert_eq!(card.outbox.sending.as_deref(), Some("queued"));
        assert_eq!(card.outbox.rows.len(), 1);
        drop(tx);
        card.advance_queue(&mut vec![]);
        assert!(card.outbox.sending.is_none());
        assert!(card.outbox.ordered.is_empty());
        let disk = Outbox::load(root.path(), &id);
        assert_eq!(disk.rows[0].text, "keep every word");
        assert!(disk.rows[0].uncertain);
        card.advance_queue(&mut vec![]);
        assert_eq!(card.demo_calls.lock().unwrap().sent.len(), 1);
        Ok(())
    }

    #[test]
    fn a10_steer_acknowledgement_wait_keeps_turn_completion() -> Result<()> {
        let root = tempfile::tempdir()?;
        let id = Uuid::new_v4().to_string();
        let mut owner = queued(root.path(), &id)?;
        let card = owner.conversation_cards.get_mut(&id).unwrap();
        card.outbox.rows[0].uncertain = true;
        card.outbox.sending = Some("queued".into());
        card.outbox.ordered.clear();
        let (_tx, rx) = mpsc::channel();
        card.outbox.steer = Some(rx);
        card.advance_queue(&mut vec![ConversationUpdate::Envelope(EventEnvelope {
            meta: EventMeta { card_id: id, provider: ProviderId::Codex,
                session_id: card.identity.clone().unwrap(), generation: card.worker_generation, sequence: 0 },
            event: ConversationEvent::TurnEnded { turn_id: "turn-1".into(),
                reason: TurnEndReason::Completed, detail: None },
        })]);
        assert!(card.outbox.ready);
        assert!(card.outbox.turn.is_none());
        assert_eq!(card.outbox.sending.as_deref(), Some("queued"));
        assert!(card.outbox.rows[0].uncertain);
        Ok(())
    }

    #[test]
    fn a10_steer_settlement_save_failure_retains_recoverable_text() -> Result<()> {
        for outcome in [OperationOutcome::Accepted, OperationOutcome::Rejected] {
            let root = tempfile::tempdir()?;
            let id = Uuid::new_v4().to_string();
            let mut owner = queued(root.path(), &id)?;
            let card = owner.conversation_cards.get_mut(&id).unwrap();
            card.outbox.rows[0].uncertain = true;
            card.outbox.save(&card.outbox.rows)?;
            card.outbox.sending = Some("queued".into());
            card.outbox.path = Some(root.path().to_path_buf());
            card.outbox.settle_steer(outcome);
            assert!(card.outbox.sending.is_none());
            assert!(card.outbox.ordered.is_empty());
            assert!(card.outbox.rows[0].uncertain);
            let disk = Outbox::load(root.path(), &id);
            assert_eq!(disk.rows[0].text, "keep every word");
            assert!(disk.rows[0].uncertain);
        }
        Ok(())
    }
}
