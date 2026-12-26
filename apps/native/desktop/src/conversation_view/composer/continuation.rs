//! History actions sit on the relevant message and in the card's existing
//! add menu. They never register synthetic agent commands.
use super::*;
use crate::{
    conversation_style::ConversationStyle, conversation_view::AgentCardAction,
    rename_input::RenameInput,
};
use gpui_component::{
    Sizable,
    button::{Button, ButtonVariants},
};
use matou_native_runtime::conversation::{
    TimelineKind,
    continuation::{Action, Archive, Line, Preview, Purpose, Update},
};
use matou_native_runtime::protocol::{DraftAction, DraftSlot, DraftStatus};

#[derive(Default)]
pub(crate) struct State {
    skill_key: Option<Key>,
    archive_pending: std::collections::VecDeque<DrawerAsyncToken>,
    archive_error: Option<String>,
    archive_body: Option<(Vec<Line>, bool)>,
    pub(crate) rewind: Option<String>,
    skill_read: Option<(u64, Option<Key>, bool)>,
    drafts: Vec<DraftSlot>,
    expanded: bool,
    #[cfg(target_os = "macos")]
    voice: Option<voice::VoiceSession>,
    #[cfg(target_os = "macos")]
    recognized: Option<String>,
    removing: Option<String>,
    restore_files: bool,
    isolate: bool,
    preview: Option<Preview>,
    pending: Option<(Purpose, String, bool)>,
    archives: Vec<Archive>,
    opening: bool,
    origin: Option<String>,
    sheet: Option<Sheet>,
    aside: Option<Aside>,
    focus: bool,
    pub(super) deferred: Option<AgentCardAction>,
    note: Option<String>,
}

#[cfg(target_os = "macos")]
impl State {
    pub(super) fn cancel_voice(&mut self) {
        self.voice = None;
        self.recognized = None;
    }
}

impl State {
    pub(super) fn clear_queue(&mut self) {
        self.drafts.clear();
        self.removing=None;
        self.expanded=false;
    }
}

struct Aside {
    scroll: gpui::ScrollHandle,
    requests: Entity<ConversationView>,
    busy: bool,
    rows: Vec<Line>,
    editor: Entity<RenameInput>,
    error: Option<String>,
}

#[cfg(target_os = "macos")]
mod voice;

enum Sheet { Aside }

pub(super) fn add_card_actions(entries: &mut Vec<Entry>, l: InterfaceLocale) {
    for (name, label, detail) in [
        (
            "side",
            l.text("临时旁聊", "Side chat"),
            l.text("不打断当前任务", "Keep main task running"),
        ),
        (
            "save-draft",
            l.text("暂存当前草稿", "Save current draft"),
            l.text("仅此卡片", "This card"),
        ),
        ("files", l.text("浏览项目文件","Browse project files"), ""),
        ("details", l.text("会话详情","Session details"), ""),
        (
            "clear",
            l.text("清空上下文", "Clear context"),
            l.text("留在本卡", "Stay on this card"),
        ),
        #[cfg(target_os = "macos")]
        (
            "dictate",
            l.text("语音录制", "Dictate"),
            l.text("仅在本机识别", "On this Mac"),
        ),
    ] {
        entries.push(Entry {
            id: "card-action".into(),
            source: format!("card:{name}"),
            native: name.into(),
            version: "1".into(),
            label: label.into(),
            detail: detail.into(),
            aliases: vec![],
            kind: Kind::Command(Args::None),
            disabled: None,
            exact_only: false,
        });
    }
}

impl ConversationView {
    pub(super) fn request_skill_text(
        &mut self,
        key: Option<Key>,
        expand: bool,
        cx: &mut Context<Self>,
    ) {
        let l = self.strip_locale;
        let Some(scope) = self.composer.catalog.as_ref().map(|c| c.scope) else {
            return;
        };
        if self.composer.continuation.skill_read.as_ref().is_some_and(|(id,key,_)|
            key.is_none() || self.drawer_request(DrawerKind::SkillPreview,*id)) {
            return;
        }
        let skill = if let Some(k) = &key {
            let Some(item) = self.composer.lookup(k).filter(|item| {
                item.kind == Kind::Skill && item.disabled.is_none() && item.source != "mcp"
            }) else {
                self.dismiss_drawer(cx);
                self.composer.feedback = Some(
                    l.text(
                        "技能已更新，请重新选择。",
                        "Skill changed. Select it again.",
                    )
                    .into(),
                );
                cx.notify();
                return;
            };
            Some((item.native.clone(), k.version.clone()))
        } else {
            None
        };
        let request_id = super::events::sequence();
        self.composer.close();
        if self.composer.dispatch(
            l,
            ComposerRequest::SkillText {
                scope,
                request_id,
                skill,
            },
        ) {
            if let Some(k) = &key {
                if expand {
                    self.drawer_next(request_id, k.version.clone());
                } else {
                    self.open_drawer(DrawerKind::SkillPreview, request_id, k.version.clone(), cx);
                    self.composer.continuation.skill_key = Some(k.clone());
                }
            }
            self.composer.continuation.skill_read = Some((request_id, key, expand));
            self.composer.feedback = Some(
                l.text("正在核对本项目的技能…", "Checking project skills…")
                    .into(),
            );
        }
        cx.notify();
    }

    pub(super) fn skill_read(
        &mut self,
        scope: u64,
        request_id: u64,
        body: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let l = self.strip_locale;
        if self
            .composer
            .continuation
            .skill_read
            .as_ref()
            .is_none_or(|r| r.0 != request_id)
        {
            return;
        }
        if self.composer.catalog.as_ref().is_none_or(|c| c.scope != scope) { return; }
        let (_, key, expand) = self.composer.continuation.skill_read.take().unwrap();
        if let Some(k) = &key && (!self.drawer_request(DrawerKind::SkillPreview, request_id)
            || self.drawer_token().is_none_or(|t| t.source_version != k.version)) { return; }
        self.composer.feedback = None;
        match (key, body) {
            (None, Some(_)) => {
                self.composer.request_commands();
                self.composer.feedback = Some(
                    l.text("当前项目的技能已重新加载。", "Project skills reloaded.")
                        .into(),
                );
            }
            (Some(key), Some(text)) if !text.is_empty() && self.composer.lookup(&key).is_some() => {
                let item = self.composer.lookup(&key).unwrap();
                let title = format!("{} · {}", item.native, item.source_label(l));
                if expand {
                    if !matches!(&self.composer.drawer.0.borrow().panel, RightDrawer::SkillPreview{token,body,..}
                        if token.source_version == key.version && body == &text && self.composer.continuation.skill_key.as_ref()==Some(&key))
                    {
                        return;
                    }
                    if self.input.composing(cx) {
                        return;
                    }
                    self.input.draft.update(cx, |e, cx| {
                        let trigger = e.composer_cursor().is_some_and(|at| at == e.text.len())
                            && e.text.starts_with(['/', '$'])
                            && !e.text.contains(char::is_whitespace);
                        if trigger {
                            e.complete_word(0..e.text.len(), &text, cx);
                        } else {
                            e.append_conversation_text(&text, cx);
                        }
                    });
                    self.dismiss_drawer(cx);
                    self.composer.feedback = Some(
                        l.text("正文已放入草稿，尚未发送。", "Added as text. Nothing sent.")
                            .into(),
                    );
                } else {
                    if let RightDrawer::SkillPreview { title: name, body, .. } = &mut self.composer.drawer.0.borrow_mut().panel {
                        *name = title;
                        *body = text;
                    }
                }
            }
            _ => {
                self.dismiss_drawer(cx);
                self.composer.feedback = Some(
                    l.text(
                        "未能核实当前技能，请重新加载。草稿已保留。",
                        "Could not verify the skill. Reload and try again. Draft kept.",
                    )
                    .into(),
                );
            }
        }
        cx.notify();
    }

