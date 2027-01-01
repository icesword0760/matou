//! History actions sit on the relevant message and in the card's existing
//! add menu. They never register synthetic agent commands.
use super::*;
use crate::{
    conversation_style::ConversationStyle, conversation_view::AgentCardAction,
    rename_input::RenameInput,
};
use gpui_component::{
    Sizable, Disableable,
    button::{Button, ButtonVariants},
};
use matou_native_runtime::conversation::{
    TimelineKind,
    continuation::{Action, Archive, Line, Preview, Purpose, Update, AsideIdentity, AsidePhase},
};
use matou_native_runtime::protocol::{DraftAction, DraftSlot, DraftStatus};

#[derive(Default)]
pub(crate) struct State {
    skill_key: Option<Key>,
    skill_verifying: bool,
    skill_error: Option<String>,
    archive_loading_id: Option<String>,
    archive_scroll: ScrollHandle,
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
    asides: Vec<AsideThread>,
    selected_aside: Option<String>,
    aside_tab_scroll: gpui::ScrollHandle,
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

struct AsideThread {
    scroll: gpui::ScrollHandle,
    requests: Entity<ConversationView>,
    requests_focus: FocusHandle,
    identity: AsideIdentity,
    scope: std::rc::Rc<std::cell::Cell<u64>>,
    active: std::rc::Rc<std::cell::Cell<bool>>,
    phase: AsidePhase,
    unread: std::cell::Cell<bool>,
    completed_replies: u64,
    viewing_bottom: std::cell::Cell<bool>,
    revision: std::rc::Rc<std::cell::Cell<u64>>,
    pending_send: Option<(u64, u64, String)>,
    permission: String,
    can_abandon_remote: bool,
    abandon_confirm_generation: Option<u64>,
    worker_established: bool,
    rows: Vec<Line>,
    editor: Entity<RenameInput>,
    error: Option<String>,
}

#[cfg(target_os = "macos")]
mod voice;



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
            "handoff",
            l.text("交接当前现场", "Handoff session"),
            l.text("带走摘要开新卡", "Carry summary to a new card"),
        ),
        (
            "instructions",
            l.text("项目指令", "Project instructions"),
            l.text("查看或编辑指令文件", "View or edit instructions"),
        ),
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
    pub(super) fn focus_main_after_drawer(&mut self) {
        self.composer.continuation.focus = true;
    }

    fn skill_problem(&mut self, message: &'static str, cx: &mut Context<Self>) {
        let s = &mut self.composer.continuation;
        s.skill_verifying = false;
        if self
            .drawer_token()
            .is_some_and(|t| t.kind == DrawerKind::SkillPreview)
        {
            self.composer.continuation.skill_error = Some(message.into());
            self.composer.drawer.notify(cx);
        } else {
            self.composer.feedback = Some(message.into());
        }
        cx.notify();
    }

    pub(super) fn request_skill_text(
        &mut self,
        key: Option<Key>,
        expand: bool,
        cx: &mut Context<Self>,
    ) {
        let l = self.strip_locale;
        let expired = l.text(
            "技能已失效，请关闭预览后重新选择技能。",
            "Skill expired. Close the preview and select it again.",
        );
        let Some(scope) = self.composer.catalog.as_ref().map(|c| c.scope) else {
            self.skill_problem(expired, cx);
            return;
        };
        if self
            .composer
            .continuation
            .skill_read
            .as_ref()
            .is_some_and(|(id, key, _)| {
                key.is_none() || self.drawer_request(DrawerKind::SkillPreview, *id)
            })
        {
            return;
        }
        let skill = if let Some(k) = &key {
            let Some(item) = self.composer.lookup(k).filter(|item| {
                item.kind == Kind::Skill && item.disabled.is_none() && item.source != "mcp"
            }) else {
                self.skill_problem(expired, cx);
                return;
            };
            Some((item.native.clone(), k.version.clone()))
        } else {
            None
        };
        let request_id = events::sequence();
        self.composer.close();
        if !self.composer.dispatch(
            l,
            ComposerRequest::SkillText {
                scope,
                request_id,
                skill,
            },
        ) {
            self.skill_problem(
                l.text(
                    "核对失败，请重试或关闭后重新选择技能。",
                    "Check failed. Retry or select the skill again.",
                ),
                cx,
            );
            return;
        }
        if let Some(k) = &key {
            if expand {
                self.drawer_next(request_id, k.version.clone());
            } else {
                self.open_drawer(DrawerKind::SkillPreview, request_id, k.version.clone(), cx);
                self.composer.continuation.skill_key = Some(k.clone());
            }
        } else {
            self.composer.feedback = Some(
                l.text("正在核对本项目的技能…", "Checking project skills…")
                    .into(),
            );
        }
        let s = &mut self.composer.continuation;
        s.skill_read = Some((request_id, key, expand));
        s.skill_error = None;
        s.skill_verifying = expand;
        self.composer.drawer.notify(cx);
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
            || self
                .composer
                .catalog
                .as_ref()
                .is_none_or(|c| c.scope != scope)
        {
            return;
        }
        let (_, key, expand) = self.composer.continuation.skill_read.take().unwrap();
        let Some(key) = key else {
            self.composer.feedback = Some(
                if body.is_some() {
                    self.composer.request_commands();
                    l.text("当前项目的技能已重新加载。", "Project skills reloaded.")
                } else {
                    l.text(
                        "未能重新加载技能，草稿已保留。",
                        "Skill reload failed. Draft kept.",
                    )
                }
                .into(),
            );
            cx.notify();
            return;
        };
        if !self.drawer_request(DrawerKind::SkillPreview, request_id)
            || self
                .drawer_token()
                .is_none_or(|t| t.source_version != key.version)
            || self.composer.continuation.skill_key.as_ref() != Some(&key)
        {
            return;
        }
        self.composer.continuation.skill_verifying = false;
        let item = self
            .composer
            .lookup(&key)
            .filter(|i| i.kind == Kind::Skill && i.disabled.is_none() && i.source != "mcp");
        let (Some(item), Some(text)) = (item, body.filter(|s| !s.is_empty())) else {
            self.skill_problem(
                l.text(
                    "未能核实技能，请关闭预览后重新选择。",
                    "Could not verify the skill. Close and select it again.",
                ),
                cx,
            );
            return;
        };
        let changed = {
            let mut slot = self.composer.drawer.0.borrow_mut();
            let RightDrawer::SkillPreview {
                title, body, token, ..
            } = &mut slot.panel
            else {
                return;
            };
            if token.source_version != key.version {
                return;
            }
            let changed = *body != text;
            if changed {
                *title = format!("{} · {}", item.native, item.source_label(l));
                body.clone_from(&text);
            }
            changed
        };
        if expand {
            if self.input.composing(cx) {
                self.skill_problem(
                    l.text(
                        "主输入框正在输入法组字，请先完成组字再放入",
                        "Finish composing in the main input first.",
                    ),
                    cx,
                );
                return;
            }
            if changed {
                self.skill_problem(
                    l.text(
                        "技能内容已更新，请核对后重新放入",
                        "Skill changed. Review it before adding again.",
                    ),
                    cx,
                );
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
            self.focus_main_after_drawer();
            self.composer.feedback = Some(
                l.text("正文已放入草稿，尚未发送。", "Added as text. Nothing sent.")
                    .into(),
            );
        }
        self.composer.drawer.notify(cx);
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

    fn aside_cleanup(&mut self, action: Action, cx: &mut Context<Self>) -> bool {
        let target = action.aside_identity().cloned();
        let scope = self.composer.catalog.as_ref().map_or(0, |c| c.scope);
        let sent = self.composer.request.as_ref().is_some_and(|send| send(ComposerRequest::Continuation { scope, action }));
        if !sent {
            if let Some(a) = self.composer.continuation.asides.iter_mut().find(|a| Some(&a.identity) == target.as_ref()) {
                a.error = Some(self.strip_locale.text("清理请求未送达，请重试。", "Cleanup request was not delivered. Retry.").into());
            }
        }
        cx.notify();
        sent
    }

    fn continuity(&mut self, action: Action, cx: &mut Context<Self>) {
        if action.is_aside_cleanup() { self.aside_cleanup(action, cx); return; }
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
        if name == "handoff" {
            if let Some(open) = self.agent_card_action.clone() {
                open(AgentCardAction::Handoff, w, cx);
            }
            return;
        }
        if name == "instructions" {
            if let Some(open) = self.agent_card_action.clone() {
                open(AgentCardAction::ProjectInstructions, w, cx);
            }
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

    pub(crate) fn session_details(
        &mut self,
        title: String,
        workspace: Option<String>,
        limits: Vec<String>,
        accounts: bool,
        related: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.composer.close();
        let token = self.drawer_token();
        let return_snapshot = self
            .composer
            .inspector
            .take_account_return(accounts, token.as_ref());
        self.composer.inspector = super::inspector::Details {
            title,
            workspace,
            limits,
            accounts,
            related,
            return_snapshot,
            ..Default::default()
        };
        self.composer.activity_filter = Default::default();
        self.open_drawer(DrawerKind::Details, events::sequence(), String::new(), cx);
        cx.notify();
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
            {
                self.composer.inspector.pending_return = None;
                self.composer.continuation.deferred = Some(AgentCardAction::AccountScope);
            }
            "config" | "settings" | "provider" | "setup" | "providers" if self.agent_card_action.is_some() =>
                self.composer.continuation.deferred=Some(AgentCardAction::AgentSettings),
            "diagnostics" | "doctor" | "warnings" if self.agent_card_action.is_some()=>
                self.composer.continuation.deferred=Some(AgentCardAction::Diagnostics),
            "restart" | "reload" => self.point(Purpose::Reconnect, None, cx),
            "clear" => self.point(Purpose::Clear, None, cx),
            "fork" | "branch" => self.point(Purpose::Branch, None, cx),
            "side" | "btw" => self.open_asides(cx),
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
        let visible = self.drawer_token().is_some_and(|t| t.kind == DrawerKind::Aside);
        let s = &mut self.composer.continuation;
        match event {
            Update::Preview(preview) => {
                s.restore_files = false;
                s.isolate = false;
                s.preview = Some(preview);
            }
            Update::Reconnected => {
                self.composer.drawer.notify(cx);
                self.input.abort_history_edit(cx);
                s.opening = false;
                self.composer.invalidate_drawer();
                if self.row_count() > 0 {
                    // Keep rendered conversation rows in place during silent reconnect;
                    // the replacement worker's HistoryBinding swaps them atomically.
                    self.replay.disconnected = true;
                } else {
                    self.reset_history();
                }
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
                self.composer.continuation.archive_loading_id = None;
                self.composer.continuation.archive_body = Some((rows, partial));
                if let RightDrawer::PreviousSegments { reading, .. } = &mut self.composer.drawer.0.borrow_mut().panel {
                    *reading = Some(title);
                }
            }
            Update::AsideRequest { identity, frame } => {
                if let Some(aside) = s.asides.iter_mut().find(|a| a.identity == identity) {
                    aside.phase = AsidePhase::WaitingRequest;
                    aside.requests.update(cx, |view, cx| {
                        view.apply(frame, cx);
                        view.set_engine(EngineState::Ready {
                            idle: false, root_running: true, waiting: true, background_tasks: 0,
                        }, cx);
                    });
                }
            }
            Update::AsideSnapshot { identity, phase, rows, permission, error, can_abandon_remote, send_request_id, completed_replies } => {
                let Some(aside) = s.asides.iter_mut().find(|a| a.identity == identity) else { return };
                if let Some(id) = send_request_id
                    && aside.pending_send.as_ref().is_some_and(|p| p.0 == id)
                {
                    let (_, revision, text) = aside.pending_send.take().unwrap();
                    if aside.revision.get() == revision && aside.editor.read(cx).text == text
                        && !aside.editor.read(cx).composing() {
                        aside.editor.update(cx, |e, cx| e.clear(cx));
                    }
                }
                let complete = completed_replies > aside.completed_replies;
                aside.completed_replies = completed_replies;
                if complete && !(visible && s.selected_aside.as_ref() == Some(&identity.aside_id) && aside.viewing_bottom.get()) { aside.unread.set(true); }
                if aside.scroll.max_offset().height + aside.scroll.offset().y <= px(1.) {
                    aside.scroll.scroll_to_bottom();
                }
                aside.rows = rows;
                if phase != AsidePhase::ShutdownUnconfirmed || !can_abandon_remote {
                    aside.abandon_confirm_generation = None;
                }
                aside.worker_established = true;
                aside.phase = phase;
                aside.permission = permission;
                aside.error = error;
                aside.can_abandon_remote = can_abandon_remote;
                if visible && s.selected_aside.as_ref() == Some(&identity.aside_id)
                    && matches!(phase, AsidePhase::Closing | AsidePhase::ShutdownUnconfirmed) {
                    self.composer.drawer.0.borrow_mut().focus_pending = true;
                }
            }
            Update::AsideClosed { identity } => {
                let Some(index) = s.asides.iter().position(|a| a.identity == identity) else { return };
                s.asides.remove(index).active.set(false);
                if s.selected_aside.as_ref() == Some(&identity.aside_id) {
                    s.selected_aside = s.asides.get(index.min(s.asides.len().saturating_sub(1))).map(|a| a.identity.aside_id.clone());
                    s.aside_tab_scroll.scroll_to_item(index.min(s.asides.len().saturating_sub(1)));
                    if visible && let Some(next) = s.selected_aside.clone() {
                        self.drawer_next(events::sequence(), next);
                        self.composer.drawer.0.borrow_mut().focus_pending = true;
                    }
                }
                if self.composer.continuation.asides.is_empty() && self.drawer_token().is_some_and(|t| t.kind == DrawerKind::Aside) {
                    self.dismiss_drawer(cx);
                    self.focus_main_after_drawer();
                }
            }
            Update::AsideError { identity, send_request_id, message } => {
                let Some(aside) = s.asides.iter_mut().find(|a| a.identity == identity) else { return };
                if aside.pending_send.as_ref().is_some_and(|p| Some(p.0) == send_request_id) {
                    aside.pending_send = None;
                    aside.phase = if aside.phase == AsidePhase::Starting && !aside.worker_established { AsidePhase::DraftOnly } else { AsidePhase::Idle };
                }
                aside.error = Some(message);
            }
            Update::Error(error) if !s.archive_pending.is_empty() => {
                let token = s.archive_pending.pop_front().unwrap();
                if !self.drawer_accepts(&token) { return; }
                self.composer.continuation.archive_loading_id = None;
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
        self.composer.drawer.notify(cx);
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
                        // A side-chat branch preview shares the stage with the open drawer.
                        .when(!(branch && self.drawer_token().is_some_and(|t| t.kind == DrawerKind::Aside)),
                            |row| row.justify_end())
                        .child(
                            Button::new("context-dismiss")
                                .debug_selector(|| "context-dismiss".into())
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
            && s.asides.is_empty()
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

    pub(in crate::conversation_view) fn continuation_focus(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(action) = self.composer.continuation.deferred.take()
            && let Some(open) = self.agent_card_action.clone() {
            w.defer(cx, move |w, cx| open(action, w, cx));
        }
        if std::mem::take(&mut self.composer.continuation.focus) { w.focus(&self.input.focus); }
    }
}

#[cfg(not(target_os="macos"))]
impl ConversationView {
    pub(crate) fn voice_bar(&self,_:&mut Context<Self>)->Option<Div>{None}
}

impl ConversationView {
    pub(super) fn read_archive(&mut self, id: &str, cx: &mut Context<Self>) {
        if !matches!(
            &self.composer.drawer.0.borrow().panel,
            RightDrawer::PreviousSegments { reading: None, .. }
        ) {
            return;
        }
        self.drawer_next(events::sequence(), id.to_owned());
        let Some(token) = self.drawer_token() else {
            return;
        };
        let sent = self.composer.dispatch(
            self.strip_locale,
            ComposerRequest::Continuation {
                scope: token.scope,
                action: Action::OpenArchive { id: id.to_owned() },
            },
        );
        let s = &mut self.composer.continuation;
        s.archive_loading_id = sent.then(|| id.to_owned());
        s.archive_error = (!sent).then(|| {
            self.strip_locale
                .text("无法读取，请重试。", "Could not load. Retry.")
                .into()
        });
        if sent {
            s.archive_pending.push_back(token);
        }
        self.composer.drawer.notify(cx);
        cx.notify();
    }

    fn drawer_body(
        &self,
        panel: &RightDrawer,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let lease = self.drawer_token()?;
        let l = self.strip_locale;
        let s = &self.composer.continuation;
        let st = ConversationStyle::resolve(&self.skin);
        let p = crate::right_drawer::DrawerPalette::for_skin(&self.skin);
        let warning = |message: &str| {
            div()
                .flex_none()
                .rounded(px(8.))
                .p(px(9.))
                .text_size(px(12.))
                .line_height(px(18.))
                .bg(rgba(p.warning_bg))
                .text_color(rgba(p.warning_text))
                .child(message.to_owned())
        };
        let empty = |label: &'static str| {
            div()
                .flex_1()
                .flex()
                .justify_center()
                .items_center()
                .text_size(px(13.))
                .text_color(rgba(p.secondary))
                .child(label)
        };
        let mut main = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .p(px(14.))
            .gap(px(10.));
        let mut body = div()
            .id(if s.archive_body.is_some() {
                "drawer-segment-reading"
            } else {
                "drawer-segment-scroll"
            })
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
                        .when(item.user, |r| r.bg(rgba(st.user_bubble)).rounded(px(14.)))
                        .child(crate::conversation_view::replay::selectable_text(
                            format!("segment-{n}").into(),
                            &item.text,
                            w,
                            cx,
                        )),
                )
        };
        match panel {
            RightDrawer::Aside { .. } => return self.aside_body(w, cx),
            RightDrawer::Closed => return None,
            RightDrawer::GitDiff { .. } => return Some(self.diff_panel(cx)),
            RightDrawer::Files { .. } => {
                return Some(self.project_files(w, cx).into_any_element());
            }
            RightDrawer::Details { .. } => return Some(self.details_body(cx).into_any_element()),
            RightDrawer::SkillPreview {
                title, body: text, ..
            } => {
                if let Some(message) = &s.skill_error {
                    main = main.child(warning(message));
                }
                if text.is_empty() {
                    return Some(
                        main.when(s.skill_error.is_none(), |r| {
                            r.child(empty(l.text("正在核对技能…", "Checking skill…")))
                        })
                        .into_any_element(),
                    );
                }
                let selected = s.skill_key.clone()?;
                let copy = text.clone();
                let header = div()
                    .h(px(36.))
                    .px(px(8.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .border_b_1()
                    .border_color(rgba(p.border))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.5))
                            .font_family(if cfg!(windows) { "Consolas" } else { "Menlo" })
                            .child(format!("{title} / SKILL.md")),
                    )
                    .child(
                        Button::new("copy-skill-body")
                            .ghost()
                            .size(px(24.))
                            .p_0()
                            .flex_none()
                            .tooltip(l.text("复制正文", "Copy text"))
                            .child(
                                svg()
                                    .path("icons/copy.svg")
                                    .size(px(14.))
                                    .text_color(rgba(p.secondary)),
                            )
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                            }),
                    )
                    .child(
                        Button::new("expand-skill-body")
                            .debug_selector(|| "expand-skill-body".into())
                            .primary()
                            .small()
                            .flex_none()
                            .disabled(s.skill_verifying)
                            .label(if s.skill_verifying {
                                l.text("正在核对…", "Checking…")
                            } else {
                                l.text("放入主输入框", "Add to draft")
                            })
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if v.drawer_accepts(&lease)
                                    && !v.composer.continuation.skill_verifying
                                {
                                    v.request_skill_text(Some(selected.clone()), true, cx);
                                }
                            })),
                    );
                let notice = div().flex_none().flex().items_start().gap(px(7.)).p(px(9.))
                    .rounded(px(8.)).bg(rgba(p.accent_soft)).text_color(rgba(p.accent))
                    .text_size(px(12.)).line_height(px(18.))
                    .child(svg().path("icons/book-open.svg").text_color(rgba(p.accent)).size(px(15.)).mt(px(2.)).flex_none())
                    .child(div().flex_1().min_w_0().child(l.text(
                        "只读预览 · 仅展开可编辑文字，不运行命令或附带权限",
                        "Read-only preview · Adds editable text without running commands or granting permissions.")));
                let preview = div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .rounded(px(10.))
                    .bg(rgba(p.muted_bg))
                    .border_1()
                    .border_color(rgba(p.border))
                    .child(header)
                    .child(body.p(px(12.)).child(
                        crate::conversation_view::replay::selectable_text(
                            "skill-body-preview".into(),
                            text,
                            w,
                            cx,
                        ),
                    ));
                return Some(main.child(notice).child(preview).into_any_element());
            }
            RightDrawer::PreviousSegments { reading: None, .. } => {
                body = body.track_scroll(&s.archive_scroll);
                if let Some(error) = &s.archive_error {
                    main = main.child(warning(error));
                }
                if s.archives.is_empty() {
                    return Some(
                        main.child(empty(l.text("暂无旧段记录", "No earlier segments")))
                            .into_any_element(),
                    );
                }
                for (n, entry) in s.archives.iter().enumerate().rev() {
                    let id = entry.id.clone();
                    let loading = s.archive_loading_id.as_ref() == Some(&id);
                    let row = div().flex().items_center().justify_between().gap(px(8.));
                    body = body.child(
                        div()
                            .id(("segment", n))
                            .debug_selector(|| "segment-entry".into())
                            .flex_none()
                            .cursor_pointer()
                            .rounded(px(10.))
                            .p(px(12.))
                            .border_1()
                            .border_color(rgba(p.border))
                            .hover(|r| r.bg(rgba(p.muted_bg)))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_size(px(13.))
                                            .child(entry.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .rounded_full()
                                            .flex_none()
                                            .px(px(7.))
                                            .text_size(px(11.))
                                            .bg(rgba(p.muted_bg))
                                            .text_color(rgba(p.secondary))
                                            .child(format!(
                                                "{} {}",
                                                entry.count,
                                                l.text("条", "messages")
                                            )),
                                    ),
                            )
                            .child(
                                row.mt(px(5.))
                                    .text_size(px(12.))
                                    .text_color(rgba(p.secondary))
                                    .child(format!("{} {}", l.text("分段", "Segment"), n + 1))
                                    .child(div().text_color(rgba(p.accent)).child(if loading {
                                        l.text("正在读取…", "Loading…")
                                    } else {
                                        l.text("查看对话 ›", "View conversation ›")
                                    })),
                            )
                            .on_click(cx.listener(move |v, _, _, cx| v.read_archive(&id, cx))),
                    );
                }
            }
            RightDrawer::PreviousSegments {
                reading: Some(_), ..
            } => {
                let (rows, partial) = s.archive_body.as_ref()?;
                main = main.child(
                    div()
                        .h(px(36.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            Button::new("segment-back")
                                .debug_selector(|| "segment-back".into())
                                .small()
                                .ghost()
                                .label(l.text("‹ 返回列表", "‹ Back to list"))
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if !v.drawer_accepts(&lease) {
                                        return;
                                    }
                                    v.drawer_next(events::sequence(), String::new());
                                    if let RightDrawer::PreviousSegments { reading, .. } =
                                        &mut v.composer.drawer.0.borrow_mut().panel
                                    {
                                        *reading = None;
                                    }
                                    v.composer.continuation.archive_body = None;
                                    v.composer.drawer.notify(cx);
                                    cx.notify();
                                })),
                        )
                        .when(*partial, |row| {
                            row.child(
                                div()
                                    .rounded_full()
                                    .px(px(8.))
                                    .text_size(px(11.))
                                    .bg(rgba(p.warning_bg))
                                    .text_color(rgba(p.warning_text))
                                    .child(l.text("节选文字", "Excerpt")),
                            )
                        }),
                );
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
        &self.composer.continuation.asides.iter().find(|a| Some(&a.identity.aside_id) == self.composer.continuation.selected_aside.as_ref()).unwrap().editor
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

        ]
        .into_iter()
        .flatten()
        .chain(self.composer.continuation.asides.iter().map(|a| &a.editor))
        .any(|e| Self::cancel_marked(e, w, cx))
    }

    pub(super) fn step_back_drawer_transient(&mut self, cx: &mut Context<Self>) -> bool {
        match self.drawer_token().map(|t| t.kind) {
            Some(DrawerKind::GitDiff) if self.exit_diff_transient(cx) => {}
            Some(DrawerKind::Files) => {
                return self.close_files_menu(cx) || self.exit_files_directories(cx);
            }
            Some(DrawerKind::Aside) if self.cancel_aside_confirmation() => {}
            _ => return false,
        }
        self.composer.drawer.notify(cx);
        cx.notify();
        true
    }

    fn escape_drawer(&mut self, lease: &DrawerAsyncToken, w: &mut Window, cx: &mut Context<Self>) {
        if self.cancel_focused_ime(w, cx) || !self.drawer_accepts(lease) {
            return;
        }
        if !self.step_back_drawer_transient(cx) {
            self.dismiss_drawer(cx);
            w.focus(&self.input.focus);
        }
        w.prevent_default();
        cx.stop_propagation();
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
        let recording = lease.kind != DrawerKind::Aside
            && self.voice_active()
            && self.input.focus.is_focused(w);
        if pending {
            if recording {
                host.0.borrow_mut().recording_focus = true;
            } else {
                if lease.kind == DrawerKind::Aside {
                    self.focus_selected_aside(w, cx);
                } else {
                    w.focus(&focus);
                }
            }
        }
        let slot = host.0.borrow();
        let l = self.strip_locale;
        let (icon, title) = match &slot.panel {
            RightDrawer::Closed => return None,
            RightDrawer::Aside { .. } => ("icons/layers.svg", l.text("临时旁聊", "Side chats")),
            RightDrawer::GitDiff { .. } => ("icons/git-branch.svg", l.text("Git 差异", "Git diff")),
            RightDrawer::SkillPreview { title, .. } => ("icons/layers.svg", title.as_str()),
            RightDrawer::Files { .. } => ("icons/folder.svg", l.text("项目文件", "Project files")),
            RightDrawer::Details { .. } if self.composer.inspector.accounts => (
                "icons/graph-ring.svg",
                l.text("账号与使用范围", "Account scope"),
            ),
            RightDrawer::Details { .. } => (
                "icons/graph-ring.svg",
                l.text("会话详情", "Session details"),
            ),
            RightDrawer::PreviousSegments { reading, .. } => (
                "icons/history.svg",
                reading
                    .as_deref()
                    .unwrap_or(l.text("旧段记录", "Earlier segments")),
            ),
        };
        let st = ConversationStyle::resolve(&self.skin);
        let body = self.drawer_body(&slot.panel, w, cx)?;
        let palette = crate::right_drawer::DrawerPalette::for_skin(&self.skin);
        let header = if lease.kind == DrawerKind::Aside {
            self.aside_tabs(cx)
        } else {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    svg()
                        .path(icon)
                        .size(px(15.))
                        .flex_none()
                        .text_color(rgba(palette.secondary)),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .min_w_0()
                        .max_w(relative(0.43))
                        .truncate()
                        .rounded_full()
                        .bg(rgba(palette.muted_bg))
                        .px(px(7.))
                        .text_size(px(11.))
                        .line_height(px(20.))
                        .text_color(rgba(palette.secondary))
                        .child(name),
                )
                .into_any_element()
        };
        let is_files_drawer = lease.kind == DrawerKind::Files;
        Some(
            crate::right_drawer::frame(width, &st)
                .text_color(rgba(palette.text))
                .track_focus(&focus)
                .on_mouse_down_out(cx.listener(|v, _, _, _| {
                    v.composer.drawer.0.borrow_mut().recording_focus = false;
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _, w, cx| {
                        if v.drawer_token()
                            .is_some_and(|t| t.kind == DrawerKind::Aside)
                        {
                            // Preserve the nested editor or approval control focus.
                        } else if v.voice_active() && v.input.focus.is_focused(w) {
                            w.prevent_default();
                            v.composer.drawer.0.borrow_mut().recording_focus = true;
                        } else {
                            w.focus(&focus);
                        }
                        cx.stop_propagation();
                    }),
                )
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .capture_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                    if v.drawer_token()
                        .is_some_and(|t| t.kind == DrawerKind::Aside)
                    {
                        v.aside_tab_key(e, w, cx);
                    }
                }))
                .on_key_down(cx.listener(move |v, e: &KeyDownEvent, w, cx| {
                    if !v.drawer_accepts(&lease) {
                        return;
                    }
                    if e.keystroke.key == "escape" {
                        v.escape_drawer(&lease, w, cx);
                    } else if lease.kind == DrawerKind::GitDiff {
                        v.diff_key(e, w, cx);
                    }
                }))
                .relative()
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(12.))
                        .h(px(48.))
                        .border_b_1()
                        .border_color(rgba(palette.border))
                        .child(header)
                        .when(is_files_drawer, |d| {
                            d.children(self.files_header_menu_button(cx))
                        })
                        .child(
                            Button::new("drawer-close")
                                .debug_selector(|| "drawer-close".into())
                                .ghost()
                                .flex_none()
                                .size(px(28.))
                                .p_0()
                                .rounded(px(7.))
                                .tooltip(l.text("收起抽屉 (Esc)", "Close drawer (Esc)"))
                                .child(
                                    svg()
                                        .path("icons/x.svg")
                                        .size(px(15.))
                                        .text_color(rgba(palette.secondary)),
                                )
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.dismiss_drawer(cx);
                                    w.focus(&v.input.focus);
                                })),
                        ),
                )
                .child(body)
                .when(is_files_drawer, |d| {
                    d.children(self.files_header_menu_popover(cx))
                })
                .into_any_element(),
        )
    }

}

