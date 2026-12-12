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

pub(super) struct Controls {
    pub(super) menu_open: bool,
    pub(super) trigger: FocusHandle,
    items: [FocusHandle; 2],
    back: FocusHandle,
    switch: FocusHandle,
    expand: FocusHandle,
    edit: FocusHandle,
    previous: Page,
    expanded: bool,
}

impl Controls {
    pub(super) fn new(cx: &App) -> Self {
        let focus = || cx.focus_handle().tab_stop(true);
        Self {
            menu_open: false,
            trigger: focus(),
            items: std::array::from_fn(|_| focus()),
            back: focus(),
            switch: focus(),
            expand: focus(),
            edit: focus(),
            previous: Page::Agents,
            expanded: false,
        }
    }
}

// Split at the last heading, even when a saved handbook includes a copy of it.
// Keep the full preview if the runtime changes its headings.
fn preview_text(raw: &str, expanded: bool) -> &str {
    let full = raw.trim_start_matches("\n\n---\n");
    if !expanded && let Some((_, instructions)) = full.rsplit_once("\n## 码头运行说明\n") {
        return instructions;
    }
    full
}

impl DispatchRolesPanel {
    fn guide_title(&self, topic: Topic) -> &'static str {
        if topic.is_reference() {
            self.text("派活参考", "Reference")
        } else {
            self.text("运行约定", "Instructions")
        }
    }

    fn read_only(&self, colors: Colors) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(4.))
            .child(icon("lock", 13., colors.palette.muted >> 8))
            .child(Self::label(colors, self.text("只读", "Read only")))
    }

    pub(super) fn lookup_button(&self, colors: Colors, cx: &mut Context<Self>) -> Div {
        let open = self.guides.menu_open;
        let trigger = Self::button(
            "guide-trigger",
            colors
                .field()
                .h(px(32.))
                .font_weight(FontWeight(550.))
                .when(open, |el| el.border_color(rgba(colors.palette.accent)))
                .hover(move |el| el.bg(rgba(colors.palette.accent_soft)))
                .child(icon("book-open", 16., colors.palette.text >> 8))
                .child(self.text("查阅", "Guides"))
                .child(icon("chevron-down", 14., colors.palette.muted >> 8)),
            &self.guides.trigger,
            true,
            |this, window, cx| {
                this.guides.menu_open = true;
                window.focus(&this.guides.items[0]);
                cx.notify();
            },
            cx,
        );
        div()
            .relative()
            .flex_none()
            .child(trigger)
            .when(open, |el| {
                let mut popup = div()
                    .id("guide-menu")
                    .w(px(255.))
                    .p(px(6.))
                    .flex()
                    .flex_col()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(rgba(colors.palette.line_strong))
                    .bg(rgba(colors.popup))
                    .text_color(rgba(colors.palette.text))
                    .shadow(vec![shadow(0x171824, 0.19, 7., 20.)])
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .items_center()
                            .px(px(10.))
                            .py(px(5.))
                            .child(Self::label(colors, self.text("查阅资料", "Guides")))
                            .child(self.read_only(colors)),
                    );
                for (index, (topic, symbol, hint)) in [
                    (
                        Practice,
                        "book-open",
                        self.text(
                            "派活方法、并行协作和命令",
                            "Assignment, parallel work and commands",
                        ),
                    ),
                    (
                        First,
                        "eye",
                        self.text(
                            "预览协作者每轮收到的规则",
                            "Preview each round’s instructions",
                        ),
                    ),
                ]
                .into_iter()
                .enumerate()
                {
                    if index > 0 {
                        popup =
                            popup.child(div().mx(px(10.)).h(px(1.)).bg(rgba(colors.palette.line)));
                    }
                    let row = div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .p(px(10.))
                        .rounded(px(7.))
                        .hover(move |el| el.bg(rgba(colors.palette.accent_soft)))
                        .child(icon(symbol, 19., colors.palette.accent >> 8))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight(600.))
                                        .child(self.guide_title(topic)),
                                )
                                .child(Self::label(colors, hint).whitespace_normal()),
                        );
                    popup = popup.child(Self::button(
                        ("guide-item", index),
                        row,
                        &self.guides.items[index],
                        true,
                        move |this, window, cx| this.open_guide(topic, window, cx),
                        cx,
                    ));
                }
                el.child(
                    div().absolute().right_0().top(px(38.)).child(
                        deferred(
                            anchored()
                                .anchor(Corner::TopRight)
                                .snap_to_window_with_margin(px(8.))
                                .child(popup),
                        )
                        .with_priority(101),
                    ),
                )
            })
    }

    pub(super) fn guide_menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event.keystroke.key.as_str() {
            "escape" => {
                self.close_menu(window, cx);
            }
            "up" | "down" => {
                let first = self.guides.items[0].is_focused(window);
                window.focus(&self.guides.items[usize::from(first)]);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn open_guide(&mut self, topic: Topic, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.page, Page::Guide(_)) {
            self.guides.previous = self.page;
        }
        self.guides.menu_open = false;
        self.page = Page::Guide(topic);
        self.load_guide(topic, false, cx);
        window.focus(&self.guides.back);
        cx.notify();
    }

    pub fn leave_guide(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.page, Page::Guide(_)) {
            return false;
        }
        self.page = self.guides.previous;
        self.reader = None;
        window.focus(&self.guides.trigger);
        cx.notify();
        true
    }

    fn guide_header(&self, topic: Topic, colors: Colors, cx: &mut Context<Self>) -> Div {
        let back = match self.guides.previous {
            Page::Document(DispatchDocument::Brief | DispatchDocument::Report) => {
                self.text("← 返回工作模板", "← Back to Templates")
            }
            Page::Document(_) => self.text("← 返回协作手册", "← Back to Handbook"),
            _ => self.text("← 返回执行者与模型", "← Back to Agents"),
        };
        let (next, label) = if topic.is_reference() {
            (First, self.text("查看运行约定 ↗", "View instructions ↗"))
        } else {
            (Practice, self.text("查看派活参考 ↗", "View reference ↗"))
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pr(px(36.))
                    .child(Self::button(
                        "guide-back",
                        self.action(colors, back, false),
                        &self.guides.back,
                        true,
                        |this, window, cx| {
                            this.leave_guide(window, cx);
                        },
                        cx,
                    ))
                    .child(self.read_only(colors)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(FontWeight(650.))
                            .child(self.guide_title(topic)),
                    )
                    .child(Self::button(
                        "guide-switch",
                        self.action(colors, label, false),
                        &self.guides.switch,
                        true,
                        move |this, window, cx| this.open_guide(next, window, cx),
                        cx,
                    )),
            )
            .child(Self::label(colors, self.guide_intro(topic)).whitespace_normal())
    }

    fn source_row(&self, topic: Topic, colors: Colors, cx: &mut Context<Self>) -> Div {
        let h = &self.documents[DispatchDocument::Handbook as usize];
        let summary = if self.guides.expanded {
            self.text("▾ 收起手册", "▾ Hide handbook")
        } else {
            self.text("▸ 展开手册", "▸ Show handbook")
        };
        let source = if h.saved != h.editor.read(cx).text {
            self.text(
                "引用「基本原则」已保存的版本，未包含草稿。",
                "Saved principles only. Draft changes are excluded.",
            )
        } else {
            self.text(
                "引用自「协作手册 → 基本原则」已保存的版本。",
                "From the saved Handbook → Principles.",
            )
        };
        div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .flex_none()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight(600.))
                                    .child(self.text("协作手册", "Handbook")),
                            )
                            .child(Self::button(
                                "guide-expand",
                                Self::label(colors, summary)
                                    .text_color(rgba(colors.palette.accent))
                                    .py(px(5.)),
                                &self.guides.expand,
                                true,
                                move |this, _, cx| {
                                    this.load_guide(topic, !this.guides.expanded, cx);
                                    cx.notify();
                                },
                                cx,
                            )),
                    )
                    .child(Self::button(
                        "guide-edit",
                        self.action(
                            colors,
                            self.text("编辑基本原则 ↗", "Edit principles ↗"),
                            false,
                        ),
                        &self.guides.edit,
                        true,
                        |this, window, cx| {
                            let kind = DispatchDocument::Handbook;
                            this.leave_guide(window, cx);
                            this.last_rule = kind;
                            this.page = Page::Document(kind);
                            let h = &mut this.documents[kind as usize];
                            h.preview = false;
                            h.confirming = false;
                            window.focus(&h.editor.read(cx).focus);
                        },
                        cx,
                    )),
            )
            .child(Self::label(colors, source).whitespace_normal())
            .child(
                div()
                    .mt(px(6.))
                    .text_size(px(13.))
                    .font_weight(FontWeight(600.))
                    .child(if self.guides.expanded {
                        self.text("发送原文预览", "Full preview")
                    } else {
                        self.text("码头自动追加", "Added by Matou")
                    }),
            )
    }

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

    pub(super) fn load_guide(&mut self, topic: Topic, expanded: bool, cx: &mut Context<Self>) {
        self.guides.expanded = expanded;
        let text = match topic {
            Practice | Parallel | Commands => reference_text(topic),
            First | FollowUp => preview_text(
                &foreman::common_example(
                    &self.documents[DispatchDocument::Handbook as usize].saved,
                    self.saved.ask_wait_min,
                    topic == FollowUp,
                ),
                expanded,
            )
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
            .map(|(i, &(next, zh, en))| (8 + i, self.text(zh, en), Page::Guide(next), false))
            .collect();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(10.))
            .child(self.guide_header(topic, colors, cx))
            .child(self.tab_buttons(items, colors, cx))
            .child(
                colors
                    .card()
                    .flex_1()
                    .min_h_0()
                    .when(matches!(topic, First | FollowUp), |el| {
                        el.child(self.source_row(topic, colors, cx))
                    })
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
    use super::{Topic::*, foreman, reference_text};

    #[test]
    fn collapsed_preview_omits_only_the_handbook() {
        let handbook = "自定义规则\n## 码头运行说明\n用户写的段落";
        for follow_up in [true, false] {
            let raw = foreman::common_example(handbook, 12., follow_up);
            let full = super::preview_text(&raw, true);
            let folded = super::preview_text(&raw, false);
            assert!(full.contains(handbook));
            assert!(!folded.contains("用户写的段落"));
            assert!(folded.starts_with("- 你是协作者"));
            assert!(full.ends_with(folded));
            assert_eq!(folded.contains("〈主会话记录路径〉"), follow_up);
        }
    }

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
