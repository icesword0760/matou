//! Local, read-only preview. Rows are plain text and never use the message
//! renderer (no Markdown links, remote images or conversation persistence).
use super::*;
use matou_native_runtime::protocol::{ChangeRange, ChangeReport};
use matou_native_runtime::protocol::{GitChanges, GitPatch};
use std::{collections::HashSet, rc::Rc};

pub(super) enum Preview {
    Notice(&'static str),
    Patches { tabs: [Tab; 2], active: usize },
}

pub(super) struct Tab {
    patch: Rc<GitPatch>,
    list: ListState,
    rows: Rc<Vec<(Line, SharedString)>>,
    partial: bool,
    anchors: Rc<Vec<Option<(String, usize, bool)>>>,
    line_numbers: Rc<Vec<Option<usize>>>,
    file_index_of_row: Rc<Vec<usize>>,
    files: Rc<Vec<FileMeta>>,
    max_line_no_digits: usize,
    collapsed_files: HashSet<usize>,
    visible_indices: Rc<Vec<usize>>,
}

struct FileMeta {
    name: String,
    dir: String,
    header_row: usize,
    adds: usize,
    dels: usize,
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
        let anchors = Rc::new(anchors(&rows));
        let mut line_numbers = Vec::with_capacity(rows.len());
        let mut file_index_of_row = Vec::with_capacity(rows.len());
        let mut files: Vec<FileMeta> = Vec::new();
        let mut new_line = None;
        for (i, (kind, text)) in rows.iter().enumerate() {
            if matches!(kind, Line::Path) || files.is_empty() {
                let (dir, name) = text.rsplit_once('/').unwrap_or(("", text.as_ref()));
                files.push(FileMeta {
                    name: name.into(),
                    dir: dir.into(),
                    header_row: i,
                    adds: 0,
                    dels: 0,
                });
                new_line = None;
            }
            file_index_of_row.push(files.len() - 1);
            let file = files.last_mut().unwrap();
            let number = match kind {
                Line::Path => None,
                Line::Hunk => {
                    new_line = text
                        .split_whitespace()
                        .nth(2)
                        .and_then(|v| v.strip_prefix('+'))
                        .and_then(|v| v.split(',').next())
                        .and_then(|v| v.parse::<usize>().ok());
                    None
                }
                Line::Addition => {
                    file.adds += 1;
                    let number = new_line;
                    new_line = new_line.and_then(|n| n.checked_add(1));
                    number
                }
                Line::Removal => {
                    file.dels += 1;
                    anchors[i].as_ref().map(|a| a.1)
                }
                Line::Context if !text.starts_with('\\') => {
                    let number = new_line;
                    new_line = new_line.and_then(|n| n.checked_add(1));
                    number
                }
                _ => None,
            };
            line_numbers.push(number);
        }
        let max_line_no_digits = line_numbers
            .iter()
            .flatten()
            .map(|n| n.to_string().len())
            .max()
            .unwrap_or(3);
        Self {
            list: ListState::new(rows.len(), ListAlignment::Top, px(180.)),
            visible_indices: Rc::new((0..rows.len()).collect()),
            anchors,
            line_numbers: Rc::new(line_numbers),
            file_index_of_row: Rc::new(file_index_of_row),
            files: Rc::new(files),
            max_line_no_digits,
            collapsed_files: HashSet::new(),
            rows: Rc::new(rows),
            partial: patch.partial,
            patch: Rc::new(patch),
        }
    }