impl State {
    pub(super) fn reset_drawer_page(&mut self) {
        // Archive replies have no id. Keep every FIFO position until its reply arrives.
        self.archive_loading_id = None;
        self.archive_error = None;
        self.archive_body = None;
        self.skill_key = None;
        self.skill_error = None;
        self.skill_verifying = false;
        if self.skill_read.as_ref().is_some_and(|(_, key, _)| key.is_some()) {
            self.skill_read = None;
        }
    }

    pub(super) fn rebind_asides(&mut self, scope: u64) {
        for aside in &self.asides { aside.scope.set(scope); }
    }

    pub(in crate::conversation_view) fn clear_asides(&mut self) {
        for aside in &self.asides { aside.active.set(false); }
        self.asides.clear();
        self.selected_aside = None;
    }
}

impl ConversationView {
    fn selected_aside(&self) -> Option<&AsideThread> {
        let s = &self.composer.continuation;
        s.asides
            .iter()
            .find(|a| Some(&a.identity.aside_id) == s.selected_aside.as_ref())
    }

    pub(crate) fn open_asides(&mut self, cx: &mut Context<Self>) {
        if self.composer.continuation.asides.is_empty() {
            self.new_aside(cx);
        }
        let priority = self
            .composer
            .continuation
            .asides
            .iter()
            .min_by_key(|a| {
                if a.phase == AsidePhase::ShutdownUnconfirmed {
                    0
                } else if a.phase == AsidePhase::WaitingRequest {
                    1
                } else if a.unread.get() {
                    2
                } else {
                    3
                }
            })
            .filter(|a| {
                a.phase == AsidePhase::ShutdownUnconfirmed
                    || a.phase == AsidePhase::WaitingRequest
                    || a.unread.get()
            })
            .map(|a| a.identity.aside_id.clone());
        if priority.is_some() {
            self.composer.continuation.selected_aside = priority;
        }
        self.composer.close();
        let version = self
            .composer
            .continuation
            .selected_aside
            .clone()
            .unwrap_or_default();
        if let Some(index) = self.composer.continuation.asides.iter().position(|a| a.identity.aside_id == version) {
            self.composer.continuation.aside_tab_scroll.scroll_to_item(index);
        }
        self.open_drawer(DrawerKind::Aside, events::sequence(), version, cx);
    }

