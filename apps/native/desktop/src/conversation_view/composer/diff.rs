//! Local, read-only preview. Rows are plain text and never use the message
//! renderer (no Markdown links, remote images or conversation persistence).
use super::*;
use crate::conversation_style::ConversationStyle;
use matou_native_runtime::protocol::{GitChanges, GitPatch};
use std::rc::Rc;

pub(super) enum Preview {
    Notice(&'static str),
    Patches { tabs: [Tab; 2], active: usize },
}

pub(super) struct Tab {
    list: ListState,
    rows: Rc<Vec<(Line, SharedString)>>,
    partial: bool,
}

#[derive(Clone, Copy)]
enum Line {
    Path,
    Hunk,
    Addition,
    Removal,
    Context,
}

impl Tab {
    fn new(patch: GitPatch) -> Self {
        let mut in_hunk = false;
        let mut rows = Vec::new();
        for line in patch.text.lines() {
            let (kind, body) = if let Some(paths) = line.strip_prefix("diff --git ") {
                in_hunk = false;
                let path = paths
                    .strip_prefix("a/")
                    .and_then(|s| s.split_once(" b/"))
                    .filter(|(a, b)| a == b)
                    .map_or(paths, |(path, _)| path);
                (Line::Path, path)
            } else if line.starts_with("@@") {
                in_hunk = true;
                (Line::Hunk, line)
            } else if !in_hunk
                && ["index ", "--- ", "+++ "]
                    .iter()
                    .any(|p| line.starts_with(p))
            {
                continue;
            } else if in_hunk && line.starts_with('+') {
                (Line::Addition, line)
            } else if in_hunk && line.starts_with('-') {
                (Line::Removal, line)
            } else {
                (Line::Context, line)
            };
            rows.push((kind, SharedString::from(body.to_owned())));
        }
        Self {
            list: ListState::new(rows.len(), ListAlignment::Top, px(180.)),
            rows: Rc::new(rows),
            partial: patch.partial,
        }
    }
}

impl Preview {
    pub(super) fn new(changes: GitChanges, locale: InterfaceLocale) -> Self {
        Self::Notice(match changes {
            GitChanges::Patch { unstaged, staged } => {
                if !unstaged.text.is_empty() || !staged.text.is_empty() {
                    return Self::Patches {
                        active: usize::from(unstaged.text.is_empty()),
                        tabs: [Tab::new(unstaged), Tab::new(staged)],
                    };
                }
                locale.text(
                    "本目录没有已跟踪文件的改动",
                    "No changes to tracked files here.",
                )
            }
            GitChanges::NotRepository => {
                locale.text("当前目录不在 Git 工作区内", "Not in a Git working tree.")
            }
            GitChanges::MissingGit => {
                locale.text("找不到 Git，请先安装 Git", "Git is not installed.")
            }
            GitChanges::TimedOut => locale.text(
                "读取超时，请稍后重试",
                "Reading changes timed out. Try again.",
            ),
            GitChanges::Unavailable => locale.text(
                "无法读取差异，请检查工作区后重试",
                "Cannot read changes. Check the working tree and try again.",
            ),
        })
    }
}

impl ConversationView {
    pub(super) fn open_diff(&mut self, key: Key, cx: &mut Context<Self>) {
        self.composer.close();
        if !self
            .composer
            .lookup(&key)
            .is_some_and(|entry| entry.kind == Kind::Diff)
        {
            return;
        }
        let request_id = events::sequence();
        if self.composer.dispatch(
            self.strip_locale,
            ComposerRequest::ViewDiff { key, request_id },
        ) {
            self.composer.menu = Some(Menu::Diff(request_id));
        }
        cx.notify();
    }

    pub(super) fn diff_key(
        &mut self,
        e: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = e.keystroke.key.as_str();
        if !matches!(
            key,
            "tab"
                | "left"
                | "right"
                | "enter"
                | "escape"
                | "up"
                | "down"
                | "pageup"
                | "pagedown"
                | "home"
                | "end"
        ) {
            return false;
        }
        w.prevent_default();
        cx.stop_propagation();
        if key == "escape" {
            self.composer.close();
            w.focus(&self.input.focus);
        } else if let Some(Preview::Patches { tabs, active }) = &mut self.composer.diff {
            let tab = &tabs[*active];
            let page = (tab.list.viewport_bounds().size.height - px(18.)).max(px(18.));
            match key {
                "left" | "right" | "tab" if !e.is_held => *active = 1 - *active,
                "up" => tab.list.scroll_by(px(-18.)),
                "down" => tab.list.scroll_by(px(18.)),
                "pageup" => tab.list.scroll_by(-page),
                "pagedown" => tab.list.scroll_by(page),
                "home" if !tab.rows.is_empty() => tab.list.scroll_to_reveal_item(0),
                // The rows beyond the measured viewport have no height yet.
                // Pin the end by index, including a wrapped final line.
                "end" => tab.list.scroll_to(ListOffset {
                    item_ix: tab.rows.len(),
                    offset_in_item: px(0.),
                }),
                _ => {}
            }
        }
        cx.notify();
        true
    }

