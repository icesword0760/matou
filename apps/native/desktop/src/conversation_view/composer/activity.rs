//! One live activity view for the card, independent of the project board.
//! Only a matching live request can open a reply or an approval.
use super::*;
use crate::conversation_view::{RequestState, TimelineKind, ToolStatus, process_group};

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Filter {
    #[default]
    All,
    Running,
    Attention,
    Finished,
    Agents,
}

fn category(kind: &TimelineKind) -> Filter {
    use Filter::*;
    match kind {
        TimelineKind::Tool { status, .. } | TimelineKind::BackgroundTask { status, .. } => {
            match status {
                Some(ToolStatus::Succeeded) => Finished,
                Some(ToolStatus::Cancelled | ToolStatus::Failed) => Attention,
                None => Running,
            }
        }
        TimelineKind::Question { state, .. } | TimelineKind::Approval { state, .. } => {
            match state {
                RequestState::Responding => Running,
                RequestState::Acknowledged => Finished,
                _ => Attention,
            }
        }
        TimelineKind::AssistantText {
            streaming: true, ..
        } => Running,
        TimelineKind::AssistantText { .. } | TimelineKind::CompactionBoundary => Finished,
        TimelineKind::UserText { .. } => All,
    }
}

fn subtask(kind: &TimelineKind) -> bool {
    let TimelineKind::Tool { name, detail, .. } = kind else {
        return false;
    };
    process_group::classify(name, detail).0 == process_group::Category::Subagents
        || detail
            .activity
            .as_ref()
            .and_then(|a| a.kind.as_deref())
            .is_some_and(|k| matches!(k, "agent" | "subtask" | "delegate" | "spawn"))
}

fn close_for_activity(width: f32, pending: bool) -> bool {
    pending || width < 960.
}

fn request_status(state: &RequestState, t: InterfaceLocale) -> &'static str {
    match state {
        RequestState::Pending => t.text("待处理", "Pending"),
        RequestState::Responding => t.text("正在提交", "Submitting"),
        RequestState::DeliveryUnknown => t.text("送达未确认", "Unconfirmed"),
        RequestState::Acknowledged => t.text("已处理", "Resolved"),
        RequestState::Cancelled => t.text("已取消", "Cancelled"),
        RequestState::Expired => t.text("已过期", "Expired"),
    }
}