    fn new_aside(&mut self, cx: &mut Context<Self>) {
        if self.composer.continuation.asides.len() >= 5 {
            return;
        }
        let identity = AsideIdentity {
            parent_card_id: self
                .composer
                .card
                .clone()
                .or_else(|| self.composer.drawer_card.clone())
                .unwrap_or_default(),
            parent_generation: self.drawer_session.as_ref().map_or(0, |s| s.0),
            aside_id: format!("aside-{}-{}", self.composer.connection, events::sequence()),
            worker_generation: events::sequence(),
        };
        let editor = cx.new(|cx| {
            let mut e = RenameInput::instructions(String::new(), cx.focus_handle(), cx);
            e.set_composer_skin(&self.skin);
            e.set_inline_document_layout(px(8.));
            e.set_document_typography(px(14.), px(22.));
            e
        });
        let revision = std::rc::Rc::new(std::cell::Cell::new(0u64));
        let marker = revision.clone();
        cx.subscribe(
            &editor,
            move |_, _, e: &crate::rename_input::RenameInputEvent, _| {
                if matches!(e, crate::rename_input::RenameInputEvent::Changed) {
                    marker.set(marker.get().wrapping_add(1));
                }
            },
        )
        .detach();
        let (provider, skin, locale) = (self.provider, self.skin.clone(), self.strip_locale);
        let sender = self.composer.request.clone();
        let scope = self.composer.catalog.as_ref().map_or(0, |c| c.scope);
        let scope = std::rc::Rc::new(std::cell::Cell::new(scope));
        let request_scope = scope.clone();
        let active = std::rc::Rc::new(std::cell::Cell::new(true));
        let request_active = active.clone();
        let target = identity.clone();
        let requests = cx.new(move |cx| {
            use matou_native_runtime::conversation::WorkerCommand;
            let mut nested = ConversationView::new(skin, cx);
            nested.requests_only = true;
            nested.strip_locale = locale;
            nested.configure_provider(provider);
            nested.send_command = Some(Arc::new(move |command| {
                if !request_active.get() { return false; }
                let identity = target.clone();
                let action = match command {
                    WorkerCommand::AnswerApproval {
                        meta,
                        request_id,
                        decision,
                    } => Action::AsideApprove {
                        identity,
                        meta,
                        request_id,
                        decision,
                    },
                    WorkerCommand::AnswerQuestion {
                        meta,
                        request_id,
                        answers,
                    } => Action::AsideAnswer {
                        identity,
                        meta,
                        request_id,
                        answers,
                    },
                    WorkerCommand::CancelQuestion { meta, request_id } => Action::AsideCancel {
                        identity,
                        meta,
                        request_id,
                    },
                    _ => return false,
                };
                sender
                    .as_ref()
                    .is_some_and(|send| send(ComposerRequest::Continuation { scope: request_scope.get(), action }))
            }));
            nested
        });
        let s = &mut self.composer.continuation;
        s.selected_aside = Some(identity.aside_id.clone());
        s.asides.push(AsideThread {
            identity,
            scope,
            active,
            phase: AsidePhase::DraftOnly,
            unread: std::cell::Cell::new(false),
            completed_replies: 0,
            viewing_bottom: std::cell::Cell::new(false),
            revision,
            pending_send: None,
            permission: locale
                .text(
                    "尚未连接 · 权限待核对",
                    "Not connected · Permission unverified",
                )
                .into(),
            can_abandon_remote: false,
            abandon_confirm_generation: None,
            worker_established: false,
            scroll: gpui::ScrollHandle::new(),
            requests,
            requests_focus: cx.focus_handle(),
            rows: vec![],
            editor,
            error: None,
        });
        s.aside_tab_scroll.scroll_to_item(s.asides.len() - 1);
        if self
            .drawer_token()
            .is_some_and(|t| t.kind == DrawerKind::Aside)
        {
            self.drawer_next(
                events::sequence(),
                self.composer.continuation.selected_aside.clone().unwrap(),
            );
        }
        cx.notify();
    }