    pub(crate) fn voice_active(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.composer.continuation.voice.is_some()
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    fn steer_turn(&self) -> Option<String> {
        if self
            .composer
            .continuation
            .drafts
            .iter()
            .any(|row| matches!(row.status, DraftStatus::Sending | DraftStatus::Unconfirmed))
        {
            return None;
        }
        let control = &self.composer.catalog.as_ref()?.control;
        if self.locked()
            || control.blocked.is_some()
            || self.composer.transition.in_flight()
            || !matches!(
                self.engine,
                EngineState::Ready {
                    root_running: true,
                    waiting: false,
                    ..
                }
            )
        {
            return None;
        }
        control.expected_turn.clone()
    }

    pub(crate) fn queue_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        use DraftStatus::*;
        let s = &self.composer.continuation;
        let l = self.strip_locale;
        let st = ConversationStyle::resolve(&self.skin);
        let first = s
            .drafts
            .iter()
            .enumerate()
            .min_by_key(|(_, row)| match row.status {
                Unconfirmed => 0,
                Sending => 1,
                Queued => 2,
                Saved => 3,
            })?
            .0;
        let turn = self.steer_turn();
        let narrow = self.composer_width() < 400.;
        let queued_count = s.drafts.iter().filter(|item| item.status == Queued).count();
        let saved_count = s.drafts.iter().filter(|item| item.status == Saved).count();
        let mut list = div()
            .id("queue-list")
            .debug_selector(|| "queue-bar".into())
            .max_h(px(176.))
            .overflow_y_scroll()
            .rounded(px(10.))
            .bg(rgba(st.selector_bg))
            .text_size(px(12.))
            .text_color(rgba(st.secondary));
        for (n, item) in s.drafts.iter().enumerate() {
            if !s.expanded && n != first {
                continue;
            }
            let status = item.status;

            let label = match status {
                Sending => l.text("发送中…", "Sending…").to_owned(),
                Unconfirmed => l.text("未确认 · 请核对", "Unconfirmed · Verify").to_owned(),
                Queued => format!("{} · {queued_count}", l.text("排队", "Queued")),
                Saved => format!(
                    "{} · {saved_count}{}",
                    l.text("暂存", "Saved"),
                    if item.reattach {
                        l.text(" · 需重新选附件", " · Reattach files")
                    } else {
                        ""
                    }
                ),
            };
            let mut row = div()
                .flex()
                .items_center()
                .min_w_0()
                .gap(px(4.))
                .px(px(6.))
                .min_h(px(32.))
                .when(status == Unconfirmed && s.expanded, |r| r.flex_wrap())
                .when(status == Unconfirmed, |r| {
                    r.bg(rgba(st.warning_surface)).text_color(rgba(st.warning))
                })
                .child(
                    div()
                        .id(("draft-toggle", n))
                        .debug_selector(move || format!("draft-toggle-{n}"))
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .cursor_pointer()
                        .when(status == Unconfirmed && s.expanded && narrow, |r| {
                            r.flex_none().w_full()
                        })
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .child(format!("{} {label}", if s.expanded { "▾" } else { "▸" })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(item.text.lines().next().unwrap_or_default().to_owned()),
                        )
                        .on_click(cx.listener(|v, _, _, cx| {
                            let s = &mut v.composer.continuation;
                            s.expanded = !s.expanded;
                            s.removing = None;
                            cx.notify();
                        })),
                );
            if status == Queued
                && let Some(turn) = turn.clone()
            {
                let id = item.id.clone();
                row = row.child(
                    Button::new(("draft-steer", n))
                        .debug_selector(move || format!("draft-steer-{n}"))
                        .ghost()
                        .small()
                        .label(l.text("立即插话", "Steer now"))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if v.steer_turn().as_ref() == Some(&turn) {
                                v.manage_drafts(
                                    DraftAction::SteerQueued {
                                        id: id.clone(),
                                        expected_turn: turn.clone(),
                                    },
                                    cx,
                                );
                            }
                        })),
                );
            }
            if status == Unconfirmed && s.expanded {
                list = list.child(
                    div()
                        .debug_selector(move || format!("draft-check-{n}"))
                        .p(px(8.))
                        .bg(rgba(st.warning_surface))
                        .text_color(rgba(st.warning))
                        .child(l.text(
                            "请核对对话记录。未确认的消息不会自动重发。",
                            "Check the conversation. This message will not be resent automatically.",
                        ))
                        .child(div().text_color(rgba(st.text)).child(item.text.clone()))
                        .when(item.text.chars().count() >= 156, |r| {
                            r.child(l.text(
                                "这里只显示前 156 个字符。取回后可核对全文。",
                                "Preview limited to 156 characters. Restore to check the full text.",
                            ))
                        }),
                );
            }
            if status != Sending && (status != Unconfirmed || s.expanded) {
                let id = item.id.clone();
                let take = id.clone();
                let confirming = s.removing.as_ref() == Some(&id);
                row = row
                    .child(
                        Button::new(("draft-take", n))
                            .debug_selector(move || format!("draft-take-{n}"))
                            .ghost()
                            .small()
                            .label(match status {
                                Queued => l.text("编辑", "Edit"),
                                Unconfirmed => l.text("已核对，取回", "Verified · Edit"),
                                _ => l.text("取回", "Restore"),
                            })
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.manage_drafts(DraftAction::Take(take.clone()), cx)
                            })),
                    )
                    .child(
                        Button::new(("draft-remove", n))
                            .debug_selector(move || format!("draft-remove-{n}"))
                            .ghost()
                            .small()
                            .label(if status == Queued {
                                l.text("撤回", "Withdraw")
                            } else if confirming {
                                l.text("确认删除", "Confirm")
                            } else if status == Unconfirmed {
                                l.text("已送达，移除", "Delivered · Remove")
                            } else {
                                l.text("删除", "Delete")
                            })
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if status == Queued {
                                    v.manage_drafts(DraftAction::Withdraw(id.clone()), cx);
                                } else if confirming && v.composer.continuation.removing.as_ref() == Some(&id)
                                {
                                    v.composer.continuation.removing = None;
                                    v.manage_drafts(DraftAction::Remove(id.clone()), cx);
                                } else {
                                    v.composer.continuation.removing = Some(id.clone());
                                    cx.notify();
                                }
                            })),
                    );
            }
            list = list.child(row);
        }
        Some(div().w_full().max_w(px(st.composer_width)).pb(px(4.)).child(list))
    }

    fn manage_drafts(&mut self, action: DraftAction, cx: &mut Context<Self>) {
        if self.voice_active() || self.locked() {
            return;
        }
        let rows = &self.composer.continuation.drafts;
        let allowed = match &action {
            DraftAction::Take(id) | DraftAction::Remove(id) => rows.iter().any(|r| {
                &r.id == id
                    && r.status != DraftStatus::Sending
                    && (r.status != DraftStatus::Unconfirmed || self.composer.continuation.expanded)
            }),
            DraftAction::Withdraw(id) | DraftAction::SteerQueued { id, .. } => rows
                .iter()
                .any(|r| &r.id == id && r.status == DraftStatus::Queued),
            _ => true,
        };
        if !allowed {
            return;
        }
        let Some(c) = &self.composer.catalog else {
            return;
        };
        let Some(draft) = self.input.authority.as_ref() else {
            return;
        };
        if self.input.draft.read(cx).text != draft.text || self.input.composing(cx) {
            self.composer.feedback = Some(
                self.strip_locale
                    .text("草稿仍在更新，请稍后重试。", "Draft still updating.")
                    .into(),
            );
            cx.notify();
            return;
        }
        self.composer.dispatch(
            self.strip_locale,
            ComposerRequest::Drafts {
                scope: c.scope,
                generation: draft.generation.clone(),
                version: draft.version,
                action,
            },
        );
        cx.notify();
    }

    pub(super) fn receive_drafts(
        &mut self,
        rows: Vec<DraftSlot>,
        notice: Option<String>,
        changed: bool,
        cx: &mut Context<Self>,
    ) {
        let c = &mut self.composer;
        if rows.is_empty() || changed { c.continuation.expanded = false; }
        c.continuation.drafts = rows;
        c.continuation.removing = None;
        if changed {
            #[cfg(target_os = "macos")]
            c.continuation.cancel_voice();
            c.continuation.sheet = None;
            c.continuation.focus = true;
            c.tray = None;
            c.material_missing = false;
            c.material_pending = None;
            c.material_wait = false;
            c.selected = None;
            c.restored = None;
        }
        if let Some(notice) = notice {
            c.feedback = Some(notice);
        }
        cx.notify();
    }

    fn continuity(&mut self, action: Action, cx: &mut Context<Self>) {
        let Some(scope) = self.composer.catalog.as_ref().map(|c| c.scope) else {
            self.input.abort_history_edit(cx);
            return;
        };
        self.composer.continuation.note = None;
        if !self.composer.dispatch(
            self.strip_locale,
            ComposerRequest::Continuation { scope, action },
        ) {
            self.input.abort_history_edit(cx);
        }
        cx.notify();
    }

    fn point(&mut self, purpose: Purpose, row: Option<String>, cx: &mut Context<Self>) {
        if self.locked() {
            self.composer.feedback = Some(
                self.strip_locale
                    .text(
                        "请先处理提问、审批或连接状态。",
                        "Resolve the pending request or connection first.",
                    )
                    .into(),
            );
            cx.notify();
            return;
        }
        self.composer.close();
        self.composer.continuation.sheet = None;
        self.composer.continuation.rewind = None;
        self.continuity(Action::Preview { purpose, row }, cx);
    }

    pub(super) fn open_card_action(&mut self, name: &str, w: &mut Window, cx: &mut Context<Self>) {
        self.composer.close();
        w.focus(&self.input.focus);
        #[cfg(target_os = "macos")]
        if name == "dictate" {
            self.open_voice(w, cx);
            return;
        }
        if name=="plan-mode" {
            let op = if self.composer.facts.plan.active() {
                self.plan_exit_goal_op()
            } else {
                self.composer.catalog.as_ref().and_then(|c|c.entries.iter()
                    .position(|e|e.id=="permission-value" && e.version=="plan" && e.disabled.is_none()))
                    .and_then(|i|self.setting_op(self.composer.key(i)))
            };
            if let Some(op)=op { self.choose_plan_or_policy(op,cx); }
            cx.notify();
            return;
        }
        if name == "save-draft" {
            self.manage_drafts(DraftAction::Save, cx);
            return;
        }
        if name=="files" {
            self.open_project_browser(cx);
            return;
        }
        if name=="details" {
            if let Some(open)=self.agent_card_action.clone(){open(AgentCardAction::Details,w,cx);}
            return;
        }
        if name == "new" {
            if let Some(open) = self.agent_card_action.clone() {
                open(AgentCardAction::New, w, cx);
            }
        } else {
            self.direct_history_command(name, cx);
        }
        cx.notify();
    }

    pub(super) fn open_project_browser(&mut self,cx:&mut Context<Self>) {
        self.composer.close();
        self.open_drawer(DrawerKind::Files, events::sequence(), String::new(), cx);
        self.open_project_root(None,cx);
    }

    pub(crate) fn session_details(&mut self,title:String,workspace:Option<String>,limits:Vec<String>,accounts:bool,related:Vec<String>,cx:&mut Context<Self>){
        self.composer.close();
        self.composer.inspector=super::inspector::Details{title,workspace,limits,accounts,related,..Default::default()};
        self.composer.activity_filter=Default::default();
        self.open_drawer(DrawerKind::Details, events::sequence(), String::new(), cx);
        cx.notify();
    }
    pub(super) fn close_sheet(&mut self) {
        self.composer.invalidate_drawer();
        self.composer.continuation.sheet=None;
        self.composer.continuation.focus=true;
    }

    pub(super) fn direct_history_command(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        match name {
            "reload-skills"
                if self
                    .composer
                    .catalog
                    .as_ref()
                    .is_some_and(|c| c.provider == ProviderId::Claude) =>
            {
                self.request_skill_text(None, false, cx);
            }
            "open" | "ide" | "projects" | "workspace" | "artifact" if self.agent_directory.is_some()=>
                self.open_project_browser(cx),
            "status" | "usage-limits" | "credits" | "statusline" | "session" | "stats" | "limits"
                if self.agent_card_action.is_some() =>self.composer.continuation.deferred=Some(AgentCardAction::Details),
            "login" | "logout" | "auth" | "account" if self.agent_card_action.is_some() =>
                self.composer.continuation.deferred=Some(AgentCardAction::AccountScope),
            "config" | "settings" | "provider" | "setup" | "providers" if self.agent_card_action.is_some() =>
                self.composer.continuation.deferred=Some(AgentCardAction::AgentSettings),
            "diagnostics" | "doctor" | "warnings" if self.agent_card_action.is_some()=>
                self.composer.continuation.deferred=Some(AgentCardAction::Diagnostics),
            "restart" | "reload" => self.point(Purpose::Reconnect, None, cx),
            "clear" => self.point(Purpose::Clear, None, cx),
            "fork" | "branch" => self.point(Purpose::Branch, None, cx),
            "side" | "btw" if self.composer.continuation.aside.is_some() => {
                self.composer.continuation.sheet = Some(Sheet::Aside);
                self.composer.continuation.focus = true;
            }
            "side" | "btw" => self.point(Purpose::Aside, None, cx),
            "rewind" => self.reveal_latest_prompt(cx),
            "rename" if self.agent_card_action.is_some() => {
                self.composer.continuation.deferred = Some(AgentCardAction::Rename);
            }
            "resume" if self.agent_card_action.is_some() => {
                self.composer.continuation.deferred = Some(AgentCardAction::Resume);
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    pub(super) fn receive_continuation(&mut self, event: Update, cx: &mut Context<Self>) {
        let l = self.strip_locale;
        let s = &mut self.composer.continuation;
        match event {
            Update::Preview(preview) => {
                s.sheet = None;
                s.restore_files = false;
                s.isolate = false;
                s.preview = Some(preview);
            }
            Update::Reconnected => {
                self.composer.drawer.notify(cx);
                self.input.abort_history_edit(cx);
                s.opening = false;
                self.composer.invalidate_drawer();
                self.reset_history();
                self.composer.catalog = None;
                self.composer.commands = Default::default();
                self.composer.discovery = None;
                self.composer.selected = None;
                self.composer.restored = None;
                self.set_engine(EngineState::Recovering, cx);
            }
            Update::Opening => {
                s.opening = true;
                s.preview = None;
                self.composer.close();
            }
            Update::Opened {
                imported,
                purpose,
                text_only,
                source,
                reset,
            } => {
                s.opening = false;
                s.pending = None;
                s.preview = None;
                s.origin = match purpose {
                    _ if imported => Some(l.text("导入的历史", "Imported history").into()),
                    Purpose::Clear => Some(l.text("新的一段", "New segment").into()),
                    Purpose::Edit => Some(l.text("从历史消息续聊", "Edited conversation").into()),
                    _ => Some(format!("{} · {source}", l.text("分支", "Branch"))),
                };
                if text_only && !imported {
                    s.origin
                        .as_mut()
                        .unwrap()
                        .push_str(l.text(" · 文字交接", " · Text handoff"));
                }
                if reset {
                    self.reset_history();
                    self.composer.catalog = None;
                    self.composer.commands = Default::default();
                    self.composer.discovery = None;
                    self.composer.selected = None;
                    self.composer.restored = None;
                    self.composer.tray = None;
                }
            }
            Update::Pending {
                purpose,
                last,
                files,
            } => {
                s.preview = None;
                if purpose == Purpose::Edit {
                    self.input.confirm_history_edit();
                }
                s.pending = Some((purpose, last, files));
                s.focus = true;
                self.composer.close();
            }
            Update::Cancelled => {
                self.input.abort_history_edit(cx);
                s.preview = None;
                s.pending = None;
                s.focus = true;
            }
            Update::Archives(items) => s.archives = items,
            Update::Read {
                title,
                rows,
                partial,
            } => {
                // The legacy archive protocol replies in order and carries no request id.
                let Some(token) = s.archive_pending.pop_front() else { return };
                if !self.drawer_accepts(&token) { return; }
                self.composer.continuation.archive_body = Some((rows, partial));
                if let RightDrawer::PreviousSegments { reading, .. } = &mut self.composer.drawer.0.borrow_mut().panel {
                    *reading = Some(title);
                }
            }
            Update::AsideRequest(frame) => {
                if let Some(aside) = &s.aside {
                    aside.requests.update(cx, |view, cx| {
                        view.apply(frame, cx);
                        view.set_engine(
                            EngineState::Ready {
                                idle: false,
                                root_running: true,
                                waiting: true,
                                background_tasks: 0,
                            },
                            cx,
                        );
                    });
                }
            }
            Update::Aside { busy, rows, error } => {
                if let Some(aside) = &mut s.aside {
                    if rows.iter().filter(|r| r.user).count()
                        > aside.rows.iter().filter(|r| r.user).count()
                    {
                        aside.editor.update(cx, |e, cx| e.clear(cx));
                    }
                    // Show the new reply when following the side chat. Leave
                    // scrolled history (including the main card) untouched.
                    if (rows.len() > aside.rows.len() || (aside.busy && !busy))
                        && aside.scroll.max_offset().height + aside.scroll.offset().y <= px(1.)
                    {
                        aside.scroll.scroll_to_bottom();
                    }
                    aside.rows = rows;
                    aside.error = error;
                    aside.busy = busy;
                } else {
                    let editor = cx.new(|cx| {
                        let mut e = RenameInput::instructions(String::new(), cx.focus_handle(), cx);
                        e.set_composer_skin(&self.skin);
                        e.set_inline_document_layout(px(8.));
                        e.set_document_typography(px(14.), px(22.));
                        e
                    });
                    s.preview = None;
                    let (provider, skin) = (self.provider, self.skin.clone());
                    let sender = self.composer.request.clone();
                    let scope = self.composer.catalog.as_ref().map_or(0, |c| c.scope);
                    let requests = cx.new(move |cx| {
                        use matou_native_runtime::conversation::WorkerCommand;
                        let mut nested = ConversationView::new(skin, cx);
                        nested.requests_only = true;
                        nested.strip_locale = l;
                        nested.configure_provider(provider);
                        nested.send_command = Some(Arc::new(move |command| {
                            let action = match command {
                                WorkerCommand::AnswerApproval {
                                    meta,
                                    request_id,
                                    decision,
                                } => Action::AsideApprove {
                                    meta,
                                    request_id,
                                    decision,
                                },
                                WorkerCommand::AnswerQuestion {
                                    meta,
                                    request_id,
                                    answers,
                                } => Action::AsideAnswer {
                                    meta,
                                    request_id,
                                    answers,
                                },
                                WorkerCommand::CancelQuestion { meta, request_id } => {
                                    Action::AsideCancel { meta, request_id }
                                }
                                _ => return false,
                            };
                            sender.as_ref().is_some_and(|send| {
                                send(ComposerRequest::Continuation { scope, action })
                            })
                        }));
                        nested
                    });
                    s.aside = Some(Aside {
                        scroll: gpui::ScrollHandle::new(),
                        busy,
                        rows,
                        editor,
                        error,
                        requests,
                    });
                    s.sheet = Some(Sheet::Aside);
                    s.focus = true;
                }
            }
            Update::Closed => {
                s.aside = None;
                s.sheet = None;
                s.focus = true;
            }
            Update::Error(error) if !s.archive_pending.is_empty() => {
                let token = s.archive_pending.pop_front().unwrap();
                if !self.drawer_accepts(&token) { return; }
                self.composer.continuation.archive_error = Some(error);
            }
            Update::Error(error) => {
                self.input.abort_history_edit(cx);
                s.opening = false;
                s.preview = None;
                s.note = Some(error);
                self.input.fail_send(self.engine, None);
            }
        }
        cx.notify();
    }

    pub(in crate::conversation_view) fn row_action(
        &self,
        id: String,
        edit: bool,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        self.row_action_with_state(id, edit, false, cx)
    }

    #[cfg(test)]
    pub(in crate::conversation_view) fn enable_branch_actions_for_test(
        &mut self,
        provider: ProviderId,
    ) {
        self.agent_card_action = Some(std::rc::Rc::new(|_, _, _| {}));
        self.composer.connection = 1;
        self.composer.install(ComposerSnapshot {
            connection: 1,
            provider,
            scope: 1,
            revision: 1,
            status: Status::Ready,
            entries: Vec::new(),
            dollar: provider == ProviderId::Codex,
            references: false,
            control: Default::default(),
        });
    }

    pub(in crate::conversation_view) fn row_action_with_state(
        &self,
        id: String,
        edit: bool,
        unavailable: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.composer.catalog.is_none()
            || self.agent_card_action.is_none()
            || self.strip_read_only
        {
            return None;
        }
        let style = ConversationStyle::resolve(&self.skin);
        let l = self.strip_locale;
        let (tip, icon, purpose) = if edit {
            (
                l.text("从这里编辑", "Edit from here"),
                "icons/pencil.svg",
                Purpose::Edit,
            )
        } else if unavailable {
            (
                l.text(
                    "仅可从已完成轮次的最终回复创建分支",
                    "Branch is only available on the final reply of a completed turn",
                ),
                "icons/git-branch.svg",
                Purpose::Branch,
            )
        } else {
            (
                l.text("从这条回答创建分支", "Branch from this reply"),
                "icons/git-branch.svg",
                Purpose::Branch,
            )
        };
        let icon_color = if unavailable {
            style.caption
        } else {
            style.tertiary
        };
        if unavailable {
            Some(
                div()
                    .id(SharedString::from(format!("cut-disabled:{id}")))
                    .debug_selector(|| "message-branch-unavailable".into())
                    .size(px(26.))
                    .rounded(px(8.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .opacity(0.42)
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(tip).build(window, cx)
                    })
                    .child(svg().size(px(15.)).text_color(rgba(icon_color)).path(icon))
                    .into_any_element(),
            )
        } else {
            Some(
                Button::new(SharedString::from(format!("cut:{id}")))
                    .debug_selector(move || {
                        if edit {
                            "message-edit".into()
                        } else {
                            "message-branch".into()
                        }
                    })
                    .ghost()
                    .with_size(px(26.))
                    .size(px(26.))
                    .rounded(px(8.))
                    .p_0()
                    .tooltip(tip)
                    .child(
                        svg()
                            .size(px(15.))
                            .text_color(rgba(icon_color))
                            .path(icon),
                    )
                    .on_click(cx.listener(move |v, _, _, cx| v.point(purpose, Some(id.clone()), cx)))
                    .into_any_element(),
            )
        }
    }

    pub(crate) fn continuation_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let s = &self.composer.continuation;
        let l = self.strip_locale;
        let st = ConversationStyle::resolve(&self.skin);
        let row = || div().flex().items_center().w_full().min_w_0().gap(px(6.));
        let bar = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(px(6.))
            .text_size(px(13.))
            .line_height(px(19.))
            .text_color(rgba(st.secondary))
            .px(px(12.))
            .py(px(9.))
            .rounded(px(12.))
            .border(px(1.))
            .border_color(rgba(st.border_l1))
            .bg(rgba(st.card_bg));
        if let Some(note) = &s.note {
            return Some(
                bar.child(
                    row()
                        .child(
                            div()
                                .flex_1()
                                .text_color(rgba(st.warning))
                                .child(note.clone()),
                        )
                        .child(
                            Button::new("close-context-error")
                                .ghost()
                                .label("×")
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.composer.continuation.note = None;
                                    cx.notify();
                                })),
                        ),
                ),
            );
        }
        if s.opening {
            return Some(bar.child(l.text(
                "正在连接，消息尚未发送…",
                "Connecting. Message not sent yet…",
            )));
        }
        if let Some(preview) = &s.preview {
            let (title, detail, ok) = match preview.purpose {
                Purpose::Edit => (l.text("从这里编辑","Edit from here"),
                    l.text("原问题会回到输入框。发送后从这条消息之前继续，原记录仍可回看。","Edit the original prompt. Sending continues from before it and preserves the old record."),l.text("放入草稿","Edit draft")),
                Purpose::Branch => (l.text("从这条回答创建分支","Branch from this response"),
                    l.text("在同一层新建独立会话，共用当前工作目录。原卡保留。","Open a separate peer card in this directory. Keep the original."),l.text("创建分支","Branch")),
                Purpose::Aside => (l.text("临时旁聊","Side chat"),
                    l.text("只带入已完成的内容。主任务继续，回答不会写回主会话。","Includes completed turns. The main task continues separately."),l.text("开始旁聊","Start")),
                Purpose::Reconnect => (l.text("重新连接当前会话","Reconnect this session"),
                    l.text("结束本卡的空闲进程，按最新配置恢复当前这一段。保留未发草稿，并重新核对账号和权限。","Restart the idle agent with current settings and verify its account and permissions. Keep your draft."),l.text("重连","Reconnect")),
                Purpose::Clear => (l.text("在本卡开始新的一段","Start a new segment"),
                    l.text("下次发送时清空对话上下文。保留旧记录、项目记忆和文件。","Clear context on next send. Keep earlier messages, project memory and files."),l.text("下次发送时清空","Clear on send")),
            };
            let branch = preview.purpose == Purpose::Branch;
            let isolated = preview.worktree.as_ref().filter(|_| branch && s.isolate);
            let ticket = isolated.map_or(&preview.ticket, |w| &w.ticket).clone();
            let detail = if let Some(iso) = isolated {
                if iso.fallback_to_root {
                    l.text(
                        "同级新卡只带到这条回答为止的对话文字。文件从下方提交开始（不含未提交改动）；当前子目录尚未提交，新卡将从工作树根目录打开。",
                        "A peer card inherits text through this reply. Files start at the commit below (without uncommitted edits); the current subdirectory is uncommitted, so the new card opens at the worktree root.",
                    )
                } else {
                    l.text(
                        "同级新卡只带到这条回答为止的对话文字。文件从下方提交开始，不含未提交改动。",
                        "A peer card inherits text through this reply. Files start at the commit below, without uncommitted edits.",
                    )
                }
            } else {
                detail
            };
            let title = if branch {
                format!("{title} · {}", preview.source)
            } else {
                title.to_owned()
            };
            let native_context = preview.native && isolated.is_none();
            let history_handoff =
                matches!(preview.purpose, Purpose::Edit | Purpose::Branch | Purpose::Aside)
                    && (native_context || preview.count > 0);
            let caption = if !history_handoff {
                ""
            } else if native_context {
                l.text("原生上下文接续", "Native context")
            } else if preview.partial {
                l.text(
                    "文字交接 · 新起上下文（节选对话），不含此前读文件与工具缓存",
                    "Text handoff · Fresh context (excerpt only), without prior file/tool cache",
                )
            } else {
                l.text(
                    "文字交接 · 新起上下文，不含此前读文件与工具缓存",
                    "Text handoff · Fresh context, without prior file/tool cache",
                )
            };
            let subtitle = match (!caption.is_empty(), !preview.last.is_empty()) {
                (true, true) => Some(format!("{caption} · {}", preview.last)),
                (true, false) => Some(caption.to_owned()),
                (false, true) => Some(preview.last.clone()),
                (false, false) => None,
            };
            let files = s.restore_files && !preview.files.is_empty();
            let ok = if files {
                l.text("编辑并准备恢复", "Edit and prepare restore")
            } else {
                ok
            };
            let mut panel = bar
                .debug_selector(|| "context-confirmation".into())
                .child(
                    row()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(rgba(st.text))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .when(history_handoff, |header| {
                            header.child(
                                div()
                                    .flex_none()
                                    .px(px(7.))
                                    .py(px(1.))
                                    .rounded(px(6.))
                                    .bg(rgba(st.selector_bg))
                                    .text_size(px(11.))
                                    .line_height(px(16.))
                                    .text_color(rgba(if native_context {
                                        st.secondary
                                    } else {
                                        st.warning
                                    }))
                                    .child(if native_context {
                                        l.text("原生接续", "Native")
                                    } else {
                                        l.text("文字交接", "Text handoff")
                                    }),
                            )
                        }),
                )
                .child(detail)
                .when(
                    (history_handoff && !native_context) || !preview.last.is_empty(),
                    |p| {
                        let Some(line) = subtitle else { return p };
                        p.child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(18.))
                                .text_color(rgba(st.tertiary))
                                .child(line),
                        )
                    },
                )
                .when(preview.attachments, |p| {
                    p.child(l.text("原消息含附件，请重新选择。", "Reattach the original files."))
                });
            if let Some(worktree) = preview.worktree.as_ref().filter(|_| branch) {
                panel = panel.child(
                    div().mt(px(4.)).child(
                        gpui_component::checkbox::Checkbox::new("isolate-branch")
                            .label(l.text("使用新的独立工作树", "Use a new worktree"))
                            .checked(isolated.is_some())
                            .on_click(cx.listener(|v, value: &bool, _, cx| {
                                v.composer.continuation.isolate = *value;
                                cx.notify();
                            })),
                    ),
                );
                if isolated.is_some() {
                    panel = panel.child(div().text_size(px(12.)).truncate().child(format!(
                        "{} · {}",
                        worktree.branch,
                        worktree.head.chars().take(8).collect::<String>()
                    )));
                }
            }
            let isolated = isolated.is_some();
            if !preview.files.is_empty() {
                let label = if files {
                    l.text("✓ 发送时同时恢复文件", "✓ Restore files on send")
                } else {
                    l.text("同时恢复文件…", "Also restore files…")
                };
                panel = panel.child(
                    div().child(
                        Button::new("include-files")
                            .ghost()
                            .small()
                            .label(format!("{label} ({})", preview.files.len()))
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.composer.continuation.restore_files ^= true;
                                cx.notify();
                            })),
                    ),
                );
                if files {
                    panel = panel.child(
                        div()
                            .id("file-checkpoint-preview")
                            .max_h(px(100.))
                            .overflow_y_scroll()
                            .text_size(px(12.))
                            .text_color(rgba(st.warning))
                            .children(preview.files.iter().map(|path| div().child(path.clone()))),
                    );
                }
            }
            if let Some(reason) = &preview.files_unavailable {
                panel = panel.child(div().text_size(px(12.)).child(reason.clone()));
            }
            return Some(
                panel.child(
                    row()
                        .justify_end()
                        .child(
                            Button::new("context-dismiss")
                                .ghost()
                                .small()
                                .label(l.text("取消", "Cancel"))
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.composer.continuation.preview = None;
                                    w.focus(&v.input.focus);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("context-accept")
                                .primary()
                                .small()
                                .label(ok)
                                .debug_selector(|| "context-accept".into())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let Some(offer) = v.composer.continuation.preview.take() else {
                                        return;
                                    };
                                    if offer.purpose == Purpose::Edit {
                                        if !v
                                            .input
                                            .begin_history_edit(offer.edit, v.engine, &v.skin, cx)
                                        {
                                            v.composer.continuation.note = Some(
                                                v.strip_locale
                                                    .text(
                                                        "草稿正在更新，请稍后重新选择。",
                                                        "The draft is changing. Please try again.",
                                                    )
                                                    .into(),
                                            );
                                            cx.notify();
                                            return;
                                        }
                                        w.focus(&v.input.focus);
                                    }
                                    if branch {
                                        if let Some(open) = v.agent_card_action.clone() {
                                            open(
                                                AgentCardAction::Branch(ticket.clone(), isolated),
                                                w,
                                                cx,
                                            );
                                        }
                                    } else {
                                        v.continuity(
                                            Action::Confirm {
                                                ticket: ticket.clone(),
                                                files,
                                            },
                                            cx,
                                        );
                                    }
                                    cx.notify();
                                })),
                        ),
                ),
            );
        }
        if let Some((purpose, _, files)) = &s.pending {
            let text = if *files {
                l.text(
                    "发送时回退对话并恢复所列文件",
                    "Sending restores the listed files",
                )
            } else if *purpose == Purpose::Edit {
                l.text("从原问题之前续聊 · 保留文件", "Editing · Keep files")
            } else {
                l.text("下次发送时清空上下文", "Clear context on send")
            };
            return Some(
                bar.child(
                    row().child(div().flex_1().truncate().child(text)).child(
                        Button::new("context-cancel")
                            .ghost()
                            .small()
                            .label(l.text("取消", "Cancel"))
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.continuity(Action::Cancel, cx);
                            })),
                    ),
                ),
            );
        }
        let can_queue = !self.voice_active() && self.composer.catalog.is_some()
            && !self.input.draft.read(cx).text.trim().is_empty()
            && !self.composer.has_selection()
            && !self.composer.material_wait
            && self.composer.tray.is_none()
            && matches!(
                self.engine,
                EngineState::Ready {
                    root_running: true,
                    waiting: false,
                    ..
                }
            );
        if !can_queue
            && s.aside.is_none()
            && s.archives.is_empty()
            && s.origin.is_none()
        {
            return None;
        }
        Some(
            row()
                .flex_wrap()
                .text_color(rgba(st.tertiary))
                .text_size(px(12.))
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .child(s.origin.clone().unwrap_or_default()),
                )
                .when(can_queue, |r| {
                    r.child(
                        Button::new("queue-next")
                            .ghost()
                            .small()
                            .label(l.text("排到下一轮", "Queue next"))
                            .on_click(
                                cx.listener(|v, _, _, cx| v.manage_drafts(DraftAction::Queue, cx)),
                            ),
                    )
                })
                .when(s.aside.is_some(), |r| {
                    r.child(
                        Button::new("resume-side")
                            .ghost()
                            .small()
                            .label(
                                if s.aside
                                    .as_ref()
                                    .is_some_and(|a| a.requests.read(cx).pinned_request.is_some())
                                {
                                    l.text("旁聊待答", "Side request")
                                } else {
                                    l.text("回到旁聊", "Side chat")
                                },
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.composer.continuation.sheet = Some(Sheet::Aside);
                                v.composer.continuation.focus = true;
                                cx.notify();
                            })),
                    )
                })
                .when(!s.archives.is_empty(), |r| {
                    r.child(
                        Button::new("previous-context").debug_selector(|| "previous-context".into())
                            .ghost()
                            .small()
                            .label(l.text("查看旧段", "Earlier messages"))
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.open_drawer(DrawerKind::PreviousSegments, events::sequence(), String::new(), cx);
                                cx.notify();
                            })),
                    )
                }),
        )
    }

    fn aside_send(&mut self, cx: &mut Context<Self>) {
        let Some(aside) = &mut self.composer.continuation.aside else {
            return;
        };
        let editor = aside.editor.read(cx);
        if editor.composing() || aside.busy || editor.text.trim().is_empty() {
            return;
        }
        let text = editor.text.clone();
        self.continuity(Action::Ask { text }, cx);
    }

    pub(in crate::conversation_view) fn continuation_sheet(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let l = self.strip_locale;
        if let Some(action) = self.composer.continuation.deferred.take()
            && let Some(open) = self.agent_card_action.clone()
        {
            w.defer(cx, move |w, cx| open(action, w, cx));
        }
        let s = &mut self.composer.continuation;
        // Never cover a main-session request while looking at a side chat.
        if self.pinned_request.is_some() {
            s.sheet = None;
            return None;
        }
        if std::mem::take(&mut s.focus) {
            if matches!(s.sheet, Some(Sheet::Aside))
                && let Some(aside) = &s.aside
            {
                w.focus(&aside.editor.read(cx).focus);
            } else {
                w.focus(&self.input.focus);
            }
        }
        let s = &self.composer.continuation;
        let sheet = s.sheet.as_ref()?;
        let st = ConversationStyle::resolve(&self.skin);
        let mut main = div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .min_w_0()
            .p(px(14.))
            .gap(px(10.))
            .bg(rgba(st.background))
            .text_color(rgba(st.text))
            .text_size(px(14.))
            .line_height(px(22.))
            .capture_key_down(cx.listener(|v, k: &KeyDownEvent, w, cx| {
                if k.keystroke.key == "escape" {
                    if let Some(aside) = &v.composer.continuation.aside
                        && Self::cancel_marked(&aside.editor, w, cx) { return; }
                    v.composer.continuation.sheet = None;
                    w.focus(&v.input.focus);
                    cx.stop_propagation();
                    cx.notify();
                }
            }));
        let title = l.text("临时旁聊", "Side chat");
        main = main.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .pb(px(10.))
                .border_b_1()
                .border_color(rgba(st.border_l1))
                .flex_none()
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.to_owned()),
                )
                .child(
                    Button::new("context-back")
                        .ghost()
                        .small()
                        .label(l.text("返回主会话", "Back to chat"))
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.composer.continuation.sheet = None;
                            w.focus(&v.input.focus);
                            cx.notify();
                        })),
                ),
        );
        let mut body = div()
            .id("segment-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(12.));
        let text_row = |n: usize, item: &Line, w: &mut Window, cx: &mut Context<Self>| {
            div()
                .w_full()
                .flex_none()
                .flex()
                .when(item.user, |row| row.justify_end())
                .child(
                    div()
                        .max_w(relative(if item.user { 0.90 } else { 1. }))
                        .min_w_0()
                        .py(px(6.))
                        .px(px(10.))
                        .when(item.user, |r| r.bg(rgba(st.user_bubble)).rounded(px(12.)))
                        .child(crate::conversation_view::replay::selectable_text(
                            format!("segment-{n}").into(),
                            &item.text,
                            w,
                            cx,
                        )),
                )
        };
        match sheet {
            Sheet::Aside => {
                let aside = s.aside.as_ref()?;
                body = body.track_scroll(&aside.scroll);
                main = main.child(
                    div()
                        .text_color(rgba(st.secondary))
                        .text_size(px(12.))
                        .child(l.text(
                            "主任务继续运行。仅在点击「带回草稿」时写入主会话。",
                            "The main task continues. Bring back an answer to add it to the draft.",
                        )),
                );
                for (n, row) in aside.rows.iter().enumerate() {
                    body = body.child(text_row(n, row, w, cx));
                    if !row.user {
                        let answer = row.text.clone();
                        body = body.child(
                            div().flex_none().child(
                                Button::new(("bring-back", n))
                                    .small()
                                    .ghost()
                                    .label(l.text("带回草稿", "Add to main draft"))
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        if v.input.draft.read(cx).composing() {
                                            return;
                                        }
                                        v.input.draft.update(cx, |e, cx| {
                                            e.append_conversation_text(&answer, cx)
                                        });
                                        v.composer.continuation.sheet = None;
                                        w.focus(&v.input.focus);
                                        cx.notify();
                                    })),
                            ),
                        );
                    }
                }
                if let Some(error) = &aside.error {
                    body = body.child(div().text_color(rgba(st.warning)).child(error.clone()));
                }
                if aside.busy {
                    body = body.child(
                        div()
                            .text_color(rgba(st.secondary))
                            .child(l.text("旁聊处理中…", "Working…")),
                    );
                }
                let request = aside.requests.read(cx).pinned_request.is_some();
                let editor = aside.editor.clone();
                let busy = aside.busy;
                let ready = !busy && aside.error.is_none();
                let keep = ready && aside.rows.last().is_some_and(|item| !item.user);
                Some(
                    main.child(body)
                        .when(request, |panel| {
                            panel.child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .min_h_0()
                                    .max_h(relative(0.70))
                                    .child(aside.requests.clone()),
                            )
                        })
                        .when(ready, |r| {
                            r.child(
                                div()
                                    .h(px(72.))
                                    .flex_none()
                                    .bg(rgba(st.input_bg))
                                    .rounded(px(12.))
                                    .border_1()
                                    .border_color(rgba(st.input_border))
                                    .child(editor)
                                    .capture_key_down(cx.listener(|v, e: &KeyDownEvent, _, cx| {
                                        if e.keystroke.key == "enter"
                                            && !e.keystroke.modifiers.shift
                                        {
                                            v.aside_send(cx);
                                            cx.stop_propagation();
                                        }
                                    })),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .flex_wrap()
                                .gap(px(5.))
                                .flex_none()
                                .child(
                                    Button::new("side-close")
                                        .small()
                                        .ghost()
                                        .label(l.text("结束旁聊", "Close"))
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            v.continuity(Action::CloseAside, cx)
                                        })),
                                )
                                .when(keep, |r| {
                                    r.child(
                                        Button::new("side-keep")
                                            .small()
                                            .ghost()
                                            .label(l.text("保留为分支", "Keep as branch"))
                                            .on_click(cx.listener(|v, _, _, cx| {
                                                v.continuity(Action::KeepAside, cx)
                                            })),
                                    )
                                })
                                .child(div().flex_1())
                                .when(ready || busy, |r| {
                                    r.child(
                                        Button::new("side-send")
                                            .primary()
                                            .small()
                                            .label(if busy {
                                                l.text("停止旁聊", "Stop aside")
                                            } else {
                                                l.text("发送", "Send")
                                            })
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                if busy {
                                                    v.continuity(Action::StopAside, cx)
                                                } else {
                                                    v.aside_send(cx)
                                                }
                                            })),
                                    )
                                }),
                        )
                        .into_any_element(),
                )
            }
        }
    }
}