impl ConversationView {
    pub(super) fn session_activity(
        &self,
        mut rows: Stateful<Div>,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let t = self.strip_locale;
        let style = crate::right_drawer::DrawerPalette::for_skin(&self.skin);
        let trace = name == "trace";
        let agents = matches!(name, "agents" | "subagents" | "list-agents");
        let filter = self.composer.activity_filter;
        let mut choices = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .px(px(12.))
            .pb(px(6.))
            .gap(px(4.));
        for (i, (value, label)) in [
            (Filter::All, t.text("全部", "All")),
            (Filter::Running, t.text("进行中", "Running")),
            (Filter::Attention, t.text("需关注", "Attention")),
            (Filter::Finished, t.text("已完成", "Done")),
            (Filter::Agents, t.text("子任务", "Subtasks")),
        ]
        .into_iter()
        .enumerate()
        {
            if agents && value == Filter::Agents {
                continue;
            }
            choices = choices.child(
                div()
                    .id(("activity-filter", i))
                    .debug_selector(move || format!("activity-filter-{i}"))
                    .h(px(25.))
                    .px(px(7.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(rgba(if filter == value {
                        style.accent
                    } else {
                        style.border
                    }))
                    .bg(rgba(if filter == value {
                        style.accent_soft
                    } else {
                        style.muted_bg
                    }))
                    .text_color(rgba(if filter == value {
                        style.accent
                    } else {
                        style.secondary
                    }))
                    .flex()
                    .items_center()
                    .text_size(px(11.))
                    .cursor_pointer()
                    .child(label)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.composer.activity_filter = value;
                        cx.notify();
                    })),
            );
        }
        rows = rows.child(choices);
        if agents || filter == Filter::Agents {
            rows=rows.child(div().flex_none().text_size(px(12.)).text_color(rgba(style.secondary)).child(t.text(
              "仅显示本卡报告的子任务。点击查看调用记录。派活和分支由各自的卡片管理。",
              "Subtasks reported here are read-only. Open a row to inspect it. Manage assignments and branches on their cards.")));
        }
        let mut count = 0usize;
        let mut truncated = false;
        for item in self.timeline.items().iter().rev() {
            let state = category(&item.kind);
            if !matches!(filter, Filter::All | Filter::Agents) && filter != state {
                continue;
            }
            let is_subtask = subtask(&item.kind);
            if (agents || filter == Filter::Agents) && !is_subtask {
                continue;
            }
            let status = |s: &Option<ToolStatus>| match s {
                Some(ToolStatus::Succeeded) => t.text("已完成", "Completed"),
                Some(ToolStatus::Cancelled) => t.text("已取消", "Cancelled"),
                Some(ToolStatus::Failed) => t.text("失败", "Failed"),
                None => t.text("进行中", "Running"),
            };
            let (label, detail) = match &item.kind {
                TimelineKind::BackgroundTask { status: s, task_id } => (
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
                    if !trace && !is_subtask {
                        continue;
                    }
                    let label = if is_subtask {
                        let name = detail
                            .activity
                            .as_ref()
                            .and_then(|a| a.name.as_deref())
                            .filter(|n| !n.trim().is_empty())
                            .unwrap_or(tool);
                        format!("{} · {}", t.text("原生子任务", "Subtask"), name)
                    } else {
                        tool.clone()
                    };
                    (label.chars().take(80).collect(), status(s))
                }
                TimelineKind::UserText { text, .. } if trace => {
                    (text.chars().take(72).collect(), t.text("提问", "Question"))
                }
                TimelineKind::AssistantText { text, streaming } if trace => (
                    text.chars().take(72).collect(),
                    if *streaming {
                        t.text("回复中", "Streaming")
                    } else {
                        t.text("回复", "Reply")
                    },
                ),
                TimelineKind::Approval { state, .. } if trace => (
                    t.text("请求审批", "Approval request").into(),
                    request_status(state, t),
                ),
                TimelineKind::Question { state, .. } if trace => (
                    t.text("请求回答", "Input request").into(),
                    request_status(state, t),
                ),
                TimelineKind::CompactionBoundary if trace => {
                    (t.text("上下文已压缩", "Context compacted").into(), "")
                }
                _ => continue,
            };
            if count == 150 {
                truncated = true;
                break;
            }
            let id = item.id.clone();
            let position = self.live_rows.positions.get(&id).copied().or_else(|| {
                let group = self.timeline.process_group_for(&id)?;
                self.live_rows.group_positions.get(&group.id).copied()
            });
            let target = position.and_then(|i| self.anchor_at(self.replay.prefix_len() + i));
            let row = div()
                .id(("activity-event", count))
                .debug_selector(move || format!("activity-event-{count}"))
                .flex_none()
                .flex()
                .items_center()
                .gap(px(7.))
                .px(px(8.))
                .py(px(6.))
                .mx(px(12.))
                .text_size(px(12.))
                .rounded(px(7.))
                .child(div().flex_1().min_w_0().truncate().child(label))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(rgba(if state == Filter::Attention {
                            style.warning_text
                        } else {
                            style.secondary
                        }))
                        .child(detail),
                );
            rows = rows.child(
                row.when(target.is_none() && !self.request_is_pending(&id), |el| {
                    el.text_color(rgba(style.secondary))
                })
                .when(target.is_some() || self.request_is_pending(&id), |el| {
                    el.cursor_pointer()
                        .hover(|s| s.bg(rgba(style.muted_bg)))
                        .on_click(cx.listener(move |view, _, w, cx| {
                            if view.request_is_pending(&id) {
                                view.dismiss_drawer(cx);
                                view.composer.close();
                                view.open_request(id.clone(), cx);
                            } else if let Some(index) =
                                target.as_ref().and_then(|a| view.anchor_index(a))
                            {
                                if close_for_activity(w.viewport_size().width / px(1.), false) {
                                    view.dismiss_drawer(cx);
                                    view.composer.close();
                                }
                                view.reveal_activity(&id, w, cx);
                                view.list.scroll_to(ListOffset {
                                    item_ix: index,
                                    offset_in_item: px(0.),
                                });
                                view.set_follow_tail(false);
                                w.focus(&view.input.focus);
                                cx.notify();
                            }
                        }))
                }),
            );
            count += 1;
        }
        if truncated {
            rows = rows.child(
                div()
                    .id("activity-limit")
                    .debug_selector(|| "activity-limit".into())
                    .flex_none()
                    .px(px(12.))
                    .py(px(8.))
                    .text_size(px(11.))
                    .text_color(rgba(style.secondary))
                    .child(t.text("仅显示最近 150 条活动", "Showing the latest 150 activities")),
            );
        }
        if count == 0 {
            let note = if filter != Filter::All {
                t.text("当前筛选下暂无记录", "No matching activity")
            } else if trace {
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
            rows = rows.child(
                div()
                    .flex_none()
                    .px(px(12.))
                    .py(px(6.))
                    .text_size(px(12.))
                    .text_color(rgba(style.secondary))
                    .child(note),
            );
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::{Filter, RequestState, TimelineKind, ToolStatus, category, close_for_activity};
    #[::core::prelude::v1::test]
    fn ordinary_activity_keeps_wide_drawer_open_but_approval_and_narrow_return_the_stage() {
        assert!(!close_for_activity(960., false));
        assert!(!close_for_activity(1400., false));
        assert!(close_for_activity(959., false));
        assert!(close_for_activity(1400., true));
    }
    #[::core::prelude::v1::test]
    fn unsettled_activity_stays_distinct_from_finished_work() {
        let question = |state| TimelineKind::Question {
            request_id: "q".into(),
            state,
        };
        let task = |status| TimelineKind::BackgroundTask {
            task_id: "t".into(),
            status,
        };
        assert!(category(&question(RequestState::Pending)) == Filter::Attention);
        assert!(category(&question(RequestState::Acknowledged)) == Filter::Finished);
        assert!(category(&task(None)) == Filter::Running);
        assert!(category(&task(Some(ToolStatus::Failed))) == Filter::Attention);
        assert!(category(&task(Some(ToolStatus::Succeeded))) == Filter::Finished);
    }
}