    fn aside_send(&mut self, cx: &mut Context<Self>) {
        let Some(a) = self.selected_aside() else {
            return;
        };
        let editor = a.editor.read(cx);
        if editor.composing()
            || editor.text.trim().is_empty()
            || a.pending_send.is_some()
            || !matches!(a.phase, AsidePhase::DraftOnly | AsidePhase::Idle)
        {
            return;
        }
        let (identity, text, revision, fresh) = (
            a.identity.clone(),
            editor.text.clone(),
            a.revision.get(),
            a.phase == AsidePhase::DraftOnly,
        );
        let send_request_id = events::sequence();
        let action = if fresh {
            Action::CreateAside {
                identity: identity.clone(),
                request_id: events::sequence(),
                send_request_id,
                text: text.clone(),
            }
        } else {
            Action::Ask {
                identity: identity.clone(),
                send_request_id,
                text: text.clone(),
            }
        };
        let Some(scope) = self.composer.catalog.as_ref().map(|c| c.scope) else {
            return;
        };
        if self.composer.dispatch(
            self.strip_locale,
            ComposerRequest::Continuation { scope, action },
        ) {
            let a = self
                .composer
                .continuation
                .asides
                .iter_mut()
                .find(|a| a.identity == identity)
                .unwrap();
            a.pending_send = Some((send_request_id, revision, text));
            a.phase = if fresh {
                AsidePhase::Starting
            } else {
                AsidePhase::Running
            };
            a.error = None;
        }
        cx.notify();
    }