    pub(super) fn diff_panel(
        &self,
        position: Placement,
        frame: Div,
        border: Div,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = self.strip_locale;
        let st = ConversationStyle::resolve(&self.skin);
        let colors = self.colors();
        let height = match position {
            Placement::Popup(h) => h,
            _ => (f32::from(self.list.viewport_bounds().size.height) + 92.).max(96.),
        };
        let mut bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(3.))
            .px(px(6.))
            .h(px(36.));
        let mut caption = locale.text(
            "本目录已跟踪文件 · 不含子模块",
            "Tracked files here · No submodules",
        );
        let notice = |s: &'static str| {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .px(px(10.))
                .text_color(rgba(st.secondary))
                .text_size(px(12.))
                .child(s)
                .into_any_element()
        };
        let body = if let Some(Preview::Patches { tabs, active }) = &self.composer.diff {
            for (i, label) in [
                locale.text("未暂存", "Unstaged"),
                locale.text("已暂存", "Staged"),
            ]
            .into_iter()
            .enumerate()
            {
                bar = bar.child(
                    div()
                        .id(("git-tab", i))
                        .debug_selector(move || format!("git-tab-{i}"))
                        .cursor_pointer()
                        .rounded(px(7.))
                        .py(px(4.))
                        .px(px(8.))
                        .text_size(px(12.))
                        .when(*active == i, |b| {
                            b.bg(rgba(colors.selected_bg))
                                .text_color(rgba(colors.selected_text))
                        })
                        .when(*active != i, |b| {
                            b.text_color(rgba(st.secondary))
                                .hover(|b| b.bg(rgba(st.hover)))
                        })
                        .child(label)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(Preview::Patches { active, .. }) = &mut v.composer.diff {
                                *active = i;
                                cx.notify();
                            }
                        })),
                );
            }
            let tab = &tabs[*active];
            if tab.partial {
                caption = locale.text("仅显示部分改动 · 已截断", "Partial preview · Truncated");
            }
            if tab.rows.is_empty() {
                notice(if *active == 0 {
                    locale.text("没有未暂存的改动", "No unstaged changes.")
                } else {
                    locale.text("没有已暂存的改动", "No staged changes.")
                })
            } else {
                let rows = tab.rows.clone();
                list(tab.list.clone(), move |i, _, _| {
                    let (kind, text) = &rows[i];
                    let row = div()
                        .w_full()
                        .px(px(9.))
                        .min_h(px(18.))
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .font_family(if cfg!(windows) { "Consolas" } else { "Menlo" })
                        .whitespace_normal();
                    let row = match kind {
                        Line::Path => row
                            .py(px(5.))
                            .bg(rgba(st.code_bg))
                            .font_weight(FontWeight::SEMIBOLD),
                        Line::Hunk => row.py(px(2.)).text_color(rgba(st.secondary)),
                        Line::Addition => row.bg(rgba((colors.success & 0xffffff00) | 0x22)),
                        Line::Removal => row.bg(rgba((colors.danger & 0xffffff00) | 0x22)),
                        Line::Context => row,
                    };
                    row.child(text.clone()).into_any_element()
                })
                .flex_1()
                .min_h_0()
                .w_full()
                .into_any_element()
            }
        } else {
            bar = bar.child(
                div()
                    .pl(px(6.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(locale.text("Git 差异", "Git diff")),
            );
            notice(match self.composer.diff.as_ref() {
                Some(Preview::Notice(message)) => message,
                _ => locale.text("正在读取本地改动…", "Reading local changes…"),
            })
        };
        bar = bar.child(div().flex_1()).child(
            div()
                .id("git-back")
                .debug_selector(|| "git-back".into())
                .cursor_pointer()
                .px(px(6.))
                .py(px(4.))
                .rounded(px(6.))
                .text_color(rgba(st.secondary))
                .text_size(px(12.))
                .hover(|b| b.bg(rgba(st.hover)))
                .child(locale.text("关闭", "Close"))
                .on_click(cx.listener(|v, _, w, cx| {
                    v.composer.close();
                    w.focus(&v.input.focus);
                    cx.notify();
                })),
        );
        let height = if matches!(self.composer.diff, Some(Preview::Patches { .. })) {
            height
        } else {
            height.min(136.)
        };
        frame
            .child(
                border
                    .h(px(height))
                    .overflow_hidden()
                    .child(bar)
                    .child(body)
                    .child(
                        div()
                            .flex_none()
                            .border_t_1()
                            .border_color(rgba(st.border_l1))
                            .px(px(10.))
                            .line_height(px(24.))
                            .text_size(px(11.))
                            .text_color(rgba(st.secondary))
                            .truncate()
                            .child(caption),
                    ),
            )
            .into_any_element()
    }
}