#[cfg(not(target_os="macos"))]
impl ConversationView {
    pub(crate) fn voice_bar(&self,_:&mut Context<Self>)->Option<Div>{None}
}

impl ConversationView {
    fn drawer_body(&self, panel: &RightDrawer, w: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let lease = self.drawer_token()?;
        let l = self.strip_locale;
        let s = &self.composer.continuation;
        let st = ConversationStyle::resolve(&self.skin);
        let mut main = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .p(px(14.))
            .gap(px(10.));
        let mut body = div()
            .id("drawer-segment-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(12.));
        let text_row = |n: usize, item: &Line, w: &mut Window, cx: &mut Context<Self>| {
            div()
                .w_full()
                .flex_none()
                .flex()
                .when(item.user, |row| row.justify_end())
                .child(
                    div()
                        .max_w(relative(if item.user { 0.90 } else { 1. }))
                        .min_w_0()
                        .py(px(6.))
                        .px(px(10.))
                        .when(item.user, |r| r.bg(rgba(st.user_bubble)).rounded(px(12.)))
                        .child(crate::conversation_view::replay::selectable_text(
                            format!("segment-{n}").into(),
                            &item.text,
                            w,
                            cx,
                        )),
                )
        };
        match panel {
            RightDrawer::Closed => return None,
            RightDrawer::GitDiff { .. } => return Some(self.diff_panel(cx)),
            RightDrawer::Files { .. } => {
                return Some(main.child(self.project_files(w, cx)).into_any_element());
            }
            RightDrawer::Details { .. } => return Some(main.child(self.details_body(cx)).into_any_element()),
            RightDrawer::SkillPreview { body: text, .. } => {
                if text.is_empty() {
                    return Some(
                        main.child(l.text("正在核对技能…", "Checking skill…"))
                            .into_any_element(),
                    );
                }
                let selected = s.skill_key.clone()?;
                main = main
                    .child(
                        div()
                            .text_color(rgba(st.secondary))
                            .text_size(px(12.))
                            .child(l.text(
                                "仅展开可编辑的文字，不运行命令或附带权限。",
                                "Editable text only. No command or permission is applied.",
                            )),
                    )
                    .child(
                        div().child(
                            Button::new("expand-skill-body")
                                .debug_selector(|| "expand-skill-body".into())
                                .primary()
                                .small()
                                .label(l.text("放入主输入框", "Add text to draft"))
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if v.drawer_accepts(&lease) {
                                        v.request_skill_text(Some(selected.clone()), true, cx)
                                    }
                                })),
                        ),
                    );
                body = body.child(crate::conversation_view::replay::selectable_text(
                    "skill-body-preview".into(),
                    text,
                    w,
                    cx,
                ));
            }
            RightDrawer::PreviousSegments { reading: None, .. } => {
                if let Some(error) = &s.archive_error {
                    body = body.child(div().text_color(rgba(st.warning)).child(error.clone()));
                }
                for (n, entry) in s.archives.iter().enumerate().rev() {
                    let id = entry.id.clone();
                    body = body.child(
                        div()
                            .id(("segment", n))
                            .debug_selector(|| "segment-entry".into())
                            .flex_none()
                            .cursor_pointer()
                            .rounded(px(8.))
                            .p(px(10.))
                            .bg(rgba(st.selector_bg))
                            .hover(|r| r.bg(rgba(st.hover)))
                            .child(format!(
                                "{} · {} · {} {}",
                                n + 1,
                                entry.title,
                                entry.count,
                                l.text("条消息", "messages")
                            ))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.drawer_next(events::sequence(), id.clone());
                                if let Some(t) = v.drawer_token() {
                                    v.composer.continuation.archive_error = None;
                                    if v.composer.dispatch(
                                        v.strip_locale,
                                        ComposerRequest::Continuation {
                                            scope: t.scope,
                                            action: Action::OpenArchive { id: id.clone() },
                                        },
                                    ) {
                                        v.composer.continuation.archive_pending.push_back(t);
                                    }
                                    cx.notify();
                                }
                            })),
                    );
                }
            }
            RightDrawer::PreviousSegments { reading: Some(_), .. } => {
                let (rows, partial) = s.archive_body.as_ref()?;
                main = main.child(
                    Button::new("segment-back")
                        .debug_selector(|| "segment-back".into())
                        .small()
                        .ghost()
                        .label(l.text("‹ 返回列表", "‹ Back to list"))
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let RightDrawer::PreviousSegments { reading, .. } =
                                &mut v.composer.drawer.0.borrow_mut().panel
                            {
                                *reading = None;
                            }
                            v.composer.continuation.archive_body = None;
                            cx.notify();
                        })),
                );
                if *partial {
                    body = body.child(l.text("仅展示当时可用的对话文字。", "Only available text is shown."));
                }
                for (n, row) in rows.iter().enumerate() {
                    body = body.child(text_row(n, row, w, cx));
                }
            }
        }
        Some(main.child(body).into_any_element())
    }
}