    fn close_aside(&mut self, identity: AsideIdentity, cx: &mut Context<Self>) {
        let Some(a) = self
            .composer
            .continuation
            .asides
            .iter_mut()
            .find(|a| a.identity == identity)
        else {
            return;
        };
        if a.phase == AsidePhase::DraftOnly {
            self.receive_continuation(Update::AsideClosed { identity }, cx);
            return;
        }
        if !self.aside_cleanup(Action::CloseAside { identity: identity.clone() }, cx) { return; }
        if let Some(a) = self.composer.continuation.asides.iter_mut().find(|a| a.identity == identity) {
            a.phase = AsidePhase::Closing;
            a.active.set(false);
        }
        if self.drawer_token().is_some_and(|t| t.kind == DrawerKind::Aside) {
            self.composer.drawer.0.borrow_mut().focus_pending = true;
        }
        // Retain the recovery surface until runtime confirms the close.
        cx.notify();
    }

    pub(crate) fn aside_badge(
        &self,
        cx: &App,
    ) -> Option<(usize, crate::right_drawer::AsideStatus)> {
        use crate::right_drawer::AsideStatus as S;
        let rows = &self.composer.continuation.asides;
        if rows.is_empty() {
            return None;
        }
        let status = if rows
            .iter()
            .any(|a| a.phase == AsidePhase::ShutdownUnconfirmed)
        {
            S::Unconfirmed
        } else if rows.iter().any(|a| {
            a.phase == AsidePhase::WaitingRequest || a.requests.read(cx).pinned_request.is_some()
        }) {
            S::Waiting
        } else if rows.iter().any(|a| a.unread.get()) {
            S::Unread
        } else if rows.iter().any(|a| {
            matches!(
                a.phase,
                AsidePhase::Starting | AsidePhase::Running | AsidePhase::Closing
            )
        }) {
            S::Running
        } else if self
            .drawer_token()
            .is_some_and(|t| t.kind == DrawerKind::Aside)
        {
            S::Selected
        } else {
            S::Read
        };
        Some((rows.len(), status))
    }