    fn toggle_file(&mut self, file: usize) {
        if self.visible_indices.is_empty() || file >= self.files.len() {
            return;
        }
        let top = self.list.logical_scroll_top();
        let at_end = top.item_ix >= self.visible_indices.len();
        let original = self.visible_indices.get(top.item_ix).copied();
        if !self.collapsed_files.remove(&file) {
            self.collapsed_files.insert(file);
        }
        let visible: Vec<_> = (0..self.rows.len())
            .filter(|&i| {
                let f = self.file_index_of_row[i];
                i == self.files[f].header_row || !self.collapsed_files.contains(&f)
            })
            .collect();
        let target = if at_end {
            ListOffset {
                item_ix: visible.len(),
                offset_in_item: px(0.),
            }
        } else if let Some(original) = original {
            if let Some(item_ix) = visible.iter().position(|&i| i == original) {
                ListOffset {
                    item_ix,
                    offset_in_item: top.offset_in_item,
                }
            } else {
                let header = self.files[self.file_index_of_row[original]].header_row;
                ListOffset {
                    item_ix: visible.iter().position(|&i| i == header).unwrap_or(0),
                    offset_in_item: px(0.),
                }
            }
        } else {
            ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            }
        };
        self.list.reset(visible.len());
        self.visible_indices = Rc::new(visible);
        self.list.scroll_to(target);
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
            ComposerRequest::ViewDiff {
                key: key.clone(),
                request_id,
            },
        ) {
            self.open_drawer(DrawerKind::GitDiff, request_id, key.version.clone(), cx);
            self.composer.diff_key = Some(key);
        }
        cx.notify();
    }

    fn review_read(&mut self, range: ChangeRange, target: Option<Note>, cx: &mut Context<Self>) {
        let Some(scope) = self.composer.catalog.as_ref().map(|c| c.scope) else {
            return;
        };
        if self.composer.review.waiting.is_some()
            || self
                .drawer_token()
                .is_none_or(|t| t.kind != DrawerKind::GitDiff)
        {
            return;
        }
        let request_id = events::sequence();
        if self.composer.dispatch(
            self.strip_locale,
            ComposerRequest::ReadChange {
                scope,
                request_id,
                range: range.clone(),
            },
        ) {
            let source = self
                .composer
                .review
                .range
                .as_ref()
                .map_or_else(|| format!("{range:?}"), |report| report.version.clone());
            self.drawer_next(request_id, source);
            self.composer.review.expected = Some(range);
            self.composer.review.waiting = Some(request_id);
            self.composer.review.note = target;
            self.composer.review.error = None;
        } else {
            self.composer.review.error = Some(
                self.strip_locale
                    .text("读取失败，请重试。", "Read failed. Try again."),
            );
        }
        cx.notify();
    }

    pub(super) fn review_result(
        &mut self,
        scope: u64,
        id: u64,
        result: Option<ChangeReport>,
        cx: &mut Context<Self>,
    ) {
        if self
            .composer
            .catalog
            .as_ref()
            .is_none_or(|c| c.scope != scope)
            || self.composer.review.waiting != Some(id)
            || !self.drawer_request(DrawerKind::GitDiff, id)
        {
            return;
        }
        let l = self.strip_locale;
        self.composer.review.waiting = None;
        let Some(mut report) = result else {
            self.composer.review.expected = None;
            self.composer.review.note = None;
            self.composer.review.error = Some(l.text(
                "无法读取该范围，请刷新后重试。",
                "Range unavailable. Refresh and retry.",
            ));
            cx.notify();
            return;
        };
        if self.composer.review.expected.take().as_ref() != Some(&report.range) {
            self.composer.review.note = None;
            return;
        }
        if let Some(note) = self.composer.review.note.take() {
            if report.patch.as_ref() != Some(&note.patch) || self.input.composing(cx) {
                self.composer.review.error = Some(l.text(
                    "内容已变化，请刷新后重新选行。",
                    "Changes updated. Refresh before adding a comment.",
                ));
            } else {
                self.dismiss_drawer(cx);
                self.focus_main_after_drawer();
                let old = if note.removed {
                    l.text("原行", "before")
                } else {
                    l.text("行", "line")
                };
                let label = range_label(&report.range, l);
                let reference = format!(
                    "{} · {} {} {} · {}\n> {}\n",
                    note.path, old, note.number, label, report.version, note.text
                );
                self.input.draft.update(cx, |editor, cx| {
                    if editor.text.trim() == "/diff" {
                        editor.replace_document(&reference, cx);
                        editor.restore_composer_caret(reference.len());
                    } else {
                        editor.append_conversation_text(&reference, cx);
                    }
                });
                self.composer.feedback = Some(
                    if report.stale {
                        l.text(
                            "当前文件已变化，已引用当时的版本。",
                            "File changed. Quoting the earlier version.",
                        )
                    } else {
                        l.text(
                            "已引用所选行，请在草稿中写下意见。",
                            "Line added. Write your comment in the draft.",
                        )
                    }
                    .into(),
                );
            }
        } else if report.range == ChangeRange::Workspace {
            self.composer.review.choices = Some(report);
        } else {
            if self.composer.review.range.is_none()
                && matches!(self.composer.diff, Some(Preview::Patches { .. }))
            {
                self.composer.workspace_diff_cache = self.composer.diff.take();
            }
            let patch = report.patch.take().unwrap_or(GitPatch {
                text: String::new(),
                partial: false,
            });
            self.composer.diff = Some(Preview::Patches {
                tabs: [
                    Tab::new(patch),
                    Tab::new(GitPatch {
                        text: String::new(),
                        partial: false,
                    }),
                ],
                active: 0,
            });
            self.composer.review.choices = None;
            self.composer.review.range = Some(report);
        }
        cx.notify();
    }

    pub(super) fn diff_key(
        &mut self,
        e: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.composer.review.choices.is_some() {
            return false;
        }
        let key = e.keystroke.key.as_str();
        if !matches!(
            key,
            "tab"
                | "left"
                | "right"
                | "enter"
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
        if let Some(Preview::Patches { tabs, active }) = &mut self.composer.diff {
            let tab = &tabs[*active];
            let page = (tab.list.viewport_bounds().size.height - px(18.)).max(px(18.));
            match key {
                "left" | "right" | "tab" if !e.is_held && self.composer.review.range.is_none() => {
                    *active = 1 - *active;
                    self.composer.review = Review::default();
                }
                "up" => tab.list.scroll_by(px(-18.)),
                "down" => tab.list.scroll_by(px(18.)),
                "pageup" => tab.list.scroll_by(-page),
                "pagedown" => tab.list.scroll_by(page),
                "home" if !tab.visible_indices.is_empty() => tab.list.scroll_to_reveal_item(0),
                // The rows beyond the measured viewport have no height yet.
                // Pin the end by index, including a wrapped final line.
                "end" => tab.list.scroll_to(ListOffset {
                    item_ix: tab.visible_indices.len(),
                    offset_in_item: px(0.),
                }),
                _ => {}
            }
        }
        cx.notify();
        true
    }

    pub(super) fn exit_diff_transient(&mut self, cx: &mut Context<Self>) -> bool {
        if self.composer.review.choices.is_some() {
            self.cancel_diff_review(cx);
        } else if self.composer.review.note.is_some() {
            // Escape during quote verification stays on the patch being read.
            self.revoke_diff_read();
            cx.notify();
        } else {
            return false;
        }
        true
    }

    fn revoke_diff_read(&mut self) {
        self.drawer_next(events::sequence(), String::new());
        self.composer.review.choices = None;
        self.composer.review.waiting = None;
        self.composer.review.expected = None;
        self.composer.review.note = None;
        self.composer.review.error = None;
    }

    pub(super) fn cancel_diff_review(&mut self, cx: &mut Context<Self>) {
        let from_choices = self.composer.review.choices.is_some();
        self.revoke_diff_read();
        if !from_choices {
            self.composer.review.range = None;
        }
        if self.composer.review.range.is_none()
            && !(from_choices && matches!(self.composer.diff, Some(Preview::Patches { .. })))
        {
            self.restore_workspace_diff(cx);
        }
        cx.notify();
    }

    pub(super) fn restore_workspace_diff(&mut self, cx: &mut Context<Self>) {
        if let Some(cached) = self.composer.workspace_diff_cache.take() {
            self.composer.diff = Some(cached);
        } else {
            self.composer.diff = None;
            let key = self
                .composer
                .diff_key
                .clone()
                .filter(|key| self.composer.lookup(key).is_some());
            let dispatched = key.is_some_and(|key| {
                let request_id = events::sequence();
                self.drawer_next(request_id, key.version.clone());
                self.composer.dispatch(
                    self.strip_locale,
                    ComposerRequest::ViewDiff { key, request_id },
                )
            });
            if !dispatched {
                self.composer.diff = Some(Preview::Notice(self.strip_locale.text(
                    "无法发起工作区差异读取，请重试",
                    "Cannot read working tree changes. Retry.",
                )));
            }
        }
        cx.notify();
    }

    pub(super) fn diff_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let l = self.strip_locale;
        let p = crate::right_drawer::DrawerPalette::for_skin(&self.skin);
        let mut bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .px(px(12.))
            .h(px(40.))
            .border_b_1()
            .border_color(rgba(p.border))
            .text_size(px(11.5));
        let notice = |message: &'static str| {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .px(px(16.))
                .text_color(rgba(p.secondary))
                .text_size(px(12.))
                .child(message)
                .into_any_element()
        };
        let detail = self.composer.review.range.as_ref();
        let choices = self.composer.review.choices.is_some();
        let caption = if self.composer.review.waiting.is_some() {
            l.text("正在核对版本…", "Checking revision…")
        } else if let Some(error) = self.composer.review.error {
            error
        } else {
            l.text("点击改动行加入草稿", "Click a changed line to comment")
        };
        let body = if let Some(choices) = &self.composer.review.choices {
            bar = bar
                .child(
                    div()
                        .id("diff-range-back")
                        .debug_selector(|| "diff-range-back".into())
                        .cursor_pointer()
                        .px(px(6.))
                        .py(px(4.))
                        .rounded(px(6.))
                        .hover(|d| d.bg(rgba(p.muted_bg)))
                        .child(l.text("‹ 返回", "‹ Back"))
                        .on_click(cx.listener(|v, _, _, cx| v.cancel_diff_review(cx))),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(l.text("选择差异范围", "Compare")),
                );
            self.review_choices(choices, cx).into_any_element()
        } else if let Some(Preview::Patches { tabs, active }) = &self.composer.diff {
            if let Some(source) = detail {
                bar = bar
                    .child(
                        div()
                            .id("diff-scope-reset")
                            .debug_selector(|| "diff-scope-reset".into())
                            .cursor_pointer()
                            .rounded(px(6.))
                            .px(px(5.))
                            .py(px(4.))
                            .hover(|d| d.bg(rgba(p.muted_bg)))
                            .child(l.text("‹ 返回工作区", "‹ Working tree"))
                            .on_click(cx.listener(|v, _, _, cx| v.cancel_diff_review(cx))),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .rounded(px(6.))
                            .px(px(6.))
                            .py(px(3.))
                            .bg(rgba(p.accent_soft))
                            .text_color(rgba(p.accent))
                            .child(range_label(&source.range, l)),
                    );
            } else {
                bar = bar.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.))
                        .p(px(2.))
                        .rounded(px(8.))
                        .bg(rgba(p.muted_bg))
                        .children(
                            [l.text("未暂存", "Unstaged"), l.text("已暂存", "Staged")]
                                .into_iter()
                                .enumerate()
                                .map(|(i, label)| {
                                    div()
                                        .id(("git-tab", i))
                                        .debug_selector(move || format!("git-tab-{i}"))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .h(px(24.))
                                        .px(px(9.))
                                        .rounded(px(6.))
                                        .text_color(rgba(if *active == i {
                                            p.text
                                        } else {
                                            p.secondary
                                        }))
                                        .when(*active == i, |d| {
                                            d.bg(rgba(p.accent_soft))
                                                .font_weight(FontWeight::SEMIBOLD)
                                        })
                                        .child(label)
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            if let Some(Preview::Patches { active, .. }) =
                                                &mut v.composer.diff
                                            {
                                                if *active != i {
                                                    *active = i;
                                                    v.composer.review = Review::default();
                                                    cx.notify();
                                                }
                                            }
                                        }))
                                }),
                        ),
                );
            }
            let tab = &tabs[*active];
            if tab.rows.is_empty() {
                notice(if detail.is_some() {
                    l.text("所选范围没有改动", "No changes here")
                } else if *active == 0 {
                    l.text("没有未暂存的改动", "No unstaged changes.")
                } else {
                    l.text("没有已暂存的改动", "No staged changes.")
                })
            } else {
                let rows = tab.rows.clone();
                let anchors = tab.anchors.clone();
                let numbers = tab.line_numbers.clone();
                let visible = tab.visible_indices.clone();
                let file_index = tab.file_index_of_row.clone();
                let files = tab.files.clone();
                let collapsed = tab.collapsed_files.clone();
                let patch = tab.patch.clone();
                let active = *active;
                let gutter = (tab.max_line_no_digits.max(3) as f32 * 7.2 + 12.).max(34.);
                let range = detail.map(|r| r.range.clone()).unwrap_or(if active == 0 {
                    ChangeRange::Unstaged
                } else {
                    ChangeRange::Staged
                });
                let handle = cx.weak_entity();
                list(tab.list.clone(), move |vis, _, _| {
                    let Some(&i) = visible.get(vis) else {
                        return div().into_any_element();
                    };
                    let (kind, text) = &rows[i];
                    let f = file_index[i];
                    let file = &files[f];
                    if matches!(kind, Line::Path) {
                        let handle = handle.clone();
                        return div()
                            .px(px(10.))
                            .pt(px(10.))
                            .child(
                                div()
                                    .id(("diff-file", i))
                                    .debug_selector(move || format!("diff-file-{f}"))
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .h(px(34.))
                                    .px(px(10.))
                                    .rounded_t(px(9.))
                                    .when(collapsed.contains(&f), |d| d.rounded_b(px(9.)))
                                    .border_1()
                                    .border_color(rgba(p.border))
                                    .bg(rgba(p.muted_bg))
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .text_color(rgba(p.secondary))
                                    .child(if collapsed.contains(&f) { "›" } else { "⌄" })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgba(p.text))
                                                    .child(file.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .max_w(px(110.))
                                                    .truncate()
                                                    .child(file.dir.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_color(rgba(p.added_text))
                                            .child(format!("+{}", file.adds)),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_color(rgba(p.removed_text))
                                            .child(format!("−{}", file.dels)),
                                    )
                                    .on_click(move |_, _, cx| {
                                        let _ = handle.update(cx, |v, cx| {
                                            if let Some(Preview::Patches { tabs, active: a }) =
                                                &mut v.composer.diff
                                            {
                                                if *a == active {
                                                    tabs[active].toggle_file(f);
                                                    cx.notify();
                                                }
                                            }
                                        });
                                    }),
                            )
                            .into_any_element();
                    }
                    let (bg, fg, strip) = match kind {
                        Line::Addition => (p.added_bg, p.added_text, p.added_bar),
                        Line::Removal => (p.removed_bg, p.removed_text, p.removed_bar),
                        _ => (0, p.secondary, 0),
                    };
                    let (symbol, body) = match kind {
                        Line::Addition => ("+", text.strip_prefix('+').unwrap_or(text.as_ref())),
                        Line::Removal => ("−", text.strip_prefix('-').unwrap_or(text.as_ref())),
                        Line::Context => ("", text.strip_prefix(' ').unwrap_or(text.as_ref())),
                        _ => ("", text.as_ref()),
                    };
                    let last = rows.get(i + 1).is_none_or(|(k, _)| matches!(k, Line::Path));
                    let row = div()
                        .flex()
                        .flex_none()
                        .w_full()
                        .min_h(px(22.))
                        .border_l_2()
                        .border_color(rgba(strip))
                        .bg(rgba(bg))
                        .text_color(rgba(fg))
                        .text_size(px(11.5))
                        .line_height(px(22.))
                        .font_family(if cfg!(windows) { "Consolas" } else { "Menlo" })
                        .when(last, |d| d.rounded_b(px(9.)).pb(px(4.)))
                        .child(
                            div()
                                .flex_none()
                                .w(px(gutter))
                                .pr(px(7.))
                                .text_right()
                                .text_color(rgba(p.secondary))
                                .child(numbers[i].map(|n| n.to_string()).unwrap_or_default()),
                        )
                        .child(div().flex_none().w(px(14.)).child(symbol))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .pr(px(7.))
                                .whitespace_normal()
                                .child(body.to_owned()),
                        );
                    let row = if !patch.partial
                        && let Some((path, number, removed)) = &anchors[i]
                    {
                        let note = Note {
                            patch: patch.clone(),
                            path: path.clone(),
                            number: *number,
                            removed: *removed,
                            text: text.to_string(),
                        };
                        let handle = handle.clone();
                        let range = range.clone();
                        row.id(("comment-line", i))
                            .debug_selector(move || format!("comment-line-{i}"))
                            .cursor_pointer()
                            .hover(|r| r.bg(rgba(p.accent_soft)))
                            .on_click(move |_, _, cx| {
                                let _ = handle.update(cx, |v, cx| {
                                    v.review_read(range.clone(), Some(note.clone()), cx)
                                });
                            })
                            .into_any_element()
                    } else {
                        row.into_any_element()
                    };
                    div()
                        .px(px(10.))
                        .child(
                            div()
                                .border_x_1()
                                .border_color(rgba(p.border))
                                .when(last, |d| d.border_b_1().rounded_b(px(9.)))
                                .child(row),
                        )
                        .into_any_element()
                })
                .flex_1()
                .min_h_0()
                .w_full()
                .into_any_element()
            }
        } else {
            notice(match self.composer.diff.as_ref() {
                Some(Preview::Notice(message)) => message,
                _ => l.text("正在读取本地改动…", "Reading local changes…"),
            })
        };
        bar = bar.child(div().flex_1());
        if !choices && self.composer.diff.is_some() {
            bar = bar.child(
                div()
                    .id("diff-range")
                    .debug_selector(|| "diff-range".into())
                    .cursor_pointer()
                    .flex_none()
                    .h(px(26.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgba(p.border))
                    .text_color(rgba(p.secondary))
                    .hover(|d| d.bg(rgba(p.muted_bg)))
                    .child(l.text("范围 ▾", "Range ▾"))
                    .on_click(
                        cx.listener(|v, _, _, cx| v.review_read(ChangeRange::Workspace, None, cx)),
                    ),
            );
        }
        let partial = matches!(&self.composer.diff,Some(Preview::Patches{tabs,active}) if tabs[*active].partial);
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .text_color(rgba(p.text))
            .child(bar)
            .when(detail.is_some_and(|r| r.stale) && !choices, |d| {
                d.child(
                    div()
                        .flex_none()
                        .px(px(12.))
                        .py(px(6.))
                        .bg(rgba(p.warning_bg))
                        .text_color(rgba(p.warning_text))
                        .text_size(px(11.))
                        .child(l.text(
                            "文件已变化 · 只引用此版本",
                            "File changed · Historical version",
                        )),
                )
            })
            .child(body)
            .when(
                matches!(self.composer.diff, Some(Preview::Notice(_))) && !choices,
                |d| {
                    d.child(
                        div()
                            .id("diff-retry")
                            .debug_selector(|| "diff-retry".into())
                            .cursor_pointer()
                            .px(px(12.))
                            .py(px(6.))
                            .text_color(rgba(p.accent))
                            .text_size(px(12.))
                            .child(l.text("重试", "Retry"))
                            .on_click(cx.listener(|v, _, _, cx| v.restore_workspace_diff(cx))),
                    )
                },
            )
            .child(
                div()
                    .flex_none()
                    .h(px(28.))
                    .border_t_1()
                    .border_color(rgba(p.border))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .text_size(px(11.))
                    .text_color(rgba(p.secondary))
                    .truncate()
                    .child(if partial {
                        l.text(
                            "仅显示部分改动 · 已截断，只读",
                            "Partial preview · Truncated, read only",
                        )
                    } else {
                        caption
                    }),
            )
            .into_any_element()
    }
}