impl ConversationView {
    #[cfg(test)]
    pub(super) fn aside_editor_for_test(&self) -> &Entity<RenameInput> {
        &self.composer.continuation.aside.as_ref().unwrap().editor
    }

    fn reveal_latest_prompt(&mut self, cx: &mut Context<Self>) {
        use crate::conversation_view::RowAnchor;
        let target = self
            .timeline
            .items()
            .iter()
            .rev()
            .find_map(|item| {
                if !matches!(item.kind, TimelineKind::UserText { .. }) {
                    return None;
                }
                let index = self.anchor_index(&RowAnchor::Live(item.id.clone()))?;
                Some((index, format!("live:{}:{}", item.id.generation, item.sequence)))
            })
            .or_else(|| {
                self.replay
                    .prompts()
                    .into_iter()
                    .rev()
                    .find_map(|(id, _)| Some((self.anchor_index(&RowAnchor::History(id.clone()))?, id)))
            });
        let l = self.strip_locale;
        self.composer.close();
        self.composer.continuation.rewind = target.map(|(index, id)| {
            self.list.scroll_to_reveal_item(index);
            self.set_follow_tail(false);
            id
        });
        self.composer.feedback = Some(
            if self.composer.continuation.rewind.is_some() {
                l.text(
                    "点击消息末尾的铅笔，从这里编辑。",
                    "Click the pencil on a message to edit from there.",
                )
            } else {
                l.text("没有可编辑的问题。", "No prompts to edit.")
            }
            .into(),
        );
        cx.notify();
    }