    pub(super) fn aside_bring_back(
        &mut self,
        lease: &DrawerAsyncToken,
        answer: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if lease.kind != DrawerKind::Aside
            || !self.drawer_accepts(lease)
            || self.input.composing(cx)
        {
            return false;
        }
        self.input
            .draft
            .update(cx, |e, cx| e.append_conversation_text(answer, cx));
        self.dismiss_drawer(cx);
        true
    }

    pub(super) fn refresh_aside_skins(&self, cx: &mut Context<Self>) {
        for a in &self.composer.continuation.asides {
            a.editor
                .update(cx, |editor, _| editor.set_composer_skin(&self.skin));
            a.requests
                .update(cx, |view, cx| view.set_skin(self.skin.clone(), cx));
        }
    }

    pub(super) fn cancel_aside_confirmation(&mut self) -> bool {
        let generation = self.drawer_token().map(|t| t.drawer_generation);
        let mut cancelled = false;
        for a in &mut self.composer.continuation.asides {
            cancelled |= a.abandon_confirm_generation.is_some()
                && a.abandon_confirm_generation == generation;
            a.abandon_confirm_generation = None;
        }
        cancelled
    }

    pub(super) fn focus_selected_aside(&self, w: &mut Window, cx: &App) {
        if let Some(a) = self.selected_aside()
            && !matches!(
                a.phase,
                AsidePhase::Closing | AsidePhase::ShutdownUnconfirmed
            )
        {
            w.focus(&a.editor.read(cx).focus);
        } else if let Some(focus) = &self.composer.drawer.0.borrow().focus {
            w.focus(focus);
        }
    }

    fn select_aside(&mut self, id: String, w: &mut Window, cx: &mut Context<Self>) {
        self.cancel_aside_confirmation();
        self.composer.continuation.selected_aside = Some(id.clone());
        self.drawer_next(events::sequence(), id);
        for a in &self.composer.continuation.asides {
            a.viewing_bottom.set(false);
        }
        if let Some(index) = self.composer.continuation.asides.iter().position(|a| {
            Some(&a.identity.aside_id) == self.composer.continuation.selected_aside.as_ref()
        }) {
            self.composer
                .continuation
                .aside_tab_scroll
                .scroll_to_item(index);
        }
        self.focus_selected_aside(w, cx);
        cx.notify();
    }

    pub(super) fn aside_tab_key(
        &mut self,
        e: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if e.keystroke.key != "tab" || !e.keystroke.modifiers.control {
            return false;
        }
        let s = &self.composer.continuation;
        if s.asides.is_empty() {
            return false;
        }
        let current = s
            .asides
            .iter()
            .position(|a| Some(&a.identity.aside_id) == s.selected_aside.as_ref())
            .unwrap_or(0);
        let next = if e.keystroke.modifiers.shift {
            (current + s.asides.len() - 1) % s.asides.len()
        } else {
            (current + 1) % s.asides.len()
        };
        self.select_aside(s.asides[next].identity.aside_id.clone(), w, cx);
        w.prevent_default();
        cx.stop_propagation();
        true
    }