#[derive(Default)]
pub(super) struct Review {
    expected: Option<ChangeRange>,
    pub(super) choices: Option<ChangeReport>,
    range: Option<ChangeReport>,
    waiting: Option<u64>,
    note: Option<Note>,
    error: Option<&'static str>,
}

#[derive(Clone)]
struct Note {
    patch: Rc<GitPatch>,
    path: String,
    number: usize,
    removed: bool,
    text: String,
}

fn range_label(range: &ChangeRange, l: InterfaceLocale) -> &'static str {
    match range {
        ChangeRange::Workspace => l.text("工作区", "Working tree"),
        ChangeRange::Unstaged => l.text("未暂存", "Unstaged"),
        ChangeRange::Staged => l.text("已暂存", "Staged"),
        ChangeRange::Branch => l.text("当前分支", "Branch"),
        ChangeRange::Commit(_) => l.text("提交", "Commit"),
        ChangeRange::Turn(_) => l.text("会话轮次", "Turn"),
    }
}

impl ConversationView {
    fn review_choices(&self, choices: &ChangeReport, cx: &mut Context<Self>) -> Stateful<Div> {
        let l = self.strip_locale;
        let p = crate::right_drawer::DrawerPalette::for_skin(&self.skin);
        let mut ranges = vec![
            (
                ChangeRange::Unstaged,
                l.text("工作目录", "Working tree").into(),
            ),
            (ChangeRange::Staged, l.text("暂存区", "Index").into()),
        ];
        if let Some(base) = &choices.base {
            ranges.push((ChangeRange::Branch, format!("{} → HEAD", base)));
        }
        for (i, id) in choices.turns.iter().enumerate() {
            let name =
                self.timeline
                    .items()
                    .iter()
                    .find_map(|row| match &row.kind {
                        crate::conversation_view::TimelineKind::UserText {
                            text, turn_id, ..
                        } if turn_id == id => Some(text.lines().next().unwrap_or_default()),
                        _ => None,
                    })
                    .unwrap_or_default();
            ranges.push((
                ChangeRange::Turn(id.clone()),
                format!(
                    "{} · {}",
                    choices.turns.len() - i,
                    name.chars().take(72).collect::<String>()
                ),
            ));
        }
        for (oid, label) in &choices.commits {
            ranges.push((
                ChangeRange::Commit(oid.clone()),
                format!("{}  {label}", oid.chars().take(9).collect::<String>()),
            ));
        }
        div()
            .id("review-choices")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(10.))
            .py(px(8.))
            .children(ranges.into_iter().enumerate().map(|(i, (range, name))| {
                let section = if i == 0 { Some(l.text("工作区", "Working tree")) }
                    else if matches!(range, ChangeRange::Branch) { Some(l.text("分支", "Branch")) }
                    else if matches!(&range, ChangeRange::Turn(id) if choices.turns.first() == Some(id)) { Some(l.text("会话轮次", "Conversation turns")) }
                    else if matches!(&range, ChangeRange::Commit(id) if choices.commits.first().is_some_and(|(oid,_)|oid == id)) { Some(l.text("提交历史", "Commit history")) }
                    else { None };
                let row = div()
                    .id(("range-row", i))
                    .debug_selector(move || format!("range-row-{i}"))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .px(px(6.))
                    .py(px(7.))
                    .text_size(px(12.))
                    .rounded(px(7.))
                    .hover(|r| r.bg(rgba(p.muted_bg)))
                    .child(div().flex_none().child(range_label(&range, l)))
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_color(rgba(p.secondary))
                            .child(name),
                    )
                    .on_click(
                        cx.listener(move |v, _, _, cx| v.review_read(range.clone(), None, cx)),
                    );
                div().when_some(section, |d, title| d.child(
                    div().pt(px(10.)).pb(px(5.)).px(px(6.)).text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD).text_color(rgba(p.secondary)).child(title)
                )).child(row)
            }))
            .when(choices.turns.is_empty(), |r| {
                r.child(
                    div()
                        .px(px(6.))
                        .py(px(8.))
                        .text_size(px(11.))
                        .text_color(rgba(p.secondary))
                        .child(l.text(
                            "本卡没有已核实的独立工作树快照。",
                            "No verified worktree checkpoints for this card.",
                        )),
                )
            })
    }
}