    pub(crate) fn cancel_marked(
        editor: &Entity<RenameInput>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if editor.read(cx).focus.is_focused(w) && editor.read(cx).composing() {
            editor.update(cx, |e, cx| {
                e.replace_and_mark_text_in_range(None, "", None, w, cx)
            });
            w.prevent_default();
            cx.stop_propagation();
            return true;
        }
        false
    }

    pub(crate) fn cancel_focused_ime(&self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        [
            Some(&self.input.draft),
            self.composer.menu.as_ref().and_then(Menu::search),
            self.composer.feedback_form.as_ref().map(|f| &f.editor),
            self.composer.continuation.aside.as_ref().map(|a| &a.editor),
        ]
        .into_iter()
        .flatten()
        .any(|e| Self::cancel_marked(e, w, cx))
    }

    pub(crate) fn render_right_drawer(
        &self,
        name: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let lease = self.drawer_token()?;
        let host = &self.composer.drawer;
        let width = host.width(w.viewport_size().width.into());
        let (focus, pending) = {
            let mut slot = host.0.borrow_mut();
            (slot.focus.clone()?, std::mem::take(&mut slot.focus_pending))
        };
        let recording = self.voice_active() && self.input.focus.is_focused(w);
        if pending {
            if recording {
                host.0.borrow_mut().recording_focus = true;
            } else {
                w.focus(&focus);
            }
        }
        let slot = host.0.borrow();
        let l = self.strip_locale;
        let (icon, title) = match &slot.panel {
            RightDrawer::Closed => return None,
            RightDrawer::GitDiff { .. } => ("icons/git-branch.svg", l.text("Git 差异", "Git diff")),
            RightDrawer::SkillPreview { title, .. } => ("icons/layers.svg", title.as_str()),
            RightDrawer::Files { .. } => ("icons/folder.svg", l.text("项目文件", "Project files")),
            RightDrawer::Details { .. } if self.composer.inspector.accounts => {
                ("icons/graph-ring.svg", l.text("账号与使用范围", "Account scope"))
            }
            RightDrawer::Details { .. } => ("icons/graph-ring.svg", l.text("会话详情", "Session details")),
            RightDrawer::PreviousSegments { reading, .. } => (
                "icons/history.svg",
                reading
                    .as_deref()
                    .unwrap_or(l.text("旧段记录", "Earlier segments")),
            ),
        };
        let st = ConversationStyle::resolve(&self.skin);
        let body = self.drawer_body(&slot.panel, w, cx)?;
        Some(
            crate::right_drawer::frame(width, &st)
                .track_focus(&focus)
                .on_mouse_down_out(cx.listener(|v, _, _, _| {
                    v.composer.drawer.0.borrow_mut().recording_focus = false;
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _, w, cx| {
                        if v.voice_active() && v.input.focus.is_focused(w) {
                            w.prevent_default();
                            v.composer.drawer.0.borrow_mut().recording_focus = true;
                        } else {
                            w.focus(&focus);
                        }
                        cx.stop_propagation();
                    }),
                )
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .on_key_down(cx.listener(move |v, e: &KeyDownEvent, w, cx| {
                    if !v.drawer_accepts(&lease) {
                        return;
                    }
                    if e.keystroke.key == "escape" {
                        v.dismiss_drawer(cx);
                        w.focus(&v.input.focus);
                        cx.stop_propagation();
                    } else if lease.kind == DrawerKind::GitDiff {
                        v.diff_key(e, w, cx);
                    }
                }))
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .px(px(14.))
                        .h(px(50.))
                        .border_b_1()
                        .border_color(rgba(st.border_l1))
                        .child(
                            svg()
                                .path(icon)
                                .size(px(16.))
                                .flex_none()
                                .text_color(rgba(st.secondary)),
                        )
                        .child(
                            div()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title.to_owned()),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(rgba(st.secondary))
                                .child(name),
                        )
                        .child(
                            Button::new("drawer-close")
                                .small()
                                .ghost()
                                .label(l.text("收起 ⇥", "Collapse ⇥"))
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.dismiss_drawer(cx);
                                    w.focus(&v.input.focus);
                                })),
                        ),
                )
                .child(body)
                .into_any_element(),
        )
    }
}