    pub(super) fn aside_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let s = &self.composer.continuation;
        let l = self.strip_locale;
        let p = crate::right_drawer::DrawerPalette::for_skin(&self.skin);
        let mut tabs = div()
            .id("aside-tabs")
            .debug_selector(|| "aside-tabs".into())
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_x_scroll()
            .track_scroll(&s.aside_tab_scroll)
            .flex()
            .items_center()
            .gap(px(4.));
        for (n, tab) in s.asides.iter().enumerate() {
            let id = tab.identity.aside_id.clone();
            let identity = tab.identity.clone();
            let selected = Some(&id) == s.selected_aside.as_ref();
            let title = tab
                .rows
                .iter()
                .find(|r| r.user)
                .map(|r| {
                    r.text
                        .chars()
                        .take(64)
                        .collect::<String>()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| format!("{} {}", l.text("旁聊", "Chat"), n + 1));
            tabs = tabs.child(
                div()
                    .id(("aside-tab", n))
                    .debug_selector(move || format!("aside-tab-{n}"))
                    .flex_none()
                    .h(px(28.))
                    .px(px(8.))
                    .rounded(px(7.))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .text_size(px(12.))
                    .text_color(rgba(if selected { p.accent } else { p.secondary }))
                    .when(selected, |d| d.bg(rgba(p.accent_soft)))
                    .hover(|d| d.bg(rgba(p.muted_bg)))
                    .cursor_pointer()
                    .when(tab.unread.get(), |d| {
                        d.child(
                            div()
                                .flex_none()
                                .size(px(6.))
                                .rounded_full()
                                .bg(rgba(p.accent)),
                        )
                    })
                    .child(div().max_w(px(108.)).truncate().child(title))
                    .child(
                        div()
                            .id(("aside-close", n))
                            .debug_selector(move || format!("aside-close-{n}"))
                            .flex_none()
                            .size(px(16.))
                            .rounded(px(4.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child("×")
                            .hover(|d| d.bg(rgba(p.muted_bg)))
                            .on_click(cx.listener(move |v, _, w, cx| {
                                cx.stop_propagation();
                                v.close_aside(identity.clone(), cx);
                                if v.drawer_token().is_none() {
                                    w.focus(&v.input.focus);
                                } else {
                                    v.focus_selected_aside(w, cx);
                                }
                            })),
                    )
                    .on_click(cx.listener(move |v, _, w, cx| v.select_aside(id.clone(), w, cx))),
            );
        }
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .gap(px(5.))
            .child(tabs)
            .child(
                Button::new("aside-add")
                    .debug_selector(|| "aside-add".into())
                    .ghost()
                    .small()
                    .flex_none()
                    .w(px(26.))
                    .h(px(26.))
                    .label("+")
                    .disabled(s.asides.len() >= 5)
                    .tooltip(l.text(
                        "每卡最多 5 个标签，全应用最多 8 个存活旁聊",
                        "Up to 5 tabs per card, 8 live chats per app",
                    ))
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.cancel_aside_confirmation();
                        v.new_aside(cx);
                        if let Some(index) = v.composer.continuation.asides.len().checked_sub(1) {
                            v.composer
                                .continuation
                                .aside_tab_scroll
                                .scroll_to_item(index);
                        }
                        v.focus_selected_aside(w, cx);
                    })),
            )
            .into_any_element()
    }

    fn aside_body(&self, w: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let token = self.drawer_token()?;
        let s = &self.composer.continuation;
        let l = self.strip_locale;
        let st = ConversationStyle::resolve(&self.skin);
        let p = crate::right_drawer::DrawerPalette::for_skin(&self.skin);
        let a = self.selected_aside()?;
        let bottom = a.scroll.max_offset().height + a.scroll.offset().y <= px(1.);
        a.viewing_bottom.set(
            bottom
                && (a.editor.read(cx).focus.is_focused(w)
                    || a.requests_focus.contains_focused(w, cx)),
        );
        if a.viewing_bottom.get() && a.unread.replace(false) {
            self.composer.drawer.notify(cx);
        }
        let mut body = div()
            .id("aside-scroll")
            .debug_selector(|| "aside-scroll".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&a.scroll)
            .flex()
            .flex_col()
            .gap(px(14.))
            .px(px(14.))
            .py(px(14.))
            .text_color(rgba(p.text));
        if a.phase == AsidePhase::DraftOnly && a.rows.is_empty() {
            body = body.child(div().id("aside-empty").debug_selector(|| "aside-empty".into())
                .flex_none().mt(px(28.)).p(px(14.)).rounded(px(12.)).bg(rgba(p.muted_bg)).flex().flex_col().gap(px(6.))
                .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).child(l.text("开始一段独立旁聊", "Start a side chat")))
                .child(div().text_size(px(12.)).line_height(px(18.)).text_color(rgba(p.secondary)).child(l.text(
                    "带入主会话已完成内容进行快速追问，回答不会干扰主任务；关闭标签或重启应用后自动清除。服务商可能保留原始日志。",
                    "Ask about completed main-chat context without interrupting the task. Tabs clear when closed or after quitting. Providers may retain logs."))));
        }
        for (n, row) in a.rows.iter().enumerate() {
            let text = crate::conversation_view::replay::selectable_text(
                format!("aside-line-{n}").into(),
                &row.text,
                w,
                cx,
            );
            body = body.child(
                div()
                    .flex_none()
                    .w_full()
                    .flex()
                    .when(row.user, |d| d.justify_end())
                    .child(
                        div()
                            .min_w_0()
                            .max_w(relative(1.))
                            .when(!row.user, |d| d.flex_1())
                            .when(row.user, |d| {
                                d.max_w(relative(0.86))
                                    .px(px(12.))
                                    .py(px(8.))
                                    .bg(rgba(st.user_bubble))
                                    .rounded(px(14.))
                            })
                            .child(text),
                    ),
            );
            if !row.user {
                let answer = row.text.clone();
                let lease = token.clone();
                body = body.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            Button::new(("bring-back", n))
                                .debug_selector(move || format!("bring-back-{n}"))
                                .ghost()
                                .small()
                                .label(l.text("带回主输入框 ↵", "Add to main draft ↵"))
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    if v.aside_bring_back(&lease, &answer, cx) {
                                        w.focus(&v.input.focus);
                                    }
                                })),
                        ),
                );
            }
        }
        if let Some(error) = &a.error {
            body = body.child(
                div()
                    .flex_none()
                    .p(px(8.))
                    .rounded(px(7.))
                    .bg(rgba(p.warning_bg))
                    .text_color(rgba(p.warning_text))
                    .child(error.clone()),
            );
        }
        let mut main = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(8.))
            .child(body);
        if s.asides.len() >= 5
            || a.error.as_ref().is_some_and(|e| {
                matches!(
                    e.as_str(),
                    "每张卡片最多 5 个旁聊标签，请先关闭不用的标签。"
                        | "最多同时运行 8 个旁聊，请先关闭不用的旁聊并确认退出。"
                )
            })
        {
            main = main.child(
                div()
                    .mx(px(12.))
                    .p(px(8.))
                    .rounded(px(7.))
                    .bg(rgba(p.warning_bg))
                    .text_size(px(12.))
                    .text_color(rgba(p.warning_text))
                    .child(l.text(
                        "每卡最多 5 个标签；全应用最多 8 个存活旁聊。请先关闭不用的旁聊。",
                        "Up to 5 tabs per card and 8 live chats per app. Close unused chats first.",
                    )),
            );
        }
        if a.requests.read(cx).pinned_request.is_some() {
            main = main.child(
                div()
                    .track_focus(&a.requests_focus)
                    .max_h(relative(0.6))
                    .min_h_0()
                    .child(a.requests.clone()),
            );
        }
        if a.phase == AsidePhase::Closing {
            main = main.child(
                div()
                    .id("aside-closing")
                    .debug_selector(|| "aside-closing".into())
                    .min_h(px(96.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(24.))
                    .text_color(rgba(p.secondary))
                    .child(l.text("正在关闭旁聊…", "Closing side chat…")),
            );
        } else if a.phase == AsidePhase::ShutdownUnconfirmed {
            let identity = a.identity.clone();
            main = main.child(
                Button::new("aside-reclaim")
                    .debug_selector(|| "aside-reclaim".into())
                    .ghost()
                    .small()
                    .label(l.text("重试强制清理", "Retry force cleanup"))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.cancel_aside_confirmation();
                        v.continuity(
                            Action::ForceReclaim {
                                identity: identity.clone(),
                            },
                            cx,
                        );
                    })),
            );
            if a.can_abandon_remote {
                let identity = a.identity.clone();
                let lease = token.clone();
                let confirmed = a.abandon_confirm_generation == Some(token.drawer_generation);
                main = main
                    .child(
                        div()
                            .mx(px(12.))
                            .p(px(10.))
                            .rounded(px(8.))
                            .bg(rgba(p.warning_bg))
                            .text_color(rgba(p.warning_text))
                            .text_size(px(12.))
                            .child(l.text(
                                "本地连接已断开，远端进程可能尚未结束。",
                                "Local connection closed; remote work may still be running.",
                            )),
                    )
                    .child(
                        Button::new("aside-abandon")
                            .debug_selector(|| "aside-abandon".into())
                            .ghost()
                            .small()
                            .label(if confirmed {
                                l.text("确认放弃远端跟踪", "Confirm abandon remote tracking")
                            } else {
                                l.text(
                                    "强制放弃远端跟踪并释放本地名额…",
                                    "Abandon remote tracking…",
                                )
                            })
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if !v.drawer_accepts(&lease) {
                                    return;
                                }
                                let still_confirmed = v.selected_aside().is_some_and(|a| {
                                    a.identity == identity
                                        && a.abandon_confirm_generation
                                            == Some(lease.drawer_generation)
                                });
                                if still_confirmed {
                                    v.continuity(
                                        Action::AbandonRemote {
                                            identity: identity.clone(),
                                        },
                                        cx,
                                    );
                                } else if let Some(a) = v
                                    .composer
                                    .continuation
                                    .asides
                                    .iter_mut()
                                    .find(|a| a.identity == identity)
                                {
                                    a.abandon_confirm_generation = Some(lease.drawer_generation);
                                    cx.notify();
                                }
                            })),
                    );
                if confirmed {
                    main = main.child(
                        Button::new("aside-abandon-cancel")
                            .debug_selector(|| "aside-abandon-cancel".into())
                            .ghost()
                            .small()
                            .label(l.text("取消", "Cancel"))
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.cancel_aside_confirmation();
                                cx.notify();
                            })),
                    );
                }
            }
        } else {
            let busy = matches!(
                a.phase,
                AsidePhase::Starting | AsidePhase::Running | AsidePhase::WaitingRequest
            );
            let identity = a.identity.clone();
            let lease = token.clone();
            let mut toolbar = div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(
                            div()
                                .flex_none()
                                .size(px(5.))
                                .rounded_full()
                                .bg(rgba(p.warning_text)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.))
                                .text_color(rgba(p.secondary))
                                .child(if a.permission.trim().is_empty() {
                                    l.text(
                                        "临时会话 · Enter 发送",
                                        "Temporary chat · Enter to send",
                                    )
                                    .to_owned()
                                } else {
                                    a.permission.clone()
                                }),
                        ),
                );
            if !busy && a.rows.last().is_some_and(|r| !r.user) {
                let identity = a.identity.clone();
                toolbar = toolbar.child(
                    Button::new("side-keep")
                        .debug_selector(|| "side-keep".into())
                        .ghost()
                        .small()
                        .flex_none()
                        .rounded_full()
                        .border_1()
                        .border_color(rgba(p.border))
                        .label(l.text("保留为分支", "Keep as branch"))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.continuity(
                                Action::KeepAside {
                                    identity: identity.clone(),
                                },
                                cx,
                            )
                        })),
                );
            }
            toolbar = toolbar.child(
                div()
                    .id("side-send")
                    .debug_selector(|| "side-send".into())
                    .flex_none()
                    .size(px(28.))
                    .rounded_full()
                    .bg(rgba(if busy { p.warning_text } else { p.accent }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .child(
                        svg()
                            .path(if busy {
                                "icons/pause.svg"
                            } else {
                                "icons/arrow-up.svg"
                            })
                            .size(px(14.))
                            .text_color(rgba(if busy { p.on_warning } else { p.on_accent })),
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if busy {
                            v.continuity(
                                Action::StopAside {
                                    identity: identity.clone(),
                                },
                                cx,
                            );
                        } else {
                            v.aside_send(cx);
                        }
                    })),
            );
            main = main.child(
                div()
                    .flex_none()
                    .mx(px(12.))
                    .mb(px(12.))
                    .rounded(px(14.))
                    .bg(rgba(st.input_bg))
                    .border_1()
                    .border_color(rgba(p.border))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .pb(px(8.))
                    .child(
                        div()
                            .debug_selector(|| "aside-editor-area".into())
                            .min_h(px(46.))
                            .max_h(px(120.))
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(a.editor.clone())
                            .capture_key_down(cx.listener(move |v, e: &KeyDownEvent, w, cx| {
                                if e.keystroke.key == "escape" {
                                    v.escape_drawer(&lease, w, cx);
                                    return;
                                }
                                if e.keystroke.key == "enter"
                                    && !e.keystroke.modifiers.shift
                                    && v.selected_aside()
                                        .is_some_and(|a| !a.editor.read(cx).composing())
                                {
                                    v.aside_send(cx);
                                    w.prevent_default();
                                    cx.stop_propagation();
                                }
                            })),
                    )
                    .child(div().px(px(10.)).child(toolbar)),
            );
        }
        Some(main.into_any_element())
    }
}

