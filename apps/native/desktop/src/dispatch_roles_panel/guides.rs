use super::*;
use matou_native_runtime::foreman;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Topic {
    Practice,
    Parallel,
    Commands,
    First,
    FollowUp,
    Agents,
    Delegation,
}

use Topic::*;

impl Topic {
    pub(super) fn is_reference(self) -> bool {
        matches!(self, Practice | Parallel | Commands)
    }
}

// Present the shipped guide as selectable text, including every row of its
// command tables. Long cells wrap independently instead of requiring sideways scrolling.
fn reference_text(topic: Topic) -> String {
    let mut text = String::new();
    let raw = if topic == Parallel {
        foreman::PARALLEL
    } else {
        foreman::REFERENCE
    };
    let mut sections: Vec<_> = raw
        .split("\n## ")
        .filter(|section| {
            let title = section.lines().next().unwrap_or_default();
            let practical = matches!(
                title,
                "派活粒度和排查示例" | "分工与启动细节" | "交付与验收" | "跟踪与常见错误"
            ) || title.starts_with("和其他技能的关系");
            topic == Parallel || practical == (topic == Practice)
        })
        .collect();
    if topic == Practice {
        sections.sort_by_key(|section| !section.starts_with("派活粒度和排查示例"));
    }
    for section in sections {
        let mut lines = section.lines();
        let title = lines.next().unwrap_or_default();
        if !title.starts_with("# ") {
            text.push_str(&format!("【{title}】\n"));
        }
        for line in lines {
            let line = line
                .trim()
                .trim_start_matches("> ")
                .replace("**", "")
                .replace('`', "")
                .replace("\\|", "|");
            if line.starts_with("|---")
                || line.starts_with("| 命令 |")
                || line.starts_with("| 选项 |")
            {
                continue;
            }
            if let Some(row) = line.strip_prefix("| ").and_then(|s| s.strip_suffix(" |")) {
                let mut cells = row.splitn(3, " | ");
                if let (Some(name), Some(value), Some(description)) =
                    (cells.next(), cells.next(), cells.next())
                {
                    let label = if title == "常用选项" {
                        "默认 "
                    } else {
                        ""
                    };
                    text.push_str(&format!("{name}   ·   {label}{value}\n{description}\n\n"));
                    continue;
                }
            }
            text.push_str(&line);
            text.push('\n');
        }
        text.push('\n');
    }
    text.trim().to_owned()
}

impl DispatchRolesPanel {
    pub(super) fn guide_intro(&self, topic: Topic) -> &'static str {
        if topic.is_reference() {
            self.text(
                "主会话按需查阅的派活方法和命令说明。",
                "The lead consults these guides as needed.",
            )
        } else {
            self.text(
                "预览已保存的运行规则。任务名、路径和反馈为示例。",
                "Saved instructions with example tasks, paths and feedback.",
            )
        }
    }

    pub(super) fn load_guide(&mut self, topic: Topic, cx: &mut Context<Self>) {
        let text = match topic {
            Practice | Parallel | Commands => reference_text(topic),
            First | FollowUp => foreman::common_example(
                &self.documents[DispatchDocument::Handbook as usize].saved,
                self.saved.ask_wait_min,
                topic == FollowUp,
            )
            .trim_start_matches("\n\n---\n")
            .to_owned(),
            Agents => foreman::agent_examples(),
            Delegation => {
                let status = if self.saved.allow_sub_dispatch {
                    "已开启"
                } else {
                    "已关闭"
                };
                format!(
                    "跨执行者转派 · {status}\n\n开启后，码头会为每位符合条件的同伴追加一条说明。同伴须已启用、设为按职责自动派、本机可调用，且与当前执行者不同。转派出去的任务不能再转派。\n\n以转派给 DSH 为例\n{}",
                    foreman::delegation_example()
                )
            }
        };
        let colors = Colors::new(&self.skin);
        self.reader = Some(cx.new(|cx| {
            let mut input = RenameInput::instructions(text, cx.focus_handle().tab_stop(true), cx);
            input.text_color = Some(rgba(colors.input_text));
            input.set_document_read_only(true, cx);
            input
        }));
    }

    pub(super) fn guide_view(&self, topic: Topic, colors: Colors, cx: &mut Context<Self>) -> Div {
        let topics = if topic.is_reference() {
            &[
                (Practice, "派活与审查", "Practice"),
                (Parallel, "并行与合并", "Parallel"),
                (Commands, "命令与异常", "Commands"),
            ][..]
        } else {
            &[
                (First, "首次开工", "First run"),
                (FollowUp, "续做", "Follow-up"),
                (Agents, "执行者差异", "Agents"),
                (Delegation, "转派", "Delegation"),
            ][..]
        };
        let note = match topic {
            First => self.text(
                "获取到主会话记录时还会附上文件路径，见「续做」示例。",
                "Available conversation paths are also included. See Follow-up.",
            ),
            FollowUp => self.text(
                "只附已有的验收反馈、记录路径和额外授权目录。",
                "Feedback, paths and extra directories appear only when available.",
            ),
            Agents => self.text(
                "每轮只追加与执行者和模型匹配的条款。",
                "Only matching agent and model rules are appended.",
            ),
            Delegation => self.text(
                "只有顶层任务可转派一层。",
                "Only top-level assignments may delegate, one level deep.",
            ),
            _ => "",
        };
        let items = topics
            .iter()
            .enumerate()
            .map(|(i, &(next, zh, en))| (10 + i, self.text(zh, en), Page::Guide(next), false))
            .collect();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .justify_between()
                    .gap(px(6.))
                    .flex_none()
                    .child(self.tab_buttons(items, false, colors, cx))
                    .child(Self::label(colors, self.text("只读", "Read only"))),
            )
            .child(
                colors
                    .card()
                    .flex_1()
                    .min_h_0()
                    .when(!note.is_empty(), |el| {
                        el.child(Self::label(colors, note).whitespace_normal().flex_none())
                            .child(div().h(px(1.)).flex_none().bg(rgba(colors.palette.line)))
                    })
                    .children(self.reader.clone()),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{foreman, reference_text, Topic::*};

    #[test]
    fn split_guides_keep_every_reference_section_and_command() {
        let practice = reference_text(Practice);
        let commands = reference_text(Commands);
        assert!(practice.starts_with("【派活粒度"));
        for title in foreman::REFERENCE
            .lines()
            .filter_map(|l| l.strip_prefix("## "))
        {
            let heading = format!("【{title}】");
            assert_ne!(
                practice.contains(&heading),
                commands.contains(&heading),
                "{title}"
            );
        }
        for row in foreman::REFERENCE.lines().filter(|l| l.starts_with("| `")) {
            let name = row
                .split(" | ")
                .next()
                .unwrap()
                .trim_start_matches("| ")
                .replace('`', "")
                .replace("\\|", "|");
            assert!(commands.contains(&name), "{name}");
        }
        assert!(reference_text(Parallel).contains("怎么验收和合并"));
    }
}
