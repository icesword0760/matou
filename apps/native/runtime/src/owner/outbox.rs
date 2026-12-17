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
}

impl ConversationCard {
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
        let mut rows = self.outbox.rows.clone();
        let mut restored = None;
        let mut change = false;
        let mut queue = None;
        let mut remove = None;
        let current = self.draft_slot();
        let has_current = !current.text.trim().is_empty() || current.reattach;
        let notice = match action {
            DraftAction::List => unreachable!(),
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
                ConversationUpdate::Receipt(receipt) if self.outbox.sending.is_some() => {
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
