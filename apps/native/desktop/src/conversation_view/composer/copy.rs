use super::*;
use matou_native_runtime::conversation::{
    ConversationEvent as Event, EventEnvelope, EventMeta, MessageRole, TimelineItemId,
    TimelineKind, TurnEndReason,
};

// Hold only the visible row's identity. No second copy of the text and no
// fallback to earlier turns after any live input. A restored reply requires
// an explicit final-row identity from the same bound history snapshot.
pub(super) struct Reply {
    start: EventMeta,
    turn: String,
    candidate: Option<String>,
    item: Option<TimelineItemId>,
    complete: bool,
}

impl ConversationView {
    pub(in crate::conversation_view) fn observe_reply(&mut self, envelope: &EventEnvelope) {
        let EventEnvelope { meta, event } = envelope;
        // apply() has checked the card and the bound session. A partial
        // stream can arrive before the catalog or without a TurnStarted.
        if !self.replay.reply_expired && matches!(event,
            Event::TurnStarted { .. } | Event::TurnEnded { .. } |
            Event::TurnStoppedLocally { .. } | Event::Error { .. } |
            Event::MessageDelta { .. } | Event::MessageDone { .. })
        {
            self.replay.reply_expired = true;
            if self.composer.reply.is_none() {
                self.refresh_local_actions();
            }
        }
        if !self
            .composer
            .catalog
            .as_ref()
            .is_some_and(|c| c.provider == meta.provider)
        {
            return;
        }
        if let Event::TurnStarted { turn_id } = event {
            self.composer.reply = Some(Reply {
                start: meta.clone(),
                turn: turn_id.clone(),
                candidate: None,
                item: None,
                complete: false,
            });
        } else if let Some(reply) = &mut self.composer.reply {
            if meta.generation != reply.start.generation
                || meta.session_id != reply.start.session_id
                || meta.card_id != reply.start.card_id
                || meta.provider != reply.start.provider
            {
                self.composer.reply = None;
            } else {
                match event {
                    Event::MessageDone {
                        turn_id,
                        item_id,
                        role: MessageRole::Assistant,
                        text,
                    } if !reply.complete && turn_id == &reply.turn && !text.trim().is_empty() => {
                        if reply.candidate.is_some() {
                            // Multiple blocks without a reliable reply boundary.
                            self.composer.reply = None;
                        } else {
                            reply.candidate = Some(item_id.clone());
                        }
                        return;
                    }
                    Event::TurnEnded {
                        turn_id,
                        reason: TurnEndReason::Completed,
                        ..
                    } if turn_id == &reply.turn && !reply.complete => {
                        reply.complete = true;
                        reply.item = reply.candidate.take().and_then(|id| {
                            self.timeline
                                .items()
                                .iter()
                                .rev()
                                .find(|row| {
                                    row.id.generation == meta.generation
                                        && row.id.native_id == id
                                        && row.sequence > reply.start.sequence
                                        && matches!(
                                            &row.kind,
                                            TimelineKind::AssistantText {
                                                streaming: false,
                                                ..
                                            }
                                        )
                                })
                                .map(|row| row.id.clone())
                        });
                    }
                    Event::MessageDelta { item_id, .. } if !reply.complete => {
                        if reply.candidate.as_ref().is_some_and(|id| id != item_id) {
                            self.composer.reply = None;
                        }
                        return;
                    }
                    Event::ToolStarted { .. } if !reply.complete => {
                        reply.candidate = None;
                        return;
                    }
                    Event::MessageDone {
                        role: MessageRole::User | MessageRole::System,
                        turn_id, ..
                    } if !reply.complete && turn_id == &reply.turn => return,
                    Event::MessageDone { .. }
                    | Event::MessageDelta { .. }
                    | Event::TurnEnded { .. }
                    | Event::TurnStoppedLocally { .. }
                    | Event::Error { .. }
                    | Event::Ready => {
                        self.composer.reply = None;
                    }
                    _ => return,
                }
            }
        } else {
            return;
        }
        self.refresh_local_actions();
    }

    pub fn reply_body(&self) -> Option<&str> {
        if self.composer.reply.is_none() {
            return self.replay.final_reply(self.composer.catalog.as_ref()?.provider);
        }
        let reply = self.composer.reply.as_ref().filter(|r| r.complete)?;
        let id = reply.item.as_ref()?;
        if !self.live_rows.positions.contains_key(id)
            || self.timeline.process_group_for(id).is_some()
        {
            return None;
        }
        match &self.timeline.item(id)?.kind {
            TimelineKind::AssistantText {
                text,
                streaming: false,
            } if !text.trim().is_empty() => Some(text),
            _ => None,
        }
    }

    pub(in crate::conversation_view) fn refresh_local_actions(&mut self) {
        let available = self.reply_body().is_some();
        let can_export = self.loaded_chat_text().next().is_some();
        let Some(c) = &mut self.composer.catalog else {
            return;
        };
        if let Some(entry) = c.entries.iter_mut().find(|e| e.kind == Kind::Export) {
            entry.disabled = (!can_export).then(|| self.strip_locale.text(
                "暂无可导出消息", "No messages yet",
            ).into());
        }
        if let Some(entry) = c.entries.iter_mut().find(|e| e.kind == Kind::CopyReply) {
            entry.version = super::events::sequence().to_string();
            entry.disabled = (!available).then(|| {
                self.strip_locale
                    .text("暂无完整回复", "No complete reply")
                    .into()
            });
        }
    }

    pub(super) fn copy_reply(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.copy_command(cx);
        w.focus(&self.input.focus);
    }

    pub(super) fn copy_command(&mut self, cx: &mut Context<Self>) {
        let Some(body) = self.reply_body() else {
            return;
        };
        #[cfg(test)]
        let requested = self
            .composer
            .clipboard
            .as_ref()
            .is_some_and(|write| write(body));
        #[cfg(not(test))]
        let requested = {
            cx.write_to_clipboard(ClipboardItem::new_string(body.into()));
            true
        };
        self.composer.close();
        self.composer.feedback = Some(
            if requested {
                self.strip_locale
                    .text("已请求复制上一条回复", "Copy requested for the last reply")
            } else {
                self.strip_locale.text("复制失败", "Copy failed")
            }
            .into(),
        );
        cx.notify();
    }
}