fn anchors(rows: &[(Line, SharedString)]) -> Vec<Option<(String, usize, bool)>> {
    let mut path = None;
    let mut line = None;
    rows.iter()
        .map(|(kind, text)| match kind {
            Line::Path => {
                path = Some(text.to_string());
                line = None;
                None
            }
            Line::Hunk => {
                let start = |part: &str, sign: char| {
                    part.strip_prefix(sign)?
                        .split(',')
                        .next()?
                        .parse::<usize>()
                        .ok()
                };
                line = None;
                let mut parts = text.strip_prefix("@@ ")?.split_whitespace();
                let old = start(parts.next()?, '-')?;
                let new = start(parts.next()?, '+')?;
                line = Some((old, new));
                None
            }
            kind => {
                let (old, new) = line.as_mut()?;
                let result = match kind {
                    Line::Addition => Some((path.clone()?, *new, false)),
                    Line::Removal => Some((path.clone()?, *old, true)),
                    _ => None,
                };
                if !text.starts_with('\\') {
                    if !matches!(kind, Line::Addition) {
                        *old = old.checked_add(1)?;
                    }
                    if !matches!(kind, Line::Removal) {
                        *new = new.checked_add(1)?;
                    }
                }
                result
            }
        })
        .collect()
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn anchors_use_original_line_for_deletes_and_new_line_for_additions() {
    let tab=Tab::new(GitPatch{text:"diff --git a/a.rs b/a.rs\n@@ -3,3 +7,4 @@\n hi\n-old\n+first\n+second\n end\n@@ -16 +21 @@\n-x\n+y\n".into(),partial:false});
    let links = anchors(&tab.rows);
    assert_eq!(links[3], Some(("a.rs".to_string(), 4, true)));
    assert_eq!(links[4], Some(("a.rs".to_string(), 8, false)));
    assert_eq!(links[5], Some(("a.rs".to_string(), 9, false)));
    assert_eq!(links[8], Some(("a.rs".to_string(), 16, true)));
    assert_eq!(links[9], Some(("a.rs".to_string(), 21, false)));
}

#[cfg(test)]
mod collapse_tests {
    use super::*;
    fn patch() -> GitPatch {
        GitPatch { text: "diff --git a/a.rs b/a.rs\n@@ -3,2 +7,2 @@\n-old\n+new\n context\ndiff --git a/dir/b.rs b/dir/b.rs\n@@ -90000 +100000 @@\n-x\n+y\n".into(), partial: false }
    }
    #[::core::prelude::v1::test]
    fn collapsed_files_keep_original_quote_indices_and_large_gutter() {
        let mut tab = Tab::new(patch());
        tab.toggle_file(0);
        assert_eq!(*tab.visible_indices, vec![0, 5, 6, 7, 8]);
        assert_eq!(tab.anchors[8], Some(("dir/b.rs".into(), 100000, false)));
        assert_eq!(tab.rows[8].1.as_ref(), "+y");
        assert_eq!(tab.line_numbers[4], Some(8));
        assert_eq!(tab.max_line_no_digits, 6);
    }
    #[::core::prelude::v1::test]
    fn collapsing_wrapped_top_resets_offset_to_header() {
        let mut tab = Tab::new(patch());
        tab.list.scroll_to(ListOffset {
            item_ix: 3,
            offset_in_item: px(60.),
        });
        tab.toggle_file(0);
        let top = tab.list.logical_scroll_top();
        assert_eq!(top.item_ix, 0);
        assert_eq!(top.offset_in_item, px(0.));
    }
    #[::core::prelude::v1::test]
    fn collapse_after_end_preserves_sentinel_and_all_headers() {
        let mut tab = Tab::new(patch());
        tab.list.scroll_to(ListOffset {
            item_ix: tab.visible_indices.len(),
            offset_in_item: px(0.),
        });
        tab.toggle_file(0);
        assert_eq!(
            tab.list.logical_scroll_top().item_ix,
            tab.visible_indices.len()
        );
        tab.toggle_file(1);
        assert_eq!(*tab.visible_indices, vec![0, 5]);
        assert!(!tab.rows.is_empty());
    }
}
