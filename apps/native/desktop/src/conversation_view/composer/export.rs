//! Markdown for the messages already present in this card. This action
//! never opens a provider archive, reads a draft or contacts a model.
use super::*;
use crate::conversation_view::{HistoryItemKind, TimelineKind, process_group_view::LiveRow};
use matou_native_runtime::conversation::RequestState;
use std::{borrow::Cow, io::Write, path::Path};

impl ConversationView {
    pub(super) fn loaded_chat_text(&self) -> impl Iterator<Item = (HistoryItemKind, Cow<'_, str>)> {
        let live = self.live_rows.rows.iter().filter_map(|row| {
            let LiveRow::Item(id) = row else { return None };
            match &self.timeline.item(id)?.kind {
                TimelineKind::UserText { text, .. } => Some((HistoryItemKind::User, Cow::Borrowed(text.as_str()))),
                TimelineKind::Question { state: RequestState::Acknowledged, .. } => {
                    let reply = self.request_controls.get(id)?.reply.as_ref()?;
                    Some((HistoryItemKind::User, Cow::Owned(reply.text(self.strip_locale))))
                }
                TimelineKind::AssistantText {
                    text,
                    streaming: false,
                } => Some((HistoryItemKind::Assistant, Cow::Borrowed(text.as_str()))),
                _ => None,
            }
        });
        self.replay
            .loaded_messages(self.strip_locale)
            .chain(live)
            .filter(|(_, body)| !body.trim().is_empty())
    }

    pub(super) fn open_export(&mut self, key: Key, cx: &mut Context<Self>) {
        self.composer.close();
        if key.id == "dsh-archive" && !self.archive_available() {
            self.composer.feedback = Some(self.strip_locale.text(
                "请等当前任务结束后再导出日志", "Wait for the current task to finish before exporting logs.",
            ).into());
            cx.notify();
            return;
        }
        if let Some(op) = self.setting_op(key) {
            if op.binding.key.id == "dsh-archive" {
                self.choose_archive_path(op, cx);
            } else if op.binding.key.id == "local-export" {
                self.save_export(op, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn save_export(&mut self, op: Submit, cx: &mut Context<Self>) {
        let locale = self.strip_locale;
        let Some(catalog) = self.composer.catalog.as_ref() else { return };
        let provider = catalog.provider;
        if self.locked() || !self.export_current(&op, provider) {
            return;
        }
        // Freeze the approved text before opening the system picker. A
        // later message, even on this card, must not join the export.
        let mut messages = self.loaded_chat_text().peekable();
        if messages.peek().is_none() {
            return;
        }
        let mut markdown = locale.text(
            "# 对话记录\n\n仅含导出时这张卡已加载的问答正文。\n",
            "# Conversation\n\nOnly the messages loaded in this card at export time are included.\n",
        ).to_owned();
        for (kind, body) in messages {
            let role = if kind == HistoryItemKind::User {
                locale.text("你", "You")
            } else {
                locale.text("助手", "Assistant")
            };
            markdown.push_str("\n## ");
            markdown.push_str(role);
            markdown.push_str("\n\n");
            markdown.push_str(&body);
            markdown.push('\n');
        }
        let save = cx.prompt_for_new_path(Path::new(""), Some("Matou.md"));
        cx.spawn(async move |view, cx| {
            let result = match save.await {
                Ok(Ok(Some(path))) => {
                    if !view
                        .update(cx, |v, _| v.export_current(&op, provider))
                        .unwrap_or(false)
                    {
                        return;
                    }
                    cx.background_executor()
                        .spawn(async move { save_markdown(&path, &markdown, locale) })
                        .await
                }
                Ok(Ok(None)) => locale.text("已取消导出", "Export canceled."),
                _ => locale.text("无法打开保存窗口", "Could not open the save dialog."),
            };
            let _ = view.update(cx, |v, cx| {
                if v.export_current(&op, provider) {
                    v.composer.feedback = Some(result.into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn export_current(&self, op: &Submit, provider: ProviderId) -> bool {
        // The menu revision is checked at confirmation. A catalog refresh
        // while Save As is open must not silently discard the approved text.
        let key = &op.binding.key;
        self.composer.catalog.as_ref().is_some_and(|c| {
            c.provider == provider && c.connection == key.connection && c.scope == key.scope
                && c.status == Status::Ready
                && c.entries.iter().any(|e| e.kind == Kind::Export && e.disabled.is_none())
        }) && self.input.authority.as_ref().is_some_and(|d| d.generation == op.generation)
    }
}

fn save_markdown(path: &Path, text: &str, locale: InterfaceLocale) -> &'static str {
    let Some(parent) = path.parent().filter(|_| path.is_absolute()) else {
        return locale.text("请重新选择保存位置", "Choose another location.");
    };
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
    {
        return locale.text(
            "请用 .md 或 .markdown 扩展名保存",
            "Use a .md or .markdown extension.",
        );
    }
    let write = || -> std::io::Result<()> {
        let mut staged = tempfile::NamedTempFile::new_in(parent)?;
        staged.write_all(text.as_bytes())?;
        staged.as_file().sync_all()?;
        // Only the exact path approved by the native Save As dialog.
        staged.persist(path)?;
        Ok(())
    };
    match write() {
        Ok(()) => locale.text("对话已保存为 Markdown", "Conversation saved as Markdown."),
        Err(_) => locale.text(
            "保存失败，请检查位置和写入权限",
            "Save failed. Check the location and write access.",
        ),
    }
}
