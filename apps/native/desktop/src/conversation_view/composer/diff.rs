//! Local, read-only preview. Rows are plain text and never use the message
//! renderer (no Markdown links, remote images or conversation persistence).
use super::*;
use crate::conversation_style::ConversationStyle;
use matou_native_runtime::protocol::{GitChanges, GitPatch};
use matou_native_runtime::protocol::{ChangeRange,ChangeReport};
use std::rc::Rc;

pub(super) enum Preview {
    Notice(&'static str),
    Patches { tabs: [Tab; 2], active: usize },
}

pub(super) struct Tab {
    patch: Rc<GitPatch>,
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
            patch: Rc::new(patch),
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

    fn review_read(&mut self,range:ChangeRange,target:Option<Note>,cx:&mut Context<Self>){
        let Some(scope)=self.composer.catalog.as_ref().map(|c|c.scope) else{return};
        if self.composer.review.waiting.is_some(){return;}
        let request_id=events::sequence();
        if self.composer.dispatch(self.strip_locale,ComposerRequest::ReadChange{scope,request_id,range}) {
            self.composer.review.waiting=Some(request_id);
            self.composer.review.note=target;
            self.composer.review.error=None;
        }
        cx.notify();
    }

    pub(super) fn review_result(&mut self,scope:u64,id:u64,result:Option<ChangeReport>,cx:&mut Context<Self>){
        if self.composer.catalog.as_ref().is_none_or(|c|c.scope!=scope)
            || self.composer.review.waiting!=Some(id) || !matches!(self.composer.menu,Some(Menu::Diff(_))) {return;}
        let l=self.strip_locale;
        self.composer.review.waiting=None;
        let Some(mut report)=result else{
            self.composer.review.error=Some(l.text("无法读取该范围，请刷新后重试。","Range unavailable. Refresh and retry."));
            cx.notify();
            return;
        };
        if let Some(note)=self.composer.review.note.take(){
            if report.patch.as_ref()!=Some(&note.patch) || self.input.composing(cx) {
                self.composer.review.error=Some(l.text("内容已变化，请刷新后重新选行。","Changes updated. Refresh before adding a comment."));
            } else {
                self.composer.close();
                let old=if note.removed {l.text("原行","before")} else {l.text("行","line")};
                let label=range_label(&report.range,l);
                let reference=format!("{} · {} {} {} · {}\n> {}\n", note.path,old,note.number,label,report.version,note.text);
                self.input.draft.update(cx,|editor,cx|{
                    if editor.text.trim()=="/diff" {editor.replace_document(&reference,cx);editor.restore_composer_caret(reference.len());}
                    else {editor.append_conversation_text(&reference,cx);}
                });
                self.composer.feedback=Some(if report.stale {
                    l.text("当前文件已变化，已引用当时的版本。","File changed. Quoting the earlier version.")
                } else {l.text("已引用所选行，请在草稿中写下意见。","Line added. Write your comment in the draft.")}.into());
            }
        } else if report.range==ChangeRange::Workspace {
            self.composer.review.choices=Some(report);
        } else {
            let patch=report.patch.take().unwrap_or(GitPatch{text:String::new(),partial:false});
            self.composer.diff=Some(Preview::Patches{tabs:[Tab::new(patch),Tab::new(GitPatch{text:String::new(),partial:false})],active:0});
            self.composer.review.choices=None;
            self.composer.review.range=Some(report);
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
                "left" | "right" | "tab" if !e.is_held && self.composer.review.range.is_none() => *active = 1 - *active,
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
            "已跟踪文件 · 点击改动行加入草稿",
            "Tracked files · Click a changed line to comment",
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
        let detail=self.composer.review.range.as_ref();
        let body=if let Some(choices)=&self.composer.review.choices {
            bar=bar.child(div().pl(px(6.)).child(locale.text("选择差异范围","Compare")));
            self.review_choices(choices,cx).into_any_element()
        } else if let Some(Preview::Patches { tabs, active }) = &self.composer.diff {
            if let Some(source)=detail {
                let label=range_label(&source.range,locale);
                bar=bar.child(div().min_w_0().truncate().text_size(px(12.)).child(label));
                caption=if source.stale {locale.text("文件已变化 · 只引用此版本","File changed · Historical version")}else{
                    locale.text("点击改动行加入草稿","Click a changed line to comment")
                };
            } else {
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
            }
            let tab = &tabs[*active];
            if tab.partial {
                caption = locale.text("仅显示部分改动 · 已截断", "Partial preview · Truncated");
            }
            if tab.rows.is_empty() {
                notice(if detail.is_some(){locale.text("所选范围没有改动","No changes here")}else if *active == 0 {
                    locale.text("没有未暂存的改动", "No unstaged changes.")
                } else {
                    locale.text("没有已暂存的改动", "No staged changes.")
                })
            } else {
                let rows = tab.rows.clone();
                let anchors=Rc::new(anchors(&rows));
                let patch=tab.patch.clone();
                let handle=cx.weak_entity();
                let range=detail.map(|r|r.range.clone()).unwrap_or(if *active==0{ChangeRange::Unstaged}else{ChangeRange::Staged});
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
                    if !patch.partial && let Some((path,number,removed))=&anchors[i] {
                        let note=Note{patch:patch.clone(),path:path.clone(),number:*number,removed:*removed,text:text.to_string()};
                        let range=range.clone();
                        let handle=handle.clone();
                        let label=format!("{:>3}  {}",note.number,text);
                        return row.id(("comment-line",i)).cursor_pointer()
                            .hover(|r|r.bg(rgba(st.hover)))
                            .child(label)
                            .on_click(move|_,_,cx|{
                                let _=handle.update(cx,|view,cx|view.review_read(range.clone(),Some(note.clone()),cx));
                            }).into_any_element();
                    }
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
        bar=bar.child(div().flex_1());
        if self.composer.review.choices.is_none() {
            bar=bar.child(div().id("diff-range").cursor_pointer().text_size(px(12.)).p(px(5.)).rounded(px(6.))
                .hover(|v|v.bg(rgba(st.hover))).child(locale.text("范围","Range"))
                .on_click(cx.listener(|view,_,_,cx|view.review_read(ChangeRange::Workspace,None,cx))));
        }
        bar = bar.child(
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
        let height = if matches!(self.composer.diff, Some(Preview::Patches { .. })) || self.composer.review.choices.is_some() {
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
                            .child(if self.composer.review.waiting.is_some() {locale.text("正在核对版本…","Checking revision…")}else{
                                self.composer.review.error.unwrap_or(caption)
                            }),
                    ),
            )
            .into_any_element()
    }
}

#[derive(Default)]
pub(super) struct Review {
    choices: Option<ChangeReport>,
    range: Option<ChangeReport>,
    waiting: Option<u64>,
    note: Option<Note>,
    error: Option<&'static str>,
}

#[derive(Clone)]
struct Note {
    patch:Rc<GitPatch>,
    path:String,
    number:usize,
    removed:bool,
    text:String,
}

fn range_label(range:&ChangeRange,l:InterfaceLocale)->&'static str {
    match range {
        ChangeRange::Workspace=>l.text("工作区","Working tree"),
        ChangeRange::Unstaged=>l.text("未暂存","Unstaged"),
        ChangeRange::Staged=>l.text("已暂存","Staged"),
        ChangeRange::Branch=>l.text("当前分支","Branch"),
        ChangeRange::Commit(_)=>l.text("提交","Commit"),
        ChangeRange::Turn(_)=>l.text("会话轮次","Turn"),
    }
}

impl ConversationView {
    fn review_choices(&self,choices:&ChangeReport,cx:&mut Context<Self>)->Stateful<Div>{
        let l=self.strip_locale;
        let style=ConversationStyle::resolve(&self.skin);
        let mut ranges=vec![
            (ChangeRange::Unstaged,l.text("工作目录","Working tree").into()),
            (ChangeRange::Staged,l.text("暂存区","Index").into()),
        ];
        if let Some(base)=&choices.base {ranges.push((ChangeRange::Branch,format!("{} → HEAD",base)));}
        for (i,id) in choices.turns.iter().enumerate(){
            let name=self.timeline.items().iter().find_map(|row|match &row.kind {
                crate::conversation_view::TimelineKind::UserText{text,turn_id,..} if turn_id==id=>Some(text.lines().next().unwrap_or_default()),
                _=>None,
            }).unwrap_or_default();
            ranges.push((ChangeRange::Turn(id.clone()),format!("{} · {}",choices.turns.len()-i,name.chars().take(72).collect::<String>())));
        }
        for (oid,label) in &choices.commits {
            ranges.push((ChangeRange::Commit(oid.clone()),format!("{}  {label}",oid.chars().take(9).collect::<String>())));
        }
        div().id("review-choices").flex_1().min_h_0().overflow_y_scroll().px(px(6.))
            .children(ranges.into_iter().enumerate().map(|(i,(range,name))|{
                div().id(("range-row",i)).cursor_pointer().flex().items_center().gap(px(7.))
                    .px(px(6.)).py(px(7.)).text_size(px(12.)).rounded(px(7.))
                    .hover(|r|r.bg(rgba(style.hover)))
                    .child(div().flex_none().child(range_label(&range,l)))
                    .child(div().flex_1().truncate().text_color(rgba(style.secondary)).child(name))
                    .on_click(cx.listener(move |v,_,_,cx|v.review_read(range.clone(),None,cx)))
            }))
            .when(choices.turns.is_empty(),|r|r.child(div().px(px(6.)).py(px(8.)).text_size(px(11.))
                .text_color(rgba(style.secondary)).child(l.text("本卡没有已核实的独立工作树快照。","No verified worktree checkpoints for this card."))))
    }
}

fn anchors(rows:&[(Line,SharedString)])->Vec<Option<(String,usize,bool)>> {
    let mut path=None;
    let mut line=None;
    rows.iter().map(|(kind,text)|{
        match kind {
            Line::Path=>{path=Some(text.to_string());line=None;None}
            Line::Hunk=>{
                let start=|part:&str,sign:char|part.strip_prefix(sign)?.split(',').next()?.parse::<usize>().ok();
                line=None;
                let mut parts=text.strip_prefix("@@ ")?.split_whitespace();
                let old=start(parts.next()?,'-')?;
                let new=start(parts.next()?,'+')?;
                line=Some((old,new));None
            }
            kind=>{
                let (old,new)=line.as_mut()?;
                let result=match kind {
                    Line::Addition=>Some((path.clone()?,*new,false)),
                    Line::Removal=>Some((path.clone()?,*old,true)),
                    _=>None,
                };
                if !text.starts_with('\\'){
                    if !matches!(kind,Line::Addition) {*old=old.checked_add(1)?;}
                    if !matches!(kind,Line::Removal) {*new=new.checked_add(1)?;}
                }
                result
            }
        }
    }).collect()
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn anchors_use_original_line_for_deletes_and_new_line_for_additions(){
    let tab=Tab::new(GitPatch{text:"diff --git a/a.rs b/a.rs\n@@ -3,3 +7,4 @@\n hi\n-old\n+first\n+second\n end\n@@ -16 +21 @@\n-x\n+y\n".into(),partial:false});
    let links=anchors(&tab.rows);
    assert_eq!(links[3],Some(("a.rs".to_string(),4,true)));
    assert_eq!(links[4],Some(("a.rs".to_string(),8,false)));
    assert_eq!(links[5],Some(("a.rs".to_string(),9,false)));
    assert_eq!(links[8],Some(("a.rs".to_string(),16,true)));
    assert_eq!(links[9],Some(("a.rs".to_string(),21,false)));
}