#[cfg(test)]
impl ConversationView {
    pub(super) fn aside_confirming_for_test(&self) -> bool {
        self.drawer_token().is_some_and(|t| self.selected_aside().is_some_and(|a|
            a.abandon_confirm_generation == Some(t.drawer_generation)))
    }

    pub(super) fn aside_preview_for_test(&self) -> bool {
        self.composer.continuation.preview.is_some()
    }

    pub(super) fn aside_test_ids(&self) -> Vec<AsideIdentity> {
        self.composer
            .continuation
            .asides
            .iter()
            .map(|a| a.identity.clone())
            .collect()
    }
    pub(super) fn aside_test_add(&mut self, cx: &mut Context<Self>) {
        self.new_aside(cx);
    }
    pub(super) fn aside_test_close(&mut self, identity: AsideIdentity, cx: &mut Context<Self>) { self.close_aside(identity, cx); }
    pub(super) fn aside_test_send(&mut self, cx: &mut Context<Self>) {
        self.aside_send(cx);
    }
    pub(super) fn aside_test_requests(&self) -> Vec<Entity<ConversationView>> {
        self.composer
            .continuation
            .asides
            .iter()
            .map(|a| a.requests.clone())
            .collect()
    }
}

#[cfg(test)]
impl State {
    pub(super) fn skill_status(&self) -> (bool, Option<&str>, bool) {
        (self.skill_verifying, self.skill_error.as_deref(), self.focus)
    }

    pub(super) fn archive_status(&self) -> (usize, Option<&str>, Option<&str>, ScrollHandle) {
        (self.archive_pending.len(), self.archive_loading_id.as_deref(),
         self.archive_error.as_deref(), self.archive_scroll.clone())
    }
}
