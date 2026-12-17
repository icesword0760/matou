//! Session panels read only the active card. Jump to a stable timeline item
//! rather than a row number that can move when older history is loaded.
use super::*;
use crate::conversation_style::ConversationStyle;
use crate::conversation_view::{TimelineKind, ToolStatus};

impl ConversationView {
    pub(super) fn session_activity(
        &self,
        mut rows: Stateful<Div>,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let t = self.strip_locale;
        let style = ConversationStyle::resolve(&self.skin);
        let trace = name == "trace";
        let agents = matches!(name, "agents" | "subagents" | "list-agents");
        let mut count = 0usize;
        for item in self.timeline.items().iter().rev() {
            let status = |s: &Option<ToolStatus>| match s {
                Some(ToolStatus::Succeeded) => t.text("已完成", "Completed"),
                Some(ToolStatus::Cancelled) => t.text("已取消", "Cancelled"),
                Some(ToolStatus::Failed) => t.text("失败", "Failed"),
                None => t.text("进行中", "Running"),
            };
            let (label, detail) = match &item.kind {
                TimelineKind::BackgroundTask { status: s, task_id } if !agents => (
                    format!(
                        "{} · {}",
                        t.text("后台任务", "Background task"),
                        task_id.chars().take(32).collect::<String>()
                    ),
                    status(s),
                ),
                TimelineKind::Tool {
                    name: tool,
                    status: s,
                    detail,
                    ..
                } => {
                    let kind = detail
                        .activity
                        .as_ref()
                        .and_then(|a| a.kind.as_deref())
                        .unwrap_or(tool)
                        .to_ascii_lowercase();
                    if !trace
                        && !["agent", "subtask", "spawn", "delegate"]
                            .iter()
                            .any(|n| kind.contains(n))
                    {
                        continue;
                    }
                    (tool.chars().take(80).collect(), status(s))
                }
                TimelineKind::UserText { text, .. } if trace => {
                    (text.chars().take(72).collect(), t.text("提问", "Question"))
                }
                TimelineKind::AssistantText { text, .. } if trace => {
                    (text.chars().take(72).collect(), t.text("回复", "Reply"))
                }
                TimelineKind::Approval { .. } if trace => {
                    (t.text("请求审批", "Approval request").to_owned(), "")
                }
                TimelineKind::Question { .. } if trace => {
                    (t.text("请求回答", "Input request").to_owned(), "")
                }
                TimelineKind::CompactionBoundary if trace => {
                    (t.text("上下文已压缩", "Context compacted").to_owned(), "")
                }
                _ => continue,
            };
            let id = item.id.clone();
            let position = self.live_rows.positions.get(&id).copied().or_else(|| {
                let group = self.timeline.process_group_for(&id)?;
                self.live_rows.group_positions.get(&group.id).copied()
            });
            let target = position.and_then(|i| self.anchor_at(self.replay.prefix_len() + i));
            let row = div()
                .id(("activity-event", count))
                .flex_none()
                .flex()
                .items_center()
                .gap(px(7.))
                .px(px(8.))
                .py(px(7.))
                .rounded(px(7.))
                .child(div().flex_1().min_w_0().truncate().child(label))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(rgba(style.secondary))
                        .child(detail),
                );
            rows = rows.child(row.when_some(target, |el, target| {
                el.cursor_pointer()
                    .hover(|s| s.bg(rgba(style.hover)))
                    .on_click(cx.listener(move |view, _, w, cx| {
                        if let Some(index) = view.anchor_index(&target) {
                            view.close_sheet();
                            view.composer.close();
                            view.list.scroll_to(ListOffset {
                                item_ix: index,
                                offset_in_item: px(0.),
                            });
                            view.set_follow_tail(false);
                            w.focus(&view.input.focus);
                            cx.notify();
                        }
                    }))
            }));
            count += 1;
            if count >= 150 {
                break;
            }
        }
        if count == 0 {
            let note = if trace {
                t.text("本次连接还没有事件", "No events since connecting")
            } else if agents {
                t.text(
                    "本次连接还没有子 Agent 活动",
                    "No subagent activity since connecting",
                )
            } else {
                t.text(
                    "本次连接还没有后台任务记录",
                    "No background tasks since connecting",
                )
            };
            rows = rows.child(div().flex_none().child(note));
        }
        rows
    }
}
