//! Shared connection directory and independent main-session choices.
//! Claude uses the existing assignment, search and compaction editors.
use super::*;

const TABS: [(&str, &str, &str); 4] = [
    ("claude-code", "Claude Code", "anthropic-messages"),
    ("antigravity", "Antigravity", "gemini"),
    ("codex", "Codex", "openai-responses"),
    ("dsh", "DSH", "openai-completions"),
];

pub(super) struct Removal {
    row: Value,
    opener: FocusHandle,
    pub(super) error: Option<String>,
}

#[derive(Default)]
pub(super) struct Panel {
    pub(super) removal: Option<Removal>,
    pub(super) claude_account: Option<String>,
    pub(super) tab: usize,
    pub(super) toast: Option<(String, gpui::Task<()>)>,
    pub(super) account_open: bool,
    sources: SourceDrafts,
    picker: Option<(Field, usize)>,
    bounds: Rc<RefCell<[Option<Bounds<Pixels>>; 7]>>,
    scroll: ScrollHandle,
    buttons: std::collections::HashMap<String, FocusHandle>,
    catalogs: std::collections::HashMap<String, (Entity<RenameInput>, Entity<RenameInput>)>,

    editing: HashMap<String, Value>,
    submitted: Option<(String, Vec<Value>)>,
    windows: HashMap<&'static str, WindowEdit>,
    error: Option<&'static str>,
}

struct WindowEdit {
    input: Entity<RenameInput>,
    _changes: Subscription,
}

impl WindowEdit {
    fn tokens(&self, cx: &App) -> Option<u64> {
        let field = self.input.read(cx);
        if field.composing() {
            return None;
        }
        field
            .text
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
    }
}

fn window_options(
    agent: &str,
    limit: u64,
    current: Option<u64>,
    l: InterfaceLocale,
) -> Vec<(String, Value)> {
    if agent == "antigravity" {
        let mut options = vec![(l.text("模型默认", "Model default").into(), Value::Null)];
        for (label, n) in [
            ("128K", 128_000),
            ("256K", 256_000),
            ("512K", 512_000),
            ("1M", 1_000_000),
        ] {
            if n <= limit {
                options.push((label.into(), json!(n)));
            }
        }
        return options;
    }
    let native = if agent == "dsh" {
        l.text("型号上限", "Model limit")
    } else {
        l.text("跟随原生", "Native")
    };
    let mut options = vec![(native.to_owned(), Value::Null)];
    for n in [128_000, 512_000] {
        if n < limit {
            options.push((format!("{}K", n / 1000), json!(n)));
        }
    }
    options.push((
        format!(
            "{} · {}",
            l.text("最大可用", "Maximum"),
            format_tokens(limit)
        ),
        json!(limit),
    ));
    if let Some(n) = current
        && !options.iter().any(|(_, v)| *v == n)
    {
        options.push((format!("{} tokens", format_tokens(n)), json!(n)));
    }
    options.push((l.text("自定义…", "Custom…").to_owned(), json!("custom")));
    options
}

fn catalog_change(list: &mut Vec<Value>, original: Option<&Value>, replacement: Value) -> bool {
    if list
        .iter()
        .any(|row| row["id"] == replacement["id"] && Some(row) != original)
    {
        return false;
    }
    if let Some(old) = original {
        let Some(row) = list.iter_mut().find(|row| **row == *old) else {
            return false;
        };
        *row = replacement;
    } else {
        list.push(replacement);
    }
    true
}

// Never put endpoint paths or query parameters in a picker label.
pub(super) fn channel_name(row: &Value, rows: &[Value]) -> String {
    let name = row["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| row["id"].as_str().unwrap_or("—"));
    let mut matches = rows.iter().filter(|other| other["name"] == row["name"]);
    if matches.clone().nth(1).is_none() {
        return name.into();
    }
    let n = matches
        .position(|other| other["cli"] == row["cli"] && other["id"] == row["id"])
        .unwrap_or_default()
        + 1;
    format!("{name} · {n}")
}

fn native_source(agent: &str, l: InterfaceLocale) -> &'static str {
    match agent {
        "antigravity" => l.text("使用本机配置", "Use local settings"),
        "codex" => l.text("沿用 Codex 启动配置", "Use Codex launch settings"),
        "dsh" => l.text("沿用 DSH 原生配置", "Use native DSH profile"),
        _ => l.text("按角色分配", "Role assignments"),
    }
}

#[cfg(test)]
fn saved_source(agent: &str, slots: &Value, rows: &[Value], l: InterfaceLocale) -> String {
    let saved = &slots["default"]["target"];
    if agent == "claude-code" || saved.is_null() || saved["source"] == "agy-native" {
        return native_source(agent, l).into();
    }
    let provider = rows.iter().find(|r| {
        r["id"] == saved["providerId"]
            && r["cli"] == saved["source"]
            && r["agentCatalogs"][agent]["models"]
                .as_array()
                .is_some_and(|ms| ms.iter().any(|m| m["id"] == saved["model"]))
    });
    format!(
        "{} · {}",
        provider
            .and_then(|r| r["name"].as_str())
            .unwrap_or(l.text("配置不可用", "Unavailable")),
        saved["model"].as_str().unwrap_or("—")
    )
}

fn catalog_models<'a>(row: &'a Value, agent: &str, protocol: &str) -> Option<&'a Vec<Value>> {
    let catalog = &row["agentCatalogs"][agent];
    (catalog["protocol"] == protocol)
        .then(|| catalog["models"].as_array())
        .flatten()
        .filter(|m| !m.is_empty())
}

fn group() -> Div {
    div().flex().items_center().flex_wrap().gap(px(6.))
}
fn field_box(input: Entity<RenameInput>, color: u32) -> Div {
    div()
        .flex()
        .items_center()
        .min_w(px(118.))
        .flex_1()
        .h(px(30.))
        .px(px(8.))
        .border_1()
        .border_color(rgba(color))
        .rounded(px(6.))
        .child(input)
}

impl SettingsShell {
    pub(super) fn update_agent_notice(&mut self, update: &ProviderUpdate, cx: &mut Context<Self>) {
        let Some((title, _, error)) = self.providers.notice() else {
            if matches!(
                update,
                ProviderUpdate::DeleteFailed(_) | ProviderUpdate::SaveFailed(_)
            ) {
                self.agents.toast = None;
            }
            return;
        };
        if error {
            self.agents.toast = None;
            return;
        }
        let text = match update {
            ProviderUpdate::Saved(_)
                if self
                    .editor
                    .as_ref()
                    .is_some_and(|e| e.draft.subscription_kind.is_some()) =>
            {
                self.locale.text("配置已保存", "Settings saved").to_owned()
            }
            ProviderUpdate::Saved(_) => self
                .locale
                .text(
                    "已同步到四端的通道列表",
                    "Provider updated for all four agents",
                )
                .to_owned(),
            ProviderUpdate::Deleted => self
                .locale
                .text("已从四端移除", "Provider removed from all four agents")
                .to_owned(),
            _ => title.to_owned(),
        };
        // Consume once. The snapshot refresh after a save must not restart the timer.
        self.providers.dismiss_notice();
        let timer = cx.background_executor().timer(Duration::from_millis(2400));
        // Replacing or dropping the task cancels the previous expiry, even for identical text.
        let expiry = cx.spawn(async move |shell, cx| {
            timer.await;
            let _ = shell.update(cx, |shell, cx| {
                shell.agents.toast = None;
                cx.notify();
            });
        });
        self.agents.toast = Some((text, expiry));
        cx.notify();
    }

    pub(super) fn agent_toast(&self) -> Option<Div> {
        let (text, _) = self.agents.toast.as_ref()?;
        let colors = self.skin.palette.workspace;
        Some(
            div()
                .absolute()
                .bottom(relative(1.))
                .left_0()
                .w_full()
                .pb(px(14.))
                .flex()
                .justify_center()
                .child(
                    div()
                        .debug_selector(|| "agent-success-toast".into())
                        .max_w(relative(0.9))
                        .px(px(16.))
                        .py(px(9.))
                        .rounded(px(8.))
                        .bg(rgba(colors.text))
                        .text_color(rgba(colors.panel))
                        .text_size(px(13.))
                        .shadow(vec![shadow(0, 0.13, 3., 12.)])
                        .child(text.clone()),
                ),
        )
    }

    pub(crate) fn agents_account_unavailable(&mut self, cx: &mut Context<Self>) {
        self.agents.error = Some(self.locale.text(
            "请先选中可管理账号的 Claude Code 会话。",
            "Select a Claude Code session with account management first.",
        ));
        cx.notify();
    }

    pub(crate) fn set_claude_account_label(&mut self, name: Option<String>) {
        self.agents.claude_account = name;
    }

    pub(super) fn restore_account_focus(&self, window: &mut Window) {
        if let Some(handle) = self.agents.buttons.get("agent-account") {
            window.focus(handle);
        }
    }

    pub(super) fn append_catalog_focus(
        &self,
        order: &mut Vec<FocusHandle>,
        work: &ProviderDraft,
        cx: &App,
    ) {
        let Some(id) = work.id.as_deref() else { return };
        let agent = TABS[self.agents.tab].0;
        let key = format!("{agent}/{}/{id}", work.cli);
        let Some((model, limit)) = self.agents.catalogs.get(&key) else {
            return;
        };
        order.push(model.read(cx).focus.clone());
        order.push(limit.read(cx).focus.clone());
        let mut add = |id: String| {
            if let Some(handle) = self.agents.buttons.get(&id) {
                order.push(handle.clone());
            }
        };
        if self.agents.editing.contains_key(&key) {
            add(format!("cancel-edit-{key}"));
        }
        add(format!("add-{key}"));
        if let Some(row) = self
            .providers
            .shared
            .iter()
            .find(|r| r["cli"] == work.cli && r["id"] == id)
            && let Some(models) = row["agentCatalogs"][agent]["models"].as_array()
        {
            for i in 0..models.len() {
                add(format!("edit-{key}-{i}"));
                add(format!("remove-{key}-{i}"));
            }
        }
    }

    pub(super) fn cycle_agent_dialog(
        &mut self,
        reverse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let keys: &[&str] = if let Some(dialog) = &self.agents.removal {
            if self.removable_channel(&dialog.row) {
                &["remove-cancel", "remove-accept"]
            } else {
                &["remove-cancel"]
            }
        } else if self.agents.account_open {
            if self.agents.tab == 0 {
                &["account-details", "manage-claude", "account-close"]
            } else {
                &["account-details", "account-close"]
            }
        } else {
            return false;
        };
        let handles: Vec<_> = keys
            .iter()
            .filter_map(|k| self.agents.buttons.get(*k))
            .collect();
        if !handles.is_empty() {
            let i = handles
                .iter()
                .position(|h| h.is_focused(window))
                .unwrap_or(0);
            let next = if reverse {
                i + handles.len() - 1
            } else {
                i + 1
            };
            window.focus(handles[next % handles.len()]);
            self.keyboard_focus = true;
            cx.notify();
        }
        true
    }

    fn local_identity(&self, agent: &str) -> String {
        let l = self.locale;
        let readiness = self
            .agent_diagnostics
            .as_ref()
            .and_then(|items| items.iter().find(|r| r.id == agent))
            .map(|r| r.readiness);
        if agent == "claude-code"
            && let Some(label) = self
                .agents
                .claude_account
                .as_deref()
                .filter(|n| !n.is_empty())
        {
            return format!("{} · {label}", l.text("当前配置", "Current profile"));
        }
        match readiness {
            Some(AgentReadiness::NotLoggedIn) => l.text("尚未登录", "Not signed in"),
            Some(AgentReadiness::CliNotFound) => l.text("未找到客户端", "Client not found"),
            Some(AgentReadiness::PathUnavailable) => l.text("找不到启动路径", "Path unavailable"),
            Some(AgentReadiness::StartFailed) => l.text("无法检查状态", "Status unavailable"),
            Some(AgentReadiness::Ready) => {
                l.text("本机可用 · 账号未核实", "Available · identity unverified")
            }
            _ if agent == "dsh" => l.text("跟随本机配置", "Local profile"),
            _ => l.text("本机账号未核实", "Account unverified"),
        }
        .to_owned()
    }

    pub(super) fn channel_list(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (agent, _, protocol) = TABS[self.agents.tab];
        let p = self.skin.palette.workspace;
        let l = self.locale;
        let official = [
            l.text("Anthropic 官方", "Anthropic official"),
            l.text("Google 官方订阅", "Google subscription"),
            l.text("ChatGPT 官方", "ChatGPT official"),
            l.text("DSH 原生配置", "DSH native profile"),
        ][self.agents.tab];
        let rows = self.agent_channels();
        let mut cards = vec![];
        let builtin = rows.iter().find(|r| r["builtIn"] == true);
        let line = |title: String, detail: String| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(12.))
                        .child(title),
                )
                .child(div().truncate().text_color(rgba(p.muted)).child(detail))
        };
        let make = || {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(4.))
                .px(px(12.))
                .py(px(10.))
                .rounded(px(9.))
                .border_1()
                .border_color(rgba(p.line))
                .bg(rgba(p.panel))
                .text_size(px(11.))
                .text_color(rgba(p.text))
        };
        let mut card = make()
            .debug_selector(|| "agent-official-card".into())
            .child(line(official.into(), self.local_identity(agent)))
            .child(
                self.agent_button(
                    "agent-account".into(),
                    if agent == "dsh" {
                        l.text("管理配置", "Profile")
                    } else {
                        l.text("管理账号", "Account")
                    }
                    .into(),
                    self.agents.account_open,
                    |this, _| this.agents.account_open = !this.agents.account_open,
                    cx,
                ),
            );
        if let Some(row) = builtin {
            card = card.child(self.channel_icon(row, false, cx));
        }
        cards.push(card);
        let mut subs = vec![];
        for row in &rows {
            if row["builtIn"] == true {
                continue;
            }
            let id = row["id"].as_str().unwrap_or_default();
            if row["kind"] == "subscription" {
                let handles = self
                    .card_controls
                    .entry(id.to_owned())
                    .or_insert_with(|| std::array::from_fn(|_| cx.focus_handle().tab_stop(true)))
                    .clone();
                subs.push(self.provider_card(
                    row,
                    true,
                    provider_container_width(f32::from(window.viewport_size().width)),
                    &handles,
                    cx,
                ));
                continue;
            }
            let refs = self.agent_references(row["cli"].as_str().unwrap_or_default(), id);
            let mut desc = l.text("第三方 · ", "Third party · ").to_owned();
            desc.push_str(
                if catalog_models(row, agent, protocol).is_some()
                    || (agent == "claude-code" && row["cli"] == "claude-code")
                {
                    ["Messages", "Gemini", "Responses", "pi-ai"][self.agents.tab]
                } else if row["agentCatalogs"][agent].is_object()
                    && row["agentCatalogs"][agent]["protocol"] != protocol
                {
                    l.text("协议不兼容", "Incompatible")
                } else {
                    l.text("未配置型号", "No models")
                },
            );
            if !refs.is_empty() {
                desc.push_str(l.text(" · 使用中", " · In use"));
            }
            cards.push(
                make()
                    .debug_selector(|| "agent-shared-card".into())
                    .child(line(channel_name(row, &self.providers.shared), desc))
                    .child(self.channel_icon(row, false, cx))
                    .child(self.channel_icon(row, true, cx)),
            );
        }
        let mut list = div()
            .id("provider-list")
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.));
        let wide = provider_container_width(f32::from(window.viewport_size().width)) >= 500.;
        let mut iter = cards.into_iter();
        while let Some(first) = iter.next() {
            let mut row = div().flex().gap(px(8.)).child(first);
            if wide {
                row = row.child(iter.next().unwrap_or_else(|| make().opacity(0.)));
            }
            list = list.child(row);
        }
        list.children(subs)
    }

    pub(super) fn account_dialog(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        if self.agents.account_open && self.page == SettingsPage::ClaudeCode {
            let (agent, name, _) = TABS[self.agents.tab];
            let l = self.locale;
            let p = self.skin.palette.workspace;
            let help=match agent{
                "claude-code"=>l.text("在 Claude Code 会话底栏管理本机账号。切换会改变本机默认账号。","Manage accounts in the Claude Code session footer. Switching changes the device default."),
                "antigravity"=>l.text("使用 Antigravity 管理 Google 登录。沿用本机设置也可能使用网关。","Manage Google sign-in in Antigravity. Local settings may use a gateway."),
                "codex"=>l.text("使用 Codex 管理 ChatGPT 登录。本机配置也可能指定其他服务。","Manage ChatGPT sign-in in Codex. Local settings may specify another provider."),
                _=>l.text("在 DSH 中管理原生配置。本页不更改本机配置文件。","Manage native profiles in DSH. This page leaves local files unchanged.")};
            let focus = self
                .agents
                .buttons
                .entry("account-details".into())
                .or_insert_with(|| cx.focus_handle().tab_stop(true))
                .clone();
            let check = wire_button(
                div()
                    .id("account-details")
                    .debug_selector(|| "account-details".into())
                    .text_color(rgba(p.accent))
                    .child(if self.agent_diagnostics_running {
                        l.text("检查中…", "Checking…")
                    } else {
                        l.text("刷新本机状态", "Refresh status")
                    }),
                &focus,
                6.,
                self.keyboard_focus,
                |this, _, cx| {
                    this.refresh_agent_diagnostics(cx);
                    cx.notify();
                },
                cx,
            );
            let mut actions = group().child(check);
            if agent == "claude-code" {
                actions = actions.child(self.agent_button(
                    "manage-claude".into(),
                    l.text("打开账号管理", "Manage accounts").into(),
                    false,
                    |this, cx| {
                        if this.assignments.dirty()
                            || this.compaction_dirty()
                            || !this.agents.sources.0.is_empty()
                            || !this.agents.windows.is_empty()
                        {
                            this.agents.error = Some(this.locale.text(
                                "打开账号管理会离开设置，请先保存或放弃未完成的修改。",
                                "Save or discard pending edits before leaving settings.",
                            ));
                        } else {
                            cx.emit(SettingsShellEvent::ManageClaudeAccounts)
                        }
                    },
                    cx,
                ));
            }
            actions = actions.child(self.agent_button(
                "account-close".into(),
                l.text("关闭", "Close").into(),
                false,
                |this, _| this.agents.account_open = false,
                cx,
            ));
            return Some(
                div()
                    .absolute()
                    .inset_0()
                    .occlude()
                    .bg(rgba(0x21130755))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        self.model_card()
                            .w(px(410.))
                            .max_w(relative(0.92))
                            .p(px(20.))
                            .shadow_md()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!(
                                        "{name} · {}",
                                        if agent == "dsh" {
                                            l.text("原生配置", "Profile")
                                        } else {
                                            l.text("官方账号", "Account")
                                        }
                                    )),
                            )
                            .child(self.local_identity(agent))
                            .child(help)
                            .children(self.agents.error)
                            .child(actions.justify_end()),
                    ),
            );
        }
        None
    }

    fn channel_icon(&mut self, row: &Value, delete: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let cli = row["cli"].as_str().unwrap_or("claude-code");
        let id = row["id"].as_str().unwrap_or_default();
        let handles = self
            .card_controls
            .entry(if cli == "codex" {
                format!("codex:{id}")
            } else {
                id.to_string()
            })
            .or_insert_with(|| std::array::from_fn(|_| cx.focus_handle().tab_stop(true)))
            .clone();
        let key = format!(
            "channel-{}-{cli}-{id}",
            if delete { "delete" } else { "edit" }
        );
        let p = self.skin.palette.workspace;
        let btn = div()
            .debug_selector(|| key.clone())
            .id(SharedString::from(key))
            .size(px(26.))
            .rounded(px(6.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .child(icon(
                if delete { "trash-2" } else { "pencil" },
                15.,
                p.muted >> 8,
            ))
            .hover(move |s| s.bg(rgba(p.line)));
        if self.busy() {
            return btn.opacity(0.55);
        }
        let handle = handles[usize::from(delete)].clone();
        let opener = handle.clone();
        let row = row.clone();
        wire_button(
            btn,
            &handle,
            6.,
            self.keyboard_focus,
            move |this, w, cx| {
                this.agents.error = None;
                if delete {
                    this.agents.removal = Some(Removal {
                        row: row.clone(),
                        opener: opener.clone(),
                        error: None,
                    });
                    let cancel = this
                        .agents
                        .buttons
                        .entry("remove-cancel".into())
                        .or_insert_with(|| cx.focus_handle().tab_stop(true));
                    w.focus(cancel);
                    cx.notify();
                } else {
                    this.open_edit_editor(row.clone(), opener.clone(), w, cx);
                }
            },
            cx,
        )
    }
    pub(super) fn close_removal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.providers.deleting()
            && let Some(dialog) = self.agents.removal.take()
        {
            window.focus(&dialog.opener);
            cx.notify();
        }
    }

    fn removable_channel(&self, row: &Value) -> bool {
        self.providers.shared.contains(row)
            && self.can_delete_channel(
                row["cli"].as_str().unwrap_or_default(),
                row["id"].as_str().unwrap_or_default(),
            )
    }

    pub(super) fn removal_dialog(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        let dialog = self.agents.removal.as_ref()?;
        let row = dialog.row.clone();
        let error = dialog.error.clone();
        let cli = row["cli"].as_str()?;
        let id = row["id"].as_str()?;
        let l = self.locale;
        let refs = self.agent_references(cli, id);
        let name = channel_name(&row, &self.providers.shared);
        let allowed = self.removable_channel(&row);
        let (title, description) = if allowed {
            (
                l.text("删除供应商？", "Delete provider?"),
                format!(
                    "「{name}」{}",
                    l.text(
                        "将从四端的共享列表移除。",
                        " will be removed for all four agents."
                    )
                ),
            )
        } else if !refs.is_empty() {
            (l.text("供应商正在使用", "Provider in use"), name.clone())
        } else {
            (
                l.text("暂不能删除", "Cannot delete yet"),
                l.text(
                    "配置已变化或引用尚未确认，请重新打开设置后再试。",
                    "Configuration changed or references are unverified. Reopen settings.",
                )
                .to_owned(),
            )
        };
        let mut body = self
            .model_card()
            .debug_selector(move || {
                if allowed {
                    "remove-confirm".into()
                } else {
                    "remove-blocked".into()
                }
            })
            .w(px(414.))
            .max_w(relative(0.92))
            .p(px(20.))
            .shadow_md()
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(description);
        if !refs.is_empty() {
            let roles = self.assignments.used_tiers(
                &matou_native_core::provider_config::claude_reference(cli, id),
                &self.providers,
            );
            if refs.contains(&"Claude Code") {
                let usage = if roles.is_empty() {
                    l.text(
                        "模型分配、搜索或压缩设置",
                        "Allocation, search or compaction",
                    )
                    .to_owned()
                } else {
                    roles.join(" / ")
                };
                body = body.child(format!("Claude Code · {usage}"));
            }
            for &(agent, label, _) in &TABS[1..] {
                if !refs.contains(&label) {
                    continue;
                }
                let matches = |v: &Value| v["source"] == cli && v["providerId"] == id;
                let mut places = Vec::new();
                if self.agents.sources.0.get(agent).is_some_and(matches) {
                    places.push(l.text("待选型号", "Pending model"));
                }
                let saved = &self.providers.agents[agent]["default"];
                let draft = &self.providers.agents[agent]["draft"];
                if matches(&saved["target"]) {
                    places.push(l.text("主模型", "Main model"));
                }
                if matches(&saved["compaction"]) {
                    places.push(l.text("对话压缩", "Compaction"));
                }
                if matches(&draft["target"]) || matches(&draft["compaction"]) {
                    places.push(l.text("草稿", "Draft"));
                }
                body = body.child(format!("{label} · {}", places.join(" / ")));
            }
            body = body.child(l.text(
                "请先更换设置中的引用并保存，或放弃相关草稿。",
                "Save a different selection or discard the affected drafts first.",
            ));
        }
        if let Some(error) = error {
            body = body.child(
                div()
                    .text_color(rgba(EditorColors::new(&self.skin).error_text))
                    .child(error),
            );
        }
        let cancel = self
            .agents
            .buttons
            .entry("remove-cancel".into())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let button = div()
            .id("remove-cancel")
            .debug_selector(|| "remove-cancel".into())
            .rounded(px(6.))
            .border_1()
            .border_color(rgba(self.skin.palette.workspace.line))
            .px(px(10.))
            .py(px(6.))
            .cursor_pointer()
            .child(if allowed {
                l.text("取消", "Cancel")
            } else {
                l.text("知道了", "Close")
            });
        let mut actions = group().justify_end().child(wire_button(
            button,
            &cancel,
            6.,
            self.keyboard_focus,
            |this, w, cx| this.close_removal(w, cx),
            cx,
        ));
        if allowed {
            actions = actions.child(
                self.agent_button(
                    "remove-accept".into(),
                    l.text("确认删除", "Delete").into(),
                    false,
                    move |this, _| {
                        let Some(dialog) = this.agents.removal.as_ref() else {
                            return;
                        };
                        if dialog.row != row || !this.removable_channel(&row) {
                            return;
                        }
                        if !this
                            .providers
                            .delete(row["cli"].as_str().unwrap(), row["id"].as_str().unwrap())
                        {
                            this.agents.removal.as_mut().unwrap().error = Some(
                                l.text(
                                    "删除未确认，请重试。",
                                    "Deletion not confirmed. Try again.",
                                )
                                .into(),
                            );
                        }
                    },
                    cx,
                )
                .text_color(rgba(EditorColors::new(&self.skin).error_text)),
            );
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(rgba(0x21130755))
                .flex()
                .items_center()
                .justify_center()
                .child(body.child(actions)),
        )
    }

    pub(super) fn agent_channels(&self) -> Vec<Value> {
        let mut rows = Vec::new();
        if self.agents.tab == 0 {
            rows.extend(
                self.providers
                    .providers()
                    .iter()
                    .filter(|r| r["builtIn"] == true || r["kind"] == "subscription")
                    .cloned(),
            );
        }
        rows.extend(self.providers.shared.iter().cloned());
        rows
    }

    pub(super) fn agent_references(&self, source: &str, id: &str) -> Vec<&'static str> {
        TABS.iter()
            .filter_map(|&(key, label, _)| {
                let used = if key == "claude-code" {
                    let reference =
                        matou_native_core::provider_config::claude_reference(source, id);
                    self.assignments
                        .references_provider(&reference, &self.providers)
                        || self.compaction.draft.as_ref().is_some_and(|draft| {
                            let value = draft.input();
                            value["mode"] == "custom" && value["providerId"] == reference
                        })
                } else {
                    self.agents.sources.0.get(key).is_some_and(|staged| {
                        staged["source"] == source && staged["providerId"] == id
                    }) || ["default", "draft"].iter().any(|slot| {
                        ["target", "compaction"].iter().any(|field| {
                            let target = &self.providers.agents[key][slot][field];
                            target["source"] == source && target["providerId"] == id
                        })
                    })
                };
                used.then_some(label)
            })
            .collect()
    }

    fn agent_button(
        &mut self,
        key: String,
        label: String,
        selected: bool,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let color = self.skin.palette.workspace;
        let focus = self
            .agents
            .buttons
            .entry(key.clone())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let is_account = key == "agent-account";
        let is_close = key == "account-close";
        let primary = key.starts_with("save-");
        let button = div()
            .debug_selector(|| key.clone())
            .id(SharedString::from(key))
            .flex()
            .px(px(10.))
            .py(px(6.))
            .rounded(px(6.))
            .border_1()
            .border_color(rgba(if selected { color.accent } else { color.line }))
            .bg(rgba(color.panel))
            .text_size(px(12.))
            .text_color(rgba(if selected { color.accent } else { color.text }))
            .when(primary, |btn| {
                btn.bg(rgba(EditorColors::new(&self.skin).primary))
                    .text_color(rgba(self.skin.settings_ext.primary_text))
            })
            .hover(move |s| s.border_color(rgba(color.accent)))
            .child(label);
        if self.busy() || self.providers.loading() {
            return button.opacity(0.6);
        }
        wire_button(
            button,
            &focus,
            6.,
            self.keyboard_focus,
            move |this, window, cx| {
                this.agents.error = None;
                action(this, cx);
                if is_account || is_close {
                    let next = if this.agents.account_open {
                        "account-close"
                    } else {
                        "agent-account"
                    };
                    let handle = this
                        .agents
                        .buttons
                        .entry(next.into())
                        .or_insert_with(|| cx.focus_handle().tab_stop(true));
                    window.focus(handle);
                }
                cx.notify();
            },
            cx,
        )
    }

    pub(super) fn agent_tabs(&mut self, cx: &mut Context<Self>) -> Div {
        let p = self.skin.palette.workspace;
        let mut row = div()
            .flex()
            .w_full()
            .mt(px(16.))
            .rounded(px(9.))
            .border_1()
            .border_color(rgba(p.line))
            .bg(rgba(p.line))
            .p(px(3.))
            .gap(px(3.));
        for (i, (agent, name, _)) in TABS.into_iter().enumerate() {
            let dirty = if i == 0 {
                self.assignments.dirty()
                    || self
                        .compaction
                        .draft
                        .as_ref()
                        .zip(self.providers.compaction())
                        .is_some_and(|(draft, saved)| draft.is_dirty(saved))
            } else {
                self.providers.agents[agent]["draft"].is_object()
                    || self.agents.sources.0.contains_key(agent)
                    || self.agents.windows.get(agent).is_some_and(|edit| {
                        let slots = &self.providers.agents[agent];
                        let active = if slots["draft"].is_object() {
                            "draft"
                        } else {
                            "default"
                        };
                        edit.tokens(cx)
                            .is_none_or(|n| slots[active]["contextWindow"] != n)
                    })
            };
            let selected = i == self.agents.tab;
            let mut tab = self
                .agent_button(
                    format!("agent-tab-{agent}"),
                    name.into(),
                    selected,
                    move |this, _| {
                        if this.agents.tab != i {
                            this.agents.toast = None;
                        }
                        this.agents.tab = i;
                        this.agents.account_open = false;
                        this.agents.picker = None;
                    },
                    cx,
                )
                .relative()
                .flex_1()
                .min_w_0()
                .items_center()
                .justify_center()
                .h(px(31.))
                .px(px(2.))
                .font_weight(FontWeight::SEMIBOLD)
                .border_color(rgba(if selected { p.line } else { 0 }))
                .bg(rgba(if selected { p.panel } else { 0 }));
            if dirty {
                tab = tab.child(
                    div()
                        .absolute()
                        .right(px(5.))
                        .top(px(5.))
                        .size(px(5.))
                        .rounded_full()
                        .bg(rgba(p.accent)),
                );
            }
            row = row.child(tab);
        }
        row
    }

    pub(super) fn clear_catalog_editor(&mut self) {
        self.agents.catalogs.clear();
        self.agents.editing.clear();
        self.agents.submitted = None;
        self.agents.error = None;
    }
    pub(super) fn catalog_editor(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        let draft = &self.editor.as_ref()?.draft;
        let row = self
            .providers
            .shared
            .iter()
            .find(|r| r["cli"] == draft.cli && r["id"] == draft.id.as_deref().unwrap_or_default())?
            .clone();
        let (agent, name, protocol) = TABS[self.agents.tab];
        let source = row["cli"].as_str()?;
        let id = row["id"].as_str()?;
        let key = format!("{agent}/{source}/{id}");
        let locale = self.locale;
        let colors = self.skin.palette.workspace;
        let refs = self.agent_references(source, id);
        let mut body = self
            .model_card()
            .gap(px(6.))
            .p(px(9.))
            .mb(px(9.))
            .child(div().font_weight(FontWeight::SEMIBOLD).child(format!(
                "{name} · {}",
                ["Messages", "Gemini", "Responses", "OpenAI Completions"][self.agents.tab]
            )))
            .child(locale.text(
                "型号单独保存，请确认协议兼容。",
                "Model edits save separately on this shared connection.",
            ));
        if !refs.is_empty() {
            body = body.child(format!(
                "{} · {}",
                locale.text("使用中", "In use"),
                refs.join(" / ")
            ));
        }
        let models = row["agentCatalogs"][agent]["models"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if self
            .agents
            .submitted
            .as_ref()
            .is_some_and(|(k, _)| k == &key)
            && !self.providers.saving()
        {
            if let Some((_, expected)) = self.agents.submitted.take()
                && expected == models
            {
                self.agents.editing.remove(&key);
                self.agents.catalogs.remove(&key);
            }
        }
        {
            let (model, window) = self
                .agents
                .catalogs
                .entry(key.clone())
                .or_insert_with(|| {
                    (
                        input_entity("", locale.text("模型 ID", "Model ID"), cx),
                        input_entity("", locale.text("最大窗口（tokens）", "Max tokens"), cx),
                    )
                })
                .clone();
            let mut editor = group()
                .child(field_box(model.clone(), colors.line))
                .child(field_box(window.clone(), colors.line));
            let input = json!({"cli":source,"id":id,"agentCatalogs":{agent:{"protocol":protocol,"models":models}}});
            let add = input.clone();
            let original = self.agents.editing.get(&key).cloned();
            let edit_key = key.clone();
            if original.is_some() {
                let cancel = key.clone();
                editor = editor.child(self.agent_button(
                    format!("cancel-edit-{key}"),
                    locale.text("取消编辑", "Cancel edit").into(),
                    false,
                    move |this, _| {
                        this.agents.editing.remove(&cancel);
                        this.agents.catalogs.remove(&cancel);
                    },
                    cx,
                ));
            }
            editor = editor.child(
                self.agent_button(
                    format!("add-{key}"),
                    if original.is_some() {
                        locale.text("保存型号修改", "Save model changes")
                    } else {
                        locale.text("添加型号", "Add model")
                    }
                    .into(),
                    false,
                    move |this, cx| {
                        let model = model.read(cx).text.trim().to_owned();
                        let limit = window
                            .read(cx)
                            .text
                            .trim()
                            .parse::<u64>()
                            .ok()
                            .filter(|v| *v > 0);
                        let Some(limit) = limit.filter(|_| !model.is_empty()) else {
                            this.agents.error = Some(locale.text(
                                "填写模型 ID 和有效窗口。",
                                "Enter a model ID and a positive token limit.",
                            ));
                            return;
                        };
                        let mut patch = add.clone();
                        let list = patch["agentCatalogs"][agent]["models"]
                            .as_array_mut()
                            .unwrap();
                        if !catalog_change(
                            list,
                            original.as_ref(),
                            json!({"id":model,"contextWindow":limit}),
                        ) {
                            this.agents.error = Some(locale.text(
                                "型号已存在或原记录已变更，请重新选择编辑。",
                                "Duplicate or changed model. Select the row again.",
                            ));
                            return;
                        }
                        this.agents.submitted = Some((edit_key.clone(), list.clone()));
                        this.providers.edit_catalog(locale, patch);
                    },
                    cx,
                ),
            );
            body = body.child(editor);
            for (i, item) in models.iter().enumerate() {
                let edit = key.clone();
                let row = item.clone();
                let mut remove = input.clone();
                remove["agentCatalogs"][agent]["models"]
                    .as_array_mut()
                    .unwrap()
                    .remove(i);
                body = body.child(
                    group()
                        .child(format!(
                            "{} · {} tokens",
                            item["id"].as_str().unwrap_or_default(),
                            item["contextWindow"]
                        ))
                        .child(self.agent_button(
                            format!("edit-{key}-{i}"),
                            locale.text("编辑", "Edit").into(),
                            false,
                            move |this, cx| {
                                let model =
                                    input_entity(row["id"].as_str().unwrap_or_default(), "ID", cx);
                                let limit =
                                    input_entity(row["contextWindow"].to_string(), "tokens", cx);
                                this.agents.catalogs.insert(edit.clone(), (model, limit));
                                this.agents.editing.insert(edit.clone(), row.clone());
                            },
                            cx,
                        ))
                        .child(self.agent_button(
                            format!("remove-{key}-{i}"),
                            locale.text("移除型号", "Remove model").into(),
                            false,
                            move |this, _| this.providers.edit_catalog(locale, remove.clone()),
                            cx,
                        )),
                );
            }
        }
        if let Some(error) = self.agents.error {
            body = body.child(error);
        }
        if let Some((_, message, true)) = self.providers.notice() {
            body = body.child(message.to_string());
        }
        Some(body)
    }

    fn model_card(&self) -> Div {
        let p = self.skin.palette.workspace;
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(12.))
            .rounded(px(9.))
            .border_1()
            .border_color(rgba(p.line))
            .bg(rgba(p.panel))
            .text_size(px(11.))
            .text_color(rgba(p.text))
    }

    pub(super) fn agent_models(
        &mut self,
        bar: &mut Option<Div>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.locale;
        let colors = self.skin.palette.workspace;
        let (agent, name, protocol) = TABS[self.agents.tab];
        let slots = self.providers.agents[agent].clone();
        let dirty = slots["draft"].is_object();
        let current = &slots[if dirty { "draft" } else { "default" }];
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .mt(px(19.))
            .text_size(px(12.))
            .text_color(rgba(colors.text));
        if self.agents.tab == 0 {
            return div();
        }
        let source_choice = self.agents.sources.selected(agent, current);
        if source_choice == source_of(current) {
            self.agents.sources.0.remove(agent);
        }
        let staged = self.agents.sources.0.contains_key(agent);
        let reset = staged && source_choice.is_null();
        let mut sources = vec![(native_source(agent, locale).to_owned(), Value::Null)];
        let mut model_choices = vec![];
        let mut capacity = None;
        let mut codex_supports_summary = false;
        let eligible_endpoint = |row: &Value| row["endpoint"].as_str().is_some_and(
            matou_native_core::provider_config::codex_compaction_endpoint,
        );
        for row in &self.providers.shared {
            let source = row["cli"].as_str().unwrap_or_default();
            let id = row["id"].as_str().unwrap_or_default();
            let Some(models) = catalog_models(row, agent, protocol) else {
                continue;
            };
            let channel = json!({"source":source,"providerId":id});
            sources.push((channel_name(row, &self.providers.shared), channel.clone()));
            if channel != source_choice {
                continue;
            }
            for item in models {
                let target = json!({"source":source,"providerId":id,"model":item["id"]});
                if current["target"] == target {
                    capacity = item["contextWindow"].as_u64();
                    codex_supports_summary = agent == "codex" && eligible_endpoint(row);
                }
                model_choices.push((item["id"].as_str().unwrap_or_default().to_owned(), target));
            }
        }
        if let Some(error) = self.agents.error {
            body = body.child(
                div()
                    .text_color(rgba(EditorColors::new(&self.skin).error_text))
                    .child(error),
            );
        }

        let agy = agent == "antigravity";
        let codex = agent == "codex";
        let levels = |model: &Value| {
            use matou_native_core::provider_config::{CODEX_EFFORTS, antigravity_efforts};
            let choices = match agent {
                "antigravity" => antigravity_efforts(model.as_str().unwrap_or_default()),
                "codex" => CODEX_EFFORTS,
                _ => &["low", "medium", "high"][..],
            };
            let mut values = vec![(locale.text("跟随原生", "Native").to_owned(), Value::Null)];
            values.extend(choices.iter().map(|level| (level.to_string(), json!(level))));
            values
        };
        let native = source_choice.is_null();
        let label = locale.text("跟随原生", "Native");
        let reason = locale.text("推理强度", "Reasoning");
        let window_label = locale.text("上下文窗口", "Context window");
        let heading = |title: &'static str, desc: &'static str| {
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .font_weight(FontWeight(650.))
                        .text_size(px(13.))
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgba(colors.muted))
                        .child(desc),
                )
        };
        body = body.child(heading(
            locale.text("模型分配", "Model allocation"),
            match agent {
                "antigravity" => locale.text(
                    "上下文窗口决定模型一次能读多少内容，包括之前的对话和文件。",
                    "The context window includes previous messages and files.",
                ),
                "codex" => locale.text(
                    "使用 Responses 通道。沿用本机配置时，模型由 Codex 管理。",
                    "Uses Responses. Codex manages models for local profiles.",
                ),
                _ => locale.text(
                    "按原生配置或已接入的供应商选择主模型。",
                    "Choose the native profile or a connected provider.",
                ),
            },
        ));
        let src = self.agent_picker(
            Field::Source,
            locale.text("供应商 / 账号", "Provider / account"),
            sources,
            source_choice.clone(),
            window,
            cx,
        );
        let model_title = locale.text("主模型", "Main model");
        let model = if native {
            self.inactive_field(model_title, label)
        } else {
            self.agent_picker(
                Field::Model,
                model_title,
                model_choices,
                current["target"].clone(),
                window,
                cx,
            )
        };
        let mut pending = current.clone();
        let mut valid_window = true;
        let mut allocation = self
            .model_card()
            .debug_selector(|| "agent-allocation".into());
        let (effort, win) = if let Some(limit) = capacity {
            let opts = levels(&current["target"]["model"]);
            let effort = if opts.len() == 1 {
                self.inactive_field(reason, locale.text("模型默认", "Model default"))
            } else {
                self.agent_picker(
                    Field::Effort,
                    reason,
                    opts,
                    current["effort"].clone(),
                    window,
                    cx,
                )
            };
            let saved = current["contextWindow"].as_u64();
            let selected = if self.agents.windows.contains_key(agent) {
                json!("custom")
            } else {
                json!(saved)
            };
            let win = if agy && !cfg!(target_os = "macos") {
                self.inactive_field(window_label, locale.text("暂不支持", "Unavailable"))
            } else {
                self.agent_picker(
                    Field::Window,
                    window_label,
                    window_options(agent, limit, saved, locale),
                    selected,
                    window,
                    cx,
                )
            };
            (effort, win)
        } else {
            let mut win = self.inactive_field(
                window_label,
                if agy && native {
                    locale.text("由 Google 管理", "Managed by Google")
                } else {
                    label
                },
            );
            if agy && native {
                win = win.debug_selector(|| "agy-managed-window".into());
            }
            (self.inactive_field(reason, label), win)
        };
        let row = || div().flex().gap(px(10.)).w_full();
        allocation = if agy && f32::from(window.viewport_size().width) <= 910. {
            allocation
                .child(row().child(src).child(model))
                .child(row().child(effort).child(win))
        } else if agy {
            allocation.child(
                row()
                    .child(src.flex_grow().flex_basis(relative(0.30)))
                    .child(model.flex_basis(relative(0.25)))
                    .child(effort.flex_basis(relative(0.17)))
                    .child(win.flex_basis(relative(0.21))),
            )
        } else {
            allocation
                .child(row().child(src).child(model).child(effort))
                .child(row().child(win))
        };
        body = body.child(allocation);
        if !native && capacity.is_none() {
            body = body.child(locale.text(
                "请选择该来源的主模型，再保存分配。",
                "Choose a model from this source before saving.",
            ));
        } else if let Some(limit) = capacity.filter(|_| !agy) {
            if let Some(edit) = self.agents.windows.get(agent) {
                body = body.child(
                    group()
                        .child(locale.text("自定义窗口（tokens）", "Custom window (tokens)"))
                        .child(
                            field_box(edit.input.clone(), colors.line)
                                .debug_selector(|| "agent-window-input".into()),
                        )
                        .child(format!("≤ {}", format_tokens(limit))),
                );
                if let Some(tokens) = edit.tokens(cx).filter(|n| *n <= limit) {
                    pending["contextWindow"] = json!(tokens);
                } else {
                    valid_window = false;
                    body = body.child(
                        div()
                            .debug_selector(|| "agent-window-invalid".into())
                            .text_color(rgba(EditorColors::new(&self.skin).error_text))
                            .child(locale.text(
                                "窗口必须为正数且不超过型号上限。",
                                "Enter a positive window within model capacity.",
                            )),
                    );
                }
            }
        }
        let summary = if reset && !agy { &Value::Null } else { &current["compaction"] };
        let dsh = agent == "dsh" && capacity.is_some();
        let checked = self.providers.dsh_checked.as_ref() == Some(current);
        let managed_codex = codex_supports_summary && capacity.is_some();
        let enabled = (agy && cfg!(target_os = "macos") && (capacity.is_some() || native))
            || managed_codex
            || dsh && checked;
        let manual_only = agy && enabled && !dirty && summary.is_object() && slots["autoCompaction"] != true;
        let follow = if agy || codex {
            locale.text("用当前模型", "Current model")
        } else {
            label
        };
        let mut options = vec![(follow.to_string(), Value::Null)];
        let mut models = Vec::new();
        let mut selected = Value::Null;
        let mut selected_name = follow.to_string();
        for provider in &self.providers.shared {
            if codex && !eligible_endpoint(provider) {
                continue;
            }
            let Some(items) = catalog_models(provider, agent, protocol) else {
                continue;
            };
            let target = |m: &Value| json!({"source":provider["cli"],"providerId":provider["id"],"model":m["id"]});
            let title = channel_name(provider, &self.providers.shared);
            options.push((title.to_string(), target(&items[0])));
            if provider["cli"] == summary["source"] && provider["id"] == summary["providerId"] {
                selected = target(&items[0]);
                selected_name = title.to_string();
                models.extend(
                    items
                        .iter()
                        .map(|m| (m["id"].as_str().unwrap_or("—").to_owned(), target(m))),
                );
            }
        }
        let desc = if manual_only {
            locale.text(
                "当前仅手动压缩。重新保存后，新会话也会在空闲时自动使用下方模型。",
                "Manual only. Save again to enable automatic compaction when new sessions are idle.",
            )
        } else if agy && enabled {
            locale.text(
                "手动压缩和空闲时的自动压缩使用下方模型。任务中途的原生压缩仍由当前模型处理。",
                "Manual and idle compaction use this model. In-turn native compaction still uses the current model.",
            )
        } else if managed_codex || dsh {
            locale.text(
                "手动和自动压缩都使用下方模型。未指定时沿用当前模型。",
                "Manual and automatic compaction use this model, or the current model if unset.",
            )
        } else if codex {
            locale.text(
                "选择第三方 Responses 主模型后，可指定手动和自动压缩使用的模型。",
                "Select a managed Responses model to configure manual and automatic compaction.",
            )
        } else if agent == "dsh" {
            locale.text(
                "选择已接入的主模型后，可检查独立压缩支持。",
                "Choose a managed main model to check compaction support.",
            )
        } else {
            locale.text(
                "跟随原生，暂不支持指定压缩模型。",
                "Native compaction only.",
            )
        };
        body = body.child(heading(locale.text("对话压缩", "Compaction"), desc).mt(px(9.)));
        let st = if agy || codex {
            locale.text("供应商 / 账号", "Provider / account")
        } else {
            locale.text("对话压缩模型", "Compaction model")
        };
        let mt = if agy || codex {
            locale.text("压缩模型", "Summary model")
        } else {
            locale.text("型号", "Model")
        };
        let source = if enabled {
            self.agent_picker(Field::SummarySource, st, options, selected, window, cx)
        } else {
            self.inactive_field(st, &selected_name)
        };
        let sm = if enabled && summary.is_object() {
            self.agent_picker(Field::Summary, mt, models, summary.clone(), window, cx)
        } else {
            self.inactive_field(
                mt,
                summary["model"].as_str().unwrap_or(if agy || codex {
                    locale.text("当前模型", "Current model")
                } else {
                    label
                }),
            )
        };
        let opts = levels(&summary["model"]);
        let effort = if enabled && (agy || codex) && summary.is_object() && opts.len() > 1 {
            self.agent_picker(
                Field::SummaryEffort,
                reason,
                opts,
                current["compactionEffort"].clone(),
                window,
                cx,
            )
        } else {
            self.inactive_field(reason, label)
        };
        let mut card = self
            .model_card()
            .debug_selector(|| "agent-summary".into())
            .child(row().child(source).child(sm).child(effort));
        if dsh && !checked {
            let choice = current.clone();
            let mut controls = group().child(
                self.agent_button(
                    "check-dsh-summary".into(),
                    locale
                        .text("检查并选择压缩模型", "Check and choose compaction model")
                        .into(),
                    false,
                    move |this, _| this.providers.check_dsh(locale, choice.clone()),
                    cx,
                ),
            );
            if summary.is_object() {
                let mut clear = current.clone();
                clear["compaction"] = Value::Null;
                controls = controls.child(self.agent_button(
                    "dsh-summary-native".into(),
                    label.into(),
                    false,
                    move |this, _| {
                        this.providers
                            .edit_choice(locale, "dsh", true, clear.clone())
                    },
                    cx,
                ));
            }
            card = card.child(controls);
        }
        body=body.child(card).child(div().text_size(px(11.)).text_color(rgba(colors.muted)).child(locale.text("保存后，自动和手动压缩都会将对话历史交给所选供应商，可能包含工具记录和附件并产生费用。未发送的草稿不会发出。","Saving authorizes manual and automatic compaction to send history, including tool records and attachments, to the selected provider. Charges may apply. Unsent drafts stay local.")));
        let changed = dirty || staged || !valid_window || pending != *current;
        let status = if self.providers.saving() {
            locale.text("正在保存…", "Saving…")
        } else if changed {
            locale.text("未保存", "Unsaved")
        } else {
            locale.text("已保存", "Saved")
        };
        let mut actions = group().child(
            div()
                .text_size(px(11.))
                .text_color(rgba(colors.muted))
                .flex_1()
                .child(format!(
                    "{name} · {status} · {}",
                    locale.text("仅新会话生效", "New sessions only")
                )),
        );
        let discard = locale.text("放弃修改", "Discard");
        let save = if manual_only {
            locale.text("保存并启用自动压缩", "Save and enable auto-compaction")
        } else {
            locale.text("保存分配", "Save allocation")
        };
        let disabled = |label: &'static str| {
            div()
                .px(px(10.))
                .py(px(6.))
                .border_1()
                .rounded(px(6.))
                .border_color(rgba(colors.line))
                .opacity(0.55)
                .text_color(rgba(colors.muted))
                .child(label)
        };
        actions = if changed {
            actions.child(self.agent_button(
                format!("discard-{agent}"),
                discard.into(),
                false,
                move |this, _| {
                    this.agents.sources.0.remove(agent);
                    this.agents.windows.remove(agent);
                    if dirty {
                        this.providers.edit_choice(locale, agent, true, Value::Null);
                    }
                },
                cx,
            ))
        } else {
            actions.child(disabled(discard))
        };
        actions = if reset || manual_only
            || (changed
                && valid_window
                && (capacity.is_some() || (agent == "antigravity" && source_choice.is_null())))
        {
            let choice = if reset && agent == "antigravity" && pending["compaction"].is_object() {
                native_summary(&pending)
            } else if reset {
                Value::Null
            } else {
                pending
            };
            actions.child(self.agent_button(
                format!("save-{agent}"),
                save.into(),
                true,
                move |this, _| {
                    if reset {
                        this.agents.windows.remove(agent);
                    }
                    this.providers
                        .edit_choice(locale, agent, false, choice.clone());
                },
                cx,
            ))
        } else {
            actions.child(disabled(save))
        };
        *bar = Some(actions);
        body
    }

    pub(super) fn inactive_field(&self, title: &'static str, label: &str) -> Div {
        let p = EditorColors::new(&self.skin);
        div()
            .min_w_0()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(5.))
            .text_size(px(11.))
            .text_color(rgba(p.muted))
            .child(title)
            .child(
                div()
                    .h(px(30.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(rgba(p.input_line))
                    .bg(rgba(p.input_background))
                    .px(px(7.))
                    .flex()
                    .items_center()
                    .opacity(0.55)
                    .child(div().flex_1().truncate().child(label.to_owned()))
                    .child(icon("chevron-down", 12., p.muted >> 8)),
            )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Source,
    Model,
    Effort,
    Summary,
    Window,
    SummarySource,
    SummaryEffort,
}

#[derive(Default)]
struct SourceDrafts(std::collections::HashMap<&'static str, Value>);

impl SourceDrafts {
    fn select(&mut self, agent: &'static str, value: Value, current: &Value) {
        if source_of(current) == value {
            self.0.remove(agent);
        } else {
            self.0.insert(agent, value);
        }
    }
    fn selected(&self, agent: &str, current: &Value) -> Value {
        self.0
            .get(agent)
            .cloned()
            .unwrap_or_else(|| source_of(current))
    }
}

fn native_summary(current: &Value) -> Value {
    json!({"target":{"source":"agy-native","providerId":"","model":""},"compaction":current["compaction"],"compactionEffort":current["compactionEffort"]})
}

fn source_of(choice: &Value) -> Value {
    let target = &choice["target"];
    if target.is_object() && target["source"] != "agy-native" {
        json!({"source":target["source"],"providerId":target["providerId"]})
    } else {
        Value::Null
    }
}

impl SettingsShell {
    pub(super) fn close_agent_picker(&mut self, cx: &mut Context<Self>) -> bool {
        if self.agents.picker.take().is_none() {
            return false;
        }
        cx.notify();
        true
    }

    pub(super) fn claude_window_picker(&mut self, window: &Window, cx: &mut Context<Self>) -> Div {
        let title = self.locale.text("上下文窗口", "Context window");
        let options: Vec<_> = self
            .providers
            .providers()
            .iter()
            .filter(|p| p.get("sharedProviderId").is_none() && p["cli"] != "codex")
            .map(|p| {
                let label = provider_window_badge_label(
                    p,
                    self.assignments.native_catalog_models(),
                    self.locale,
                );
                (
                    format!("{} · {label}", p["name"].as_str().unwrap_or("—")),
                    p["id"].clone(),
                )
            })
            .collect();
        if options.is_empty() {
            return self.inactive_field(title, self.locale.text("由型号决定", "Model default"));
        }
        self.agent_picker(Field::Window, title, options, Value::Null, window, cx)
    }

    fn choose_agent_option(
        &mut self,
        field: Field,
        value: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_agent_picker(cx);
        if self.busy() || self.providers.loading() {
            return;
        }
        let agent = TABS[self.agents.tab].0;
        if agent == "claude-code" {
            if field == Field::Window
                && let Some(row) = self
                    .providers
                    .providers()
                    .iter()
                    .find(|p| p["id"] == value)
                    .cloned()
            {
                let opener =
                    self.agents.buttons[&format!("agent-select-0-{}", field as usize)].clone();
                self.open_edit_editor(row, opener, window, cx);
            }
            return;
        }
        let slots = &self.providers.agents[agent];
        let current = &slots[if slots["draft"].is_object() {
            "draft"
        } else {
            "default"
        }];
        self.agents.error = None;
        if field == Field::Window {
            if value == "custom" {
                self.agents.windows.entry(agent).or_insert_with(|| {
                    let input = input_entity(
                        current["contextWindow"]
                            .as_u64()
                            .map(|n| n.to_string())
                            .unwrap_or_default(),
                        "tokens",
                        cx,
                    );
                    let changes =
                        cx.subscribe(&input, |_, _, _: &RenameInputEvent, cx| cx.notify());
                    WindowEdit {
                        input,
                        _changes: changes,
                    }
                });
                return;
            }
            self.agents.windows.remove(agent);
        }
        let mut draft = if agent == "antigravity"
            && self.agents.sources.selected(agent, current).is_null()
            && matches!(
                field,
                Field::Summary | Field::SummarySource | Field::SummaryEffort
            ) {
            native_summary(current)
        } else {
            current.clone()
        };
        if agent == "antigravity" && field == Field::Model && value != current["target"] {
            draft["contextWindow"] = Value::Null;
        }
        if matches!(field, Field::Summary | Field::SummarySource) {
            draft["compactionEffort"] = Value::Null;
        }
        if field == Field::Model && value != current["target"] {
            draft["effort"] = Value::Null;
        }
        if field == Field::Model
            && let Some(edit) = self.agents.windows.get(agent)
        {
            let Some(n) = edit.tokens(cx) else {
                self.agents.error = Some(self.locale.text(
                    "请先填写有效窗口，或放弃修改。",
                    "Enter a valid window or discard changes first.",
                ));
                return;
            };
            draft["contextWindow"] = json!(n);
        }
        if field == Field::Model
            && let Some(n) = draft["contextWindow"].as_u64()
        {
            let limit = self
                .providers
                .shared
                .iter()
                .find(|row| row["cli"] == value["source"] && row["id"] == value["providerId"])
                .and_then(|row| row["agentCatalogs"][agent]["models"].as_array())
                .and_then(|models| models.iter().find(|m| m["id"] == value["model"]))
                .and_then(|m| m["contextWindow"].as_u64());
            if limit.is_some_and(|limit| n > limit) {
                self.agents.error=Some(self.locale.text("原窗口超过所选型号的上限。请先在原型号下调小窗口，再选择新型号。","The existing window exceeds the new model limit. Reduce it on the original model first."));
                return;
            }
        }
        if field == Field::Source {
            self.agents.sources.select(agent, value, current);
            return;
        }
        let key = match field {
            Field::Window => "contextWindow",
            Field::Model => "target",
            Field::Effort => "effort",
            Field::Summary | Field::SummarySource => "compaction",
            Field::SummaryEffort => "compactionEffort",
            Field::Source => unreachable!(),
        };
        if draft[key] == value {
            return;
        }
        if agent == "antigravity"
            && field == Field::Model
            && matou_native_core::provider_config::antigravity_efforts(
                value["model"].as_str().unwrap_or_default(),
            )
            .is_empty()
        {
            draft["effort"] = Value::Null;
        }
        draft[key] = value;
        self.providers.edit_choice(self.locale, agent, true, draft);
    }

    fn agent_picker(
        &mut self,
        field: Field,
        title: &'static str,
        options: Vec<(String, Value)>,
        selected: Value,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = EditorColors::new(&self.skin);
        let index = field as usize;
        let key = format!("agent-select-{}-{index}", self.agents.tab);
        let focus = self
            .agents
            .buttons
            .entry(key.clone())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let current = options.iter().position(|(_, v)| v == &selected);
        let active = self
            .agents
            .picker
            .filter(|(f, _)| *f == field)
            .map(|(_, i)| i);
        let label = current.map(|i| options[i].0.clone()).unwrap_or_else(|| {
            if self.agents.tab == 0 {
                self.locale
                    .text("按通道设置", "Configure by provider")
                    .into()
            } else {
                self.locale.text("请选择", "Select").into()
            }
        });
        let bounds = self.agents.bounds.clone();
        let mut trigger = div()
            .debug_selector(|| key.clone())
            .id(SharedString::from(key))
            .relative()
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(30.))
            .px(px(9.))
            .rounded(px(7.))
            .border_1()
            .border_color(rgba(
                if active.is_some() || (self.keyboard_focus && focus.is_focused(window)) {
                    colors.focus
                } else {
                    colors.input_line
                },
            ))
            .bg(rgba(colors.input_background))
            .text_color(rgba(colors.label))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(label),
            )
            .child(icon("chevron-down", 12., colors.muted >> 8))
            .child(
                canvas(
                    |_, _, _| (),
                    move |painted, _, _, _| {
                        bounds.borrow_mut()[index] = Some(painted);
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            );
        let mut container = div()
            .min_w_0()
            .text_size(px(11.))
            .text_color(rgba(colors.muted))
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(title);
        if self.busy() || self.providers.loading() || options.is_empty() {
            return container.child(trigger.opacity(0.6));
        }
        let len = options.len();
        let values = options.iter().map(|(_, v)| v.clone()).collect::<Vec<_>>();
        let mouse_focus = focus.clone();
        let open = move |this: &mut Self, cx: &mut Context<Self>| {
            let i = current.unwrap_or(0);
            this.agents.picker = Some((field, i));
            this.agents.scroll.scroll_to_item(i);
            cx.notify();
        };
        trigger = trigger
            .track_focus(&focus)
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    window.focus(&mouse_focus);
                    open(this, cx);
                    cx.stop_propagation();
                }),
            )
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                if key == "tab" || key == "escape" {
                    this.close_agent_picker(cx);
                    return;
                }
                if !matches!(key, "up" | "down" | "enter" | "space")
                    || event.keystroke.modifiers.modified()
                {
                    return;
                }
                cx.stop_propagation();
                let Some((_, i)) = this.agents.picker.filter(|(f, _)| *f == field) else {
                    open(this, cx);
                    return;
                };
                if key == "enter" || key == "space" {
                    if let Some(v) = values.get(i) {
                        this.choose_agent_option(field, v.clone(), window, cx);
                    }
                } else {
                    let next = if key == "up" {
                        (i + len - 1) % len
                    } else {
                        (i + 1) % len
                    };
                    this.agents.picker = Some((field, next));
                    this.agents.scroll.scroll_to_item(next);
                    cx.notify();
                }
            }));
        container = container.child(trigger);
        let (Some(active), Some(bounds)) = (active, self.agents.bounds.borrow()[index]) else {
            return container;
        };
        let viewport = window.viewport_size();
        let backdrop = deferred(
            anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("agent-select-backdrop")
                    .w(viewport.width)
                    .h(viewport.height)
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.close_agent_picker(cx);
                            cx.stop_propagation();
                        }),
                    )
                    .on_scroll_wheel(|_, _, cx| cx.stop_propagation()),
            ),
        )
        .with_priority(100);
        let mut menu = div()
            .id("agent-options")
            .w(bounds
                .size
                .width
                .max(px(238.))
                .min(viewport.width - px(16.)))
            .max_h(px(270.).min(viewport.height - px(16.)))
            .p(px(4.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgba(colors.line))
            .bg(rgba(colors.panel))
            .shadow(vec![settings_menu_shadow(&self.skin)])
            .overflow_y_scroll()
            .track_scroll(&self.agents.scroll)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation());
        let accent = self.skin.palette.workspace.accent;
        for (i, (name, value)) in options.into_iter().enumerate() {
            menu = menu.child(
                div()
                    .id(("agent-choice", i))
                    .debug_selector(|| format!("agent-choice-{index}-{i}"))
                    .cursor_pointer()
                    .rounded(px(5.))
                    .p(px(8.))
                    .whitespace_normal()
                    .text_color(rgba(if Some(i) == current {
                        accent
                    } else {
                        colors.label
                    }))
                    .when(i == active, |s| s.bg(rgba(colors.input_background)))
                    .hover(move |s| s.text_color(rgba(accent)))
                    .child(format!(
                        "{}  {name}",
                        if Some(i) == current { "✓" } else { "  " }
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_agent_option(field, value.clone(), window, cx);
                        cx.stop_propagation();
                    })),
            );
        }
        container.child(backdrop).child(
            deferred(
                anchored()
                    .position(point(bounds.left(), bounds.bottom() + px(4.)))
                    .snap_to_window_with_margin(px(8.))
                    .child(menu),
            )
            .with_priority(101),
        )
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::{Command, RuntimeCommands, SettingsShell, SourceDrafts, Value, json};
    use gpui::{Modifiers, TestAppContext, px, size};
    use matou_native_runtime::protocol::{ProviderSettingsReply, ProviderSettingsResult};
    #[test]
    fn picker_names_only_disambiguate_duplicates_without_showing_urls() {
        let rows = vec![
            json!({"name":"Local","cli":"codex","id":"a","endpoint":"http://localhost:1234"}),
            json!({"name":"Local","cli":"claude-code","id":"b"}),
            json!({"name":"Other","id":"c"}),
        ];
        assert_eq!(super::channel_name(&rows[0], &rows), "Local · 1");
        assert_eq!(super::channel_name(&rows[1], &rows), "Local · 2");
        assert_eq!(super::channel_name(&rows[2], &rows), "Other");
    }

    #[test]
    fn editing_model_keeps_other_rows_and_saved_default_separate_from_draft() {
        let mut models = vec![
            json!({"id":"one","contextWindow":2000}),
            json!({"id":"two","contextWindow":3000}),
        ];
        let original = models[0].clone();
        assert!(!super::catalog_change(
            &mut models,
            Some(&original),
            json!({"id":"two","contextWindow":4000})
        ));
        assert!(super::catalog_change(
            &mut models,
            Some(&original),
            json!({"id":"one","contextWindow":4000})
        ));
        assert!(!super::catalog_change(
            &mut models,
            Some(&original),
            json!({"id":"stale","contextWindow":1})
        ));
        assert_eq!(models[1]["contextWindow"], 3000);
        let rows = [
            json!({"cli":"codex","id":"p","name":"Shared","agentCatalogs":{"codex":{"models":models}}}),
        ];
        let slots = json!({"default":{"target":{"source":"codex","providerId":"p","model":"one"}},"draft":{"target":{"source":"codex","providerId":"p","model":"two"}}});
        assert_eq!(
            super::saved_source("codex", &slots, &rows, super::InterfaceLocale::Chinese),
            "Shared · one"
        );
    }

    #[test]
    fn agent_success_toast_keeps_geometry_focus_and_newer_feedback() {
        use std::time::Duration;
        let mut app = TestAppContext::single();
        let executor = app.executor();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (view, cx) = app.add_window_view(|window, cx| SettingsShell::new(commands, window, cx));
        let load_id = || {
            drain()
                .into_iter()
                .find_map(|cmd| match cmd {
                    Command::GetProviderSettings { request_id } => Some(request_id),
                    _ => None,
                })
                .unwrap()
        };
        let save_id = || {
            drain()
                .into_iter()
                .find_map(|cmd| match cmd {
                    Command::SaveProvider { request_id, .. } => Some(request_id),
                    _ => None,
                })
                .unwrap()
        };
        let reply = |cx: &mut gpui::VisualTestContext, request_id, result| {
            cx.update(|window, app| {
                view.update(app, |s, cx| {
                    s.receive(ProviderSettingsReply { request_id, result }, window, cx);
                });
                window.refresh();
                window.draw(app).clear();
            });
        };
        let snapshot = |name: &str| {
            json!({"providers":{"claude-code":[],"codex":[{
                "cli":"codex", "id":"fixture", "name":name, "endpoint":"https://fixture.invalid",
                "model":"one", "hasApiKey":true
            }]}})
        };
        cx.simulate_resize(size(px(1200.), px(830.)));
        cx.update(|_, app| {
            view.update(app, |s, _| {
                s.agents.tab = 2;
            })
        });
        reply(
            cx,
            load_id(),
            ProviderSettingsResult::Snapshot(snapshot("Original")),
        );
        std::thread::sleep(Duration::from_millis(super::SETTINGS_ANIMATION_MS + 10));
        let geometry = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, app| {
                window.refresh();
                window.draw(app).clear();
                assert!(view.read(app).new_provider_focus.is_focused(window));
            });
            [
                "agent-tab-codex",
                "settings-add-provider",
                "agent-shared-card",
                "agent-allocation",
                "agent-summary",
                "agent-actions",
            ]
            .map(|id| cx.debug_bounds(id).unwrap())
        };
        let focus_add = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, app| window.focus(&view.read(app).new_provider_focus));
        };
        focus_add(cx);
        let before = geometry(cx);
        let advance = |cx: &mut gpui::VisualTestContext, ms| {
            cx.run_until_parked();
            executor.advance_clock(Duration::from_millis(ms));
            cx.run_until_parked();
        };
        let rename = |cx: &mut gpui::VisualTestContext, name| {
            let state = snapshot(name);
            let row = state["providers"]["codex"][0].clone();
            cx.update(|_, app| {
                view.update(app, |s, _| {
                    s.providers
                        .save(&super::ProviderDraft::from_provider(&row), false)
                        .unwrap();
                })
            });
            reply(cx, save_id(), ProviderSettingsResult::Provider(row));
            assert_eq!(geometry(cx), before);
            let toast = cx.debug_bounds("agent-success-toast").unwrap();
            assert!(toast.bottom() < before[5].top());
            reply(cx, load_id(), ProviderSettingsResult::Snapshot(state));
            assert_eq!(geometry(cx), before);
        };
        let visible = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, app| view.read(app).agents.toast.is_some())
        };
        rename(cx, "First");
        advance(cx, 1200);
        rename(cx, "Second");
        advance(cx, 2399);
        assert!(visible(cx));
        advance(cx, 1);
        assert!(!visible(cx));
        assert_eq!(geometry(cx), before);
        rename(cx, "Third");
        cx.update(|_, app| {
            view.update(app, |s, _| {
                s.providers
                    .edit_catalog(s.locale, json!({"cli":"codex","id":"fixture"}));
            })
        });
        reply(
            cx,
            save_id(),
            ProviderSettingsResult::Error("fixture-error".into()),
        );
        advance(cx, 3000);
        assert!(!visible(cx));
        cx.update(|_, app| {
            assert!(matches!(
                view.read(app).providers.notice(),
                Some((_, "fixture-error", true))
            ))
        });
        let dismiss = cx.debug_bounds("settings-notice-dismiss").unwrap();
        cx.simulate_click(dismiss.center(), Modifiers::none());
        cx.update(|_, app| assert!(view.read(app).providers.notice().is_none()));
        // Dismissing the error was an intentional click on another control.
        focus_add(cx);
        rename(cx, "Fourth");
        let other = cx.debug_bounds("agent-tab-dsh").unwrap();
        cx.simulate_click(other.center(), Modifiers::none());
        assert!(!visible(cx));
    }

    #[test]
    fn shared_form_save_keeps_collapsed_mappings_and_other_agent_models() {
        use matou_native_core::provider_config::{ProviderConfigLocale, ProviderConfigStore};
        let root = std::env::temp_dir().join(format!("shared-form-{}", uuid::Uuid::new_v4()));
        let store = ProviderConfigStore::new(&root, ProviderConfigLocale::En);
        let mut saved = store.upsert(&json!({
            "cli":"claude-code","name":"Local","model":"base","endpoint":"https://fixture.invalid",
            "apiKey":"fixture-only","modelMapping":{"opus":"large","sonnet":"middle","haiku":"fast","fable":"special"},
            "effortMapping":{"opus":"high","sonnet":"medium","haiku":"low","fable":"xhigh"},
            "agentCatalogs":{"codex":{"protocol":"openai-responses","models":[{"id":"one","contextWindow":8000}]}}
        })).unwrap();
        // The runtime supplies this setting separately from the connection file.
        saved["contextWindowMode"] = json!("512k");
        let mut app = TestAppContext::single();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (view, cx) = app.add_window_view(|window, cx| SettingsShell::new(commands, window, cx));
        drain();
        cx.simulate_resize(size(px(1200.), px(800.)));
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                s.providers.reset_for_page();
                s.agents.tab = 1;
                s.open_edit_editor(saved.clone(), s.new_provider_focus.clone(), window, cx);
                s.editor.as_ref().unwrap().name.update(cx, |field, cx| {
                    field.text = "Renamed".into();
                    cx.notify();
                });
            });
            window.refresh();
            window.draw(app).clear();
        });
        // Click the painted control after the settings entrance animation has settled.
        std::thread::sleep(std::time::Duration::from_millis(
            super::SETTINGS_ANIMATION_MS + 10,
        ));
        let form = super::super::probe_provider_editor(|| {
            cx.update(|window, app| {
                window.refresh();
                window.draw(app).clear();
            });
        });
        assert!(!form.labels.contains_key("context"));
        // Exclude page initialization, then check every command from this click.
        for command in drain() {
            assert!(matches!(command, Command::CloseSubscriptionSettings { .. }));
        }
        cx.simulate_click(form.bounds["save"].center(), Modifiers::none());
        let commands = drain();
        let [Command::SaveProvider { input, .. }] = commands.as_slice() else {
            let error = cx.update(|_, app| view.read(app).editor.as_ref().unwrap().error.clone());
            panic!(
                "expected exactly one provider save, got {} commands, error {error:?}",
                commands.len()
            );
        };
        assert!(input.get("contextWindowMode").is_none());
        let updated = store.upsert(input).unwrap();
        assert_eq!(updated["name"], "Renamed");
        assert_eq!(updated["hasApiKey"], true);
        assert_eq!(updated["modelMapping"]["fable"], "special");
        for field in [
            "id",
            "model",
            "modelMapping",
            "effortMapping",
            "agentCatalogs",
        ] {
            assert_eq!(updated[field], saved[field], "{field}");
        }
        assert_eq!(updated["agentCatalogs"]["codex"]["models"][0]["id"], "one");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn catalog_row_retries_without_losing_input_and_reopens_from_disk() {
        use matou_native_core::provider_config::{ProviderConfigLocale, ProviderConfigStore};
        let root = std::env::temp_dir().join(format!("agent-row-{}", uuid::Uuid::new_v4()));
        let store = ProviderConfigStore::new(&root, ProviderConfigLocale::En);
        let row=store.upsert(&json!({"cli":"codex","name":"Local","model":"existing","endpoint":"https://fixture.invalid","apiKey":"only-for-test",
            "agentCatalogs":{"codex":{"protocol":"openai-responses","models":[{"id":"one","contextWindow":8000}]},
            "dsh":{"protocol":"openai-completions","models":[{"id":"other","contextWindow":3000}]}}})).unwrap();
        let key = format!("codex/codex/{}", row["id"].as_str().unwrap());
        let mut app = TestAppContext::single();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (view, cx) = app.add_window_view(|window, cx| SettingsShell::new(commands, window, cx));
        let initial = drain();
        let role_id = initial
            .iter()
            .find_map(|cmd| {
                if let Command::GetClaudeRoleAssignments { request_id } = cmd {
                    Some(*request_id)
                } else {
                    None
                }
            })
            .unwrap();
        cx.update(|_, app| {
            view.update(app, |s, _| {
                s.assignments.receive(super::ClaudeRoleAssignmentsReply {
                    request_id: role_id,
                    assignments: Some(Default::default()),
                    web_search: None,
                    error: None,
                });
            })
        });
        let request = initial
            .into_iter()
            .find_map(|cmd| {
                if let Command::GetProviderSettings { request_id } = cmd {
                    Some(request_id)
                } else {
                    None
                }
            })
            .unwrap();
        cx.simulate_resize(size(px(1200.), px(950.)));
        let reply = |cx: &mut gpui::VisualTestContext, request_id, result| {
            cx.update(|window, app| {
                view.update(app, |s, cx| {
                    s.agents.tab = 2;

                    s.receive(ProviderSettingsReply { request_id, result }, window, cx);
                });
                window.refresh();
                window.draw(app).clear();
            });
        };
        reply(
            cx,
            request,
            ProviderSettingsResult::Snapshot(store.snapshot().unwrap()),
        );
        let click = |cx: &mut gpui::VisualTestContext, id: String| {
            let bounds = cx.debug_bounds(Box::leak(id.into_boxed_str())).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.update(|window, app| {
                window.refresh();
                window.draw(app).clear();
            });
        };
        click(
            cx,
            format!("channel-edit-codex-{}", row["id"].as_str().unwrap()),
        );
        click(cx, format!("edit-{key}-0"));
        cx.update(|_, app| {
            let (model, limit) = view.read(app).agents.catalogs[&key].clone();
            assert_eq!(model.read(app).text, "one");
            assert_eq!(limit.read(app).text, "8000");
            limit.update(app, |field, cx| field.replace_document("9000", cx));
        });
        drain();
        for first in [true, false] {
            click(cx, format!("add-{key}"));
            let sent = drain();
            let [Command::SaveProvider { request_id, input }] = sent.as_slice() else {
                panic!("expected one catalog edit")
            };
            assert!(!input.to_string().contains("only-for-test"));
            assert_eq!(
                input["agentCatalogs"]["codex"]["models"][0]["contextWindow"],
                9000
            );
            if first {
                reply(
                    cx,
                    *request_id,
                    ProviderSettingsResult::Error("fixture".into()),
                );
                cx.update(|_, app| {
                    assert_eq!(
                        view.read(app).agents.catalogs[&key].1.read(app).text,
                        "9000"
                    )
                });
            } else {
                reply(
                    cx,
                    *request_id,
                    ProviderSettingsResult::Snapshot(store.patch_agent_catalog(input).unwrap()),
                );
            }
        }
        let reopened = ProviderConfigStore::new(&root, ProviderConfigLocale::En)
            .snapshot()
            .unwrap();
        let saved = reopened["providers"]["codex"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == row["id"])
            .unwrap();
        assert_eq!(
            saved["agentCatalogs"]["codex"]["models"][0]["contextWindow"],
            9000
        );
        assert_eq!(saved["agentCatalogs"]["dsh"]["models"][0]["id"], "other");
        cx.update(|window, app| {
            view.update(app, |s, cx| s.close_editor(window, cx));
            window.refresh();
            window.draw(app).clear();
        });
        let id = row["id"].as_str().unwrap();
        drain();
        click(cx, format!("channel-delete-codex-{id}"));
        assert!(drain().is_empty());
        for denied in [true, false] {
            click(cx, "remove-accept".into());
            let sent = drain();
            let [
                Command::DeleteProvider {
                    request_id,
                    cli,
                    id: target,
                },
            ] = sent.as_slice()
            else {
                panic!("expected a single delete command")
            };
            assert_eq!(target, id);
            assert_eq!(cli, "codex");
            if denied {
                reply(
                    cx,
                    *request_id,
                    ProviderSettingsResult::Error("fixture-busy".into()),
                );
                cx.update(|_, app| {
                    let shell = view.read(app);
                    assert!(shell.editor.is_none());
                    assert!(shell.agents.removal.as_ref().unwrap().error.is_some());
                });
            } else {
                store.delete(cli, target).unwrap();
                reply(
                    cx,
                    *request_id,
                    ProviderSettingsResult::Snapshot(store.snapshot().unwrap()),
                );
                cx.update(|_, app| {
                    let shell = view.read(app);
                    assert!(shell.editor.is_none() && shell.agents.removal.is_none());
                    assert_eq!(shell.agents.toast.as_ref().unwrap().0, "已从四端移除");
                    assert!(
                        !shell
                            .providers
                            .shared
                            .iter()
                            .any(|r| r["id"] == target.as_str())
                    );
                });
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn selecting_a_source_neither_picks_a_model_nor_changes_other_tabs() {
        let mut drafts = SourceDrafts::default();
        let original = json!({"target":{"source":"codex","providerId":"a","model":"first"}});
        let b = json!({"source":"codex","providerId":"b"});
        drafts.select("codex", b.clone(), &original);
        drafts.select("dsh", Value::Null, &original);
        assert_eq!(drafts.selected("codex", &original), b);
        assert_eq!(drafts.selected("dsh", &original), Value::Null);
        drafts.select(
            "codex",
            json!({"source":"codex","providerId":"a"}),
            &original,
        );
        assert!(!drafts.0.contains_key("codex"));
        assert!(drafts.0.contains_key("dsh"));
    }
    #[test]
    fn managed_neon_offers_only_verified_levels() {
        let mut app = TestAppContext::single();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (view, cx) = app.add_window_view(|window, cx| SettingsShell::new(commands, window, cx));
        let request = drain()
            .into_iter()
            .find_map(|cmd| {
                if let Command::GetProviderSettings { request_id } = cmd {
                    Some(request_id)
                } else {
                    None
                }
            })
            .unwrap();
        use matou_native_core::provider_config::{ProviderConfigLocale, ProviderConfigStore};
        let root = std::env::temp_dir().join(format!("neon-{}", uuid::Uuid::new_v4()));
        let store = ProviderConfigStore::new(&root, ProviderConfigLocale::En);
        let row = store.upsert(&json!({"cli":"codex","name":"Local","model":"existing","endpoint":"https://fixture.invalid","apiKey":"only-for-test",
            "agentCatalogs":{"antigravity":{"protocol":"gemini","models":[{"id":"gemini-4-neon","contextWindow":128000},{"id":"alternate","contextWindow":256000}]}}})).unwrap();
        let initial = serde_json::from_value(
            json!({"target":{"providerId":row["id"],"source":"codex","model":"gemini-4-neon"}}),
        )
        .unwrap();
        let snapshot = store
            .edit_agent_choice("antigravity", false, Some(&initial))
            .unwrap();
        cx.simulate_resize(size(px(1200.), px(950.)));
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                s.receive(
                    ProviderSettingsReply {
                        request_id: request,
                        result: ProviderSettingsResult::Snapshot(snapshot.clone()),
                    },
                    window,
                    cx,
                )
            });
            window.refresh();
            window.draw(app).clear();
        });
        // GPUI animations use std::time::Instant even under TestAppContext.
        std::thread::sleep(std::time::Duration::from_millis(
            super::SETTINGS_ANIMATION_MS + 10,
        ));
        cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear();
        });
        macro_rules! click {
            ($selector:literal) => {{
                let rect = cx.debug_bounds($selector).expect($selector);
                cx.simulate_click(rect.center(), Modifiers::none());
                cx.update(|window, app| {
                    window.refresh();
                    window.draw(app).clear();
                });
            }};
        }
        drain();
        click!("agent-tab-antigravity");
        if cfg!(target_os = "macos") {
            click!("agent-select-1-4");
            assert!(cx.debug_bounds("agent-choice-4-1").is_some());
            assert!(cx.debug_bounds("agent-choice-4-2").is_none());
            macro_rules! receive_draft {
                () => {{
                    let sent = drain();
                    let [
                        Command::SaveAgentChoice {
                            agent,
                            draft: true,
                            choice: Some(choice),
                            request_id,
                        },
                    ] = sent.as_slice()
                    else {
                        panic!("expected draft")
                    };
                    assert_eq!(agent, "antigravity");
                    let snapshot = store.edit_agent_choice(agent, true, Some(choice)).unwrap();
                    cx.update(|window, app| {
                        view.update(app, |s, cx| {
                            s.receive(
                                ProviderSettingsReply {
                                    request_id: *request_id,
                                    result: ProviderSettingsResult::Snapshot(snapshot),
                                },
                                window,
                                cx,
                            )
                        });
                        window.refresh();
                        window.draw(app).clear();
                    });
                }};
            }
            click!("agent-choice-4-1");
            receive_draft!();
            click!("agent-select-1-5");
            click!("agent-choice-5-1");
            receive_draft!();
            click!("agent-select-1-6");
            click!("agent-choice-6-1");
            receive_draft!();
        } else {
            assert!(cx.debug_bounds("agent-select-1-4").is_none());
            assert!(cx.debug_bounds("agent-select-1-5").is_none());
        }
        click!("agent-select-1-2");
        assert!(cx.debug_bounds("agent-choice-2-4").is_none());
        click!("agent-choice-2-2");
        let sent = drain();
        let [
            Command::SaveAgentChoice {
                agent,
                draft: true,
                choice: Some(choice),
                request_id,
            },
        ] = sent.as_slice()
        else {
            panic!("expected a single Neon draft")
        };
        assert_eq!(agent, "antigravity");
        assert_eq!(choice.effort.as_deref(), Some("medium"));
        assert_eq!(choice.target.model, "gemini-4-neon");
        assert_eq!(
            choice.context_window,
            cfg!(target_os = "macos").then_some(128000)
        );
        assert_eq!(
            choice.compaction_effort.as_deref(),
            cfg!(target_os = "macos").then_some("low")
        );
        let snapshot = store.edit_agent_choice(agent, true, Some(choice)).unwrap();
        assert!(
            store
                .agent_default(agent)
                .unwrap()
                .unwrap()
                .effort
                .is_none()
        );
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                s.receive(
                    ProviderSettingsReply {
                        request_id: *request_id,
                        result: ProviderSettingsResult::Snapshot(snapshot),
                    },
                    window,
                    cx,
                )
            });
            window.refresh();
            window.draw(app).clear();
        });
        click!("save-antigravity");
        let sent = drain();
        let [
            Command::SaveAgentChoice {
                agent,
                draft: false,
                choice: Some(saved),
                ..
            },
        ] = sent.as_slice()
        else {
            panic!("expected a single explicit save")
        };
        assert_eq!(saved, choice);
        let snapshot = store.edit_agent_choice(agent, false, Some(saved)).unwrap();
        let Command::SaveAgentChoice { request_id, .. } = &sent[0] else {
            unreachable!()
        };
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                s.receive(
                    ProviderSettingsReply {
                        request_id: *request_id,
                        result: ProviderSettingsResult::Snapshot(snapshot),
                    },
                    window,
                    cx,
                )
            });
            window.refresh();
            window.draw(app).clear();
        });
        click!("agent-select-1-0");
        click!("agent-choice-0-0");
        cx.update(|_, app| {
            assert_eq!(
                view.read(app).agents.sources.0.get("antigravity"),
                Some(&Value::Null)
            )
        });
        assert!(cx.debug_bounds("agy-managed-window").is_some());
        if cfg!(target_os = "macos") {
            assert!(cx.debug_bounds("agent-select-1-5").is_some());
        }
        click!("discard-antigravity");
        cx.update(|_, app| assert!(!view.read(app).agents.sources.0.contains_key("antigravity")));
        assert!(drain().is_empty());
        assert_eq!(
            cx.debug_bounds("agent-select-1-4").is_some(),
            cfg!(target_os = "macos")
        );
        click!("agent-select-1-1");
        click!("agent-choice-1-1");
        let edited = drain();
        let [
            Command::SaveAgentChoice {
                draft: true,
                choice: Some(other),
                request_id: draft_id,
                ..
            },
        ] = edited.as_slice()
        else {
            panic!("expected alternate model draft")
        };
        assert_eq!(other.target.model, "alternate");
        assert_eq!(other.context_window, None);
        assert_eq!(other.compaction, choice.compaction);
        assert_eq!(other.compaction_effort, choice.compaction_effort);
        let reopened = ProviderConfigStore::new(&root, ProviderConfigLocale::En);
        let route = reopened.agent_default("antigravity").unwrap().unwrap();
        assert_eq!(route.effort.as_deref(), Some("medium"));
        assert_eq!(route.target, choice.target);
        assert_eq!(route.context_window, choice.context_window);
        assert_eq!(
            route.compaction.and_then(|r| r.effort),
            choice.compaction_effort
        );
        assert!(reopened.agent_default("codex").unwrap().is_none());
        if cfg!(target_os = "macos") {
            let snapshot = store
                .edit_agent_choice("antigravity", true, Some(other))
                .unwrap();
            cx.update(|window, app| {
                view.update(app, |s, cx| {
                    s.receive(
                        ProviderSettingsReply {
                            request_id: *draft_id,
                            result: ProviderSettingsResult::Snapshot(snapshot),
                        },
                        window,
                        cx,
                    )
                });
                window.refresh();
                window.draw(app).clear();
            });
            click!("agent-select-1-0");
            click!("agent-choice-0-0");
            click!("save-antigravity");
            let saved = drain();
            let [
                Command::SaveAgentChoice {
                    draft: false,
                    choice: Some(native),
                    ..
                },
            ] = saved.as_slice()
            else {
                panic!("expected native default with summary")
            };
            assert_eq!(native.target.source, "agy-native");
            assert_eq!(native.context_window, None);
            assert_eq!(native.compaction, choice.compaction);
            reopened
                .edit_agent_choice("antigravity", false, Some(native))
                .unwrap();
            assert!(store.agent_default("antigravity").unwrap().is_none());
            assert_eq!(
                store.agy_summary(None).unwrap().unwrap().target,
                choice.compaction.clone().unwrap()
            );
            assert!(store.delete("codex", row["id"].as_str().unwrap()).is_err());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tabs_keep_pending_source_and_only_save_the_selected_model() {
        let mut app = TestAppContext::single();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (view, cx) = app.add_window_view(|window, cx| SettingsShell::new(commands, window, cx));
        let requests = drain();
        let summary_load = requests
            .iter()
            .find_map(|cmd| match cmd {
                Command::GetClaudeModelPreferences { request_id } => Some(*request_id),
                _ => None,
            })
            .unwrap();
        cx.update(|_, app| {
            view.update(app, |s, cx| {
                assert!(s.receive_model_preferences(
                    &super::ClaudeModelPreferencesReply {
                        roles: super::ClaudeRoleAssignmentsReply {
                            request_id: summary_load,
                            assignments: Some(Default::default()),
                            web_search: None,
                            error: None
                        },
                        compaction: Some(json!({"mode":"follow"}))
                    },
                    cx
                ))
            })
        });
        let load = requests
            .iter()
            .find_map(|cmd| {
                if let Command::GetClaudeRoleAssignments { request_id } = cmd {
                    Some(*request_id)
                } else {
                    None
                }
            })
            .unwrap();
        cx.update(|_, app| {
            view.update(app, |s, _| {
                // A load installs a baseline without returning a save notification.
                assert_eq!(
                    s.assignments.receive(super::ClaudeRoleAssignmentsReply {
                        request_id: load,
                        assignments: Some(Default::default()),
                        web_search: None,
                        error: None
                    }),
                    None
                );
                assert!(!s.assignments.provider_in_use("gateway", &s.providers));
            })
        });
        let request = requests
            .into_iter()
            .find_map(|cmd| {
                if let Command::GetProviderSettings { request_id } = cmd {
                    Some(request_id)
                } else {
                    None
                }
            })
            .unwrap();
        let mut snapshot = json!({"activeProviderIds":{"claude-code":"anthropic-official"},"providers":{"claude-code":[{"id":"anthropic-official","cli":"claude-code","name":"Official","endpoint":"https://api.anthropic.com","builtIn":true}],"codex":[{"cli":"codex","id":"gateway","name":"Local","endpoint":"http://127.0.0.1:19876","agentCatalogs":{"codex":{"protocol":"openai-responses","models":[{"id":"first","contextWindow":8192},{"id":"second","contextWindow":16384}]}}}]}});
        cx.simulate_resize(size(px(1200.), px(950.)));
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                s.receive(
                    ProviderSettingsReply {
                        request_id: request,
                        result: ProviderSettingsResult::Snapshot(snapshot.clone()),
                    },
                    window,
                    cx,
                )
            });
            window.refresh();
            window.draw(app).clear();
        });
        // GPUI animations use std::time::Instant even under TestAppContext.
        std::thread::sleep(std::time::Duration::from_millis(
            super::SETTINGS_ANIMATION_MS + 10,
        ));
        cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear();
        });
        macro_rules! click {
            ($selector:literal) => {{
                let rect = cx.debug_bounds($selector).expect($selector);
                cx.simulate_click(rect.center(), Modifiers::none());
                cx.update(|window, app| {
                    window.refresh();
                    window.draw(app).clear();
                });
            }};
        }
        drain();
        for tab in [
            "agent-tab-claude-code",
            "agent-tab-antigravity",
            "agent-tab-codex",
            "agent-tab-dsh",
        ] {
            let rect = cx.debug_bounds(tab).expect(tab);
            assert!(rect.size.width > px(100.));
            assert_eq!(
                rect.top(),
                cx.debug_bounds("agent-tab-codex").unwrap().top()
            );
        }
        use gpui::point;
        cx.update(|_, app| {
            view.update(app, |s, _| {
                s.set_claude_account_label(Some("Example profile".into()));
                assert!(s.local_identity("claude-code").contains("Example profile"));
                assert!(!s.local_identity("antigravity").contains("Example profile"));
                s.set_claude_account_label(None);
            })
        });
        let order =
            ["tier-0", "tier-2", "tier-3", "tier-1"].map(|key| cx.debug_bounds(key).unwrap());
        for pair in order.windows(2) {
            let pitch = pair[1].top() - pair[0].top();
            assert!((px(42.)..=px(44.)).contains(&pitch), "{order:?}");
        }
        let inspect = |cx: &mut gpui::VisualTestContext| {
            super::super::probe_provider_editor(|| {
                cx.update(|window, app| {
                    window.refresh();
                    window.draw(app).clear();
                });
            })
        };
        for tab in [
            "agent-tab-antigravity",
            "agent-tab-codex",
            "agent-tab-dsh",
            "agent-tab-claude-code",
        ] {
            let target = cx.debug_bounds(tab).unwrap();
            cx.simulate_click(target.center(), Modifiers::none());
            inspect(cx);
            for (selector, action) in [
                ("settings-add-provider", "添加供应商"),
                ("channel-edit-codex-gateway", "保存更改"),
            ] {
                let target = cx.debug_bounds(selector).unwrap();
                cx.simulate_click(target.center(), Modifiers::none());
                let form = inspect(cx);
                let panel = cx.debug_bounds("provider-setup-panel").unwrap();
                assert_eq!(panel.size.width, px(452.));
                assert_eq!(form.labels["save"], action);
                assert_eq!(form.labels["cancel"], "取消");
                assert!(!form.labels.contains_key("add-all"));
                assert!(!form.labels.contains_key("delete"));
                assert!(!form.labels.contains_key("context"));
                assert!(form.bounds["cancel"].right() < form.bounds["save"].left());
                if selector == "settings-add-provider" {
                    assert!(panel.size.height < px(580.), "{tab}: {panel:?}");
                    let advanced = form.bounds["recommendations"];
                    assert!(advanced.bottom() < form.bounds["cancel"].top());
                    cx.simulate_click(advanced.center(), Modifiers::none());
                    let expanded = inspect(cx);
                    assert_eq!(expanded.context_mode.as_deref(), Some("default"));
                    cx.update(|_, app| {
                        view.read(app)
                            .editor
                            .as_ref()
                            .unwrap()
                            .body_scroll
                            .scroll_to_bottom()
                    });
                    let picker = inspect(cx);
                    let choice = picker.bounds["context-512k"].center();
                    assert!(choice.y < picker.bounds["cancel"].top());
                    cx.simulate_click(choice, Modifiers::none());
                    assert_eq!(inspect(cx).context_mode.as_deref(), Some("512k"));
                    let toggle = inspect(cx).bounds["recommendations"].center();
                    cx.simulate_click(toggle, Modifiers::none());
                    assert!(!inspect(cx).labels.contains_key("context"));
                    let toggle = inspect(cx).bounds["recommendations"].center();
                    cx.simulate_click(toggle, Modifiers::none());
                    let reopened = inspect(cx);
                    assert_eq!(reopened.context_mode.as_deref(), Some("512k"));
                    cx.update(|_, app| {
                        view.read(app)
                            .editor
                            .as_ref()
                            .unwrap()
                            .body_scroll
                            .scroll_to_bottom()
                    });
                    let picker = inspect(cx);
                    cx.simulate_click(picker.bounds["context-default"].center(), Modifiers::none());
                    assert_eq!(inspect(cx).context_mode.as_deref(), Some("default"));
                    cx.simulate_click(picker.bounds["recommendations"].center(), Modifiers::none());
                    assert!(!inspect(cx).labels.contains_key("context"));
                } else {
                    assert!(!form.labels.contains_key("codex-effort"));
                    cx.simulate_click(form.bounds["recommendations"].center(), Modifiers::none());
                    assert!(inspect(cx).labels.contains_key("codex-effort"));
                }
                let cancel = inspect(cx).bounds["cancel"];
                cx.simulate_click(cancel.center(), Modifiers::none());
                inspect(cx);
                cx.update(|_, app| assert!(view.read(app).editor.is_none()));
                assert!(drain().is_empty());
            }
        }
        click!("settings-add-provider");
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                let editor = s.editor.as_ref().unwrap();
                assert!(editor.step == super::EditorStep::Form);
                assert!(editor.draft.id.is_none());
                s.editor_go_back(window, cx);
                assert!(s.editor.as_ref().unwrap().step == super::EditorStep::Pick);
                s.close_editor(window, cx);
            })
        });
        cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear();
        });
        click!("all-open");
        click!("all-cancel");
        assert!(drain().is_empty());
        cx.simulate_resize(size(px(1200.), px(565.)));
        cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear();
        });
        let before = cx.debug_bounds("tier-0").unwrap();
        let bar = cx.debug_bounds("agent-actions").unwrap();
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: point(bar.center().x, bar.top() - px(40.)),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-1500.))),
            ..Default::default()
        });
        cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear();
        });
        let after = cx.debug_bounds("tier-0").unwrap();
        assert!(
            after.top() < before.top() - px(50.),
            "{before:?} -> {after:?}"
        );
        assert_eq!(bar, cx.debug_bounds("agent-actions").unwrap());
        assert!(cx.debug_bounds("claude-summary").unwrap().bottom() <= bar.top());
        let fields = ["summary-provider", "summary-model", "summary-effort"]
            .map(|key| cx.debug_bounds(key).unwrap());
        for pair in fields.windows(2) {
            assert_eq!(pair[0].top(), pair[1].top());
            assert!(pair[0].right() < pair[1].left());
        }
        cx.update(|window, app| {
            view.read(app).scroll.set_offset(point(px(0.), px(0.)));
            window.refresh();
            window.draw(app).clear();
        });
        cx.simulate_resize(size(px(1200.), px(950.)));
        cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear();
        });
        click!("agent-tab-dsh");
        assert!(cx.debug_bounds("agent-account").is_some());
        let official = cx.debug_bounds("agent-official-card").unwrap();
        let api = cx.debug_bounds("agent-shared-card").unwrap();
        assert_eq!(official.size.width, api.size.width);
        assert_eq!(official.top(), api.top());
        assert!(cx.debug_bounds("agent-allocation").is_some());
        let summary = cx.debug_bounds("agent-summary").unwrap();
        assert!(summary.top() > cx.debug_bounds("agent-allocation").unwrap().bottom());
        assert!(summary.size.height > px(58.));
        assert!(cx.debug_bounds("channel-edit-codex-gateway").is_some());
        assert!(cx.debug_bounds("channel-delete-codex-gateway").is_some());
        click!("channel-edit-codex-gateway");
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                assert_eq!(
                    s.editor.as_ref().unwrap().draft.id.as_deref(),
                    Some("gateway")
                );
                assert!(s.agents.removal.is_none());
                s.close_editor(window, cx);
            })
        });
        cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear();
        });
        click!("agent-account");
        assert!(cx.debug_bounds("account-details").is_some());
        let expanded_top = cx.debug_bounds("agent-allocation").unwrap().top();
        click!("account-close");
        cx.update(|_, app| assert!(!view.read(app).agents.account_open));
        assert_eq!(
            cx.debug_bounds("agent-allocation").unwrap().top(),
            expanded_top
        );
        click!("agent-tab-codex");
        // GPUI retains debug bounds across recycled frames. Verify both state and layout.
        cx.update(|_, app| {
            let panel = &view.read(app).agents;
            assert_eq!(panel.tab, 2);
            assert!(!panel.account_open);
        });

        let bar = cx.debug_bounds("agent-actions").unwrap();
        assert!(bar.bottom() <= px(950.) && bar.top() > px(820.), "{bar:?}");
        click!("channel-delete-codex-gateway");
        assert!(cx.debug_bounds("remove-confirm").is_some());
        cx.update(|_, app| {
            let s = view.read(app);
            assert!(s.editor.is_none());
            assert!(s.removable_channel(&s.agents.removal.as_ref().unwrap().row));
        });
        click!("remove-cancel");
        cx.update(|_, app| assert!(view.read(app).agents.removal.is_none()));
        assert!(drain().is_empty());
        click!("agent-select-2-0");
        click!("agent-choice-0-1");
        click!("agent-tab-dsh");
        cx.update(|window, app| {
            assert_eq!(view.read(app).agents.tab, 3);
            assert_eq!(
                view.read(app).agent_references("codex", "gateway"),
                vec!["Codex"]
            );
            view.update(app, |s, cx| {
                s.set_skin(super::resolve_builtin_skin(super::AppTheme::Dark, 1), cx)
            });
            window.refresh();
            window.draw(app).clear();
        });
        click!("agent-tab-antigravity");
        cx.update(|_, app| assert_eq!(view.read(app).agents.tab, 1));
        click!("agent-tab-claude-code");
        cx.update(|_, app| assert_eq!(view.read(app).agents.tab, 0));
        click!("agent-tab-codex");
        cx.update(|_, app| {
            assert_eq!(
                view.read(app).agents.sources.0["codex"]["providerId"],
                "gateway"
            )
        });
        assert!(drain().is_empty());
        click!("channel-delete-codex-gateway");
        assert!(cx.debug_bounds("remove-blocked").is_some());
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                assert!(s.editor.is_none());
                assert!(!s.removable_channel(&s.agents.removal.as_ref().unwrap().row));
                assert_eq!(s.agent_references("codex", "gateway"), vec!["Codex"]);
                s.escape(window, cx);
                assert!(s.agents.removal.is_none());
            })
        });
        assert!(drain().is_empty());
        click!("agent-select-2-1");
        click!("agent-choice-1-1");
        let sent = drain();
        let [
            Command::SaveAgentChoice {
                request_id,
                agent,
                draft: true,
                choice: Some(choice),
            },
        ] = sent.as_slice()
        else {
            panic!("expected only a draft")
        };
        assert_eq!(agent, "codex");
        assert_eq!(choice.target.model, "second");
        snapshot["agentSettings"]["codex"]["draft"] = json!(choice);
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                s.receive(
                    ProviderSettingsReply {
                        request_id: *request_id,
                        result: ProviderSettingsResult::Snapshot(snapshot.clone()),
                    },
                    window,
                    cx,
                )
            });
            window.refresh();
            window.draw(app).clear();
        });
        assert_eq!(cx.debug_bounds("agent-actions").unwrap(), bar);
        click!("save-codex");
        let sent = drain();
        let [
            Command::SaveAgentChoice {
                agent,
                draft: false,
                choice: Some(saved),
                request_id,
            },
        ] = sent.as_slice()
        else {
            panic!("expected explicit save")
        };
        assert_eq!(agent, "codex");
        assert_eq!(saved, choice);
        snapshot["agentSettings"]["codex"] = json!({"default":saved});
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                s.receive(
                    ProviderSettingsReply {
                        request_id: *request_id,
                        result: ProviderSettingsResult::Snapshot(snapshot),
                    },
                    window,
                    cx,
                )
            });
            window.refresh();
            window.draw(app).clear();
        });
        click!("agent-select-2-4");
        click!("agent-choice-4-2");
        let edit_window = |text: &str, cx: &mut gpui::VisualTestContext| {
            cx.update(|window, app| {
                let input = view.read(app).agents.windows["codex"].input.clone();
                input.update(app, |input, cx| input.replace_document(text, cx));
                window.refresh();
                window.draw(app).clear();
            });
        };
        edit_window("16385", cx);
        assert!(cx.debug_bounds("agent-window-invalid").is_some());
        assert!(drain().is_empty());
        edit_window("12000", cx);
        click!("agent-tab-dsh");
        click!("agent-tab-codex");
        assert!(drain().is_empty());
        click!("save-codex");
        let sent = drain();
        let [
            Command::SaveAgentChoice {
                agent,
                draft: false,
                choice: Some(window),
                ..
            },
        ] = sent.as_slice()
        else {
            panic!("expected a single window save")
        };
        assert_eq!(agent, "codex");
        assert_eq!(window.context_window, Some(12000));
        assert_eq!(window.target, saved.target);
        if cfg!(target_os = "macos") {
            let Command::SaveAgentChoice { request_id, .. } = &sent[0] else { unreachable!() };
            cx.update(|win, app| {
                view.update(app, |s, cx| {
                    let mut result = json!({"providers":{"codex":s.providers.shared}});
                    result["agentSettings"]["codex"]["default"] = json!(window);
                    s.receive(ProviderSettingsReply {
                        request_id: *request_id,
                        result: ProviderSettingsResult::Snapshot(result),
                    }, win, cx);
                });
                win.refresh();
                win.draw(app).clear();
            });
            click!("agent-select-2-5");
            click!("agent-choice-5-1");
            let sent = drain();
            let [Command::SaveAgentChoice { choice: Some(draft), draft: true, .. }] = sent.as_slice() else {
                panic!("expected a separate Codex compaction draft");
            };
            assert_eq!(draft.target, saved.target);
            assert_eq!(draft.compaction.as_ref().unwrap().model, "first");
            assert!(draft.compaction_effort.is_none());
        }
    }

    #[test]
    fn claude_footer_discards_or_saves_only_changed_compaction() {
        let mut app = TestAppContext::single();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (view, cx) = app.add_window_view(|window, cx| SettingsShell::new(commands, window, cx));
        let id = drain()
            .into_iter()
            .find_map(|cmd| match cmd {
                Command::GetClaudeModelPreferences { request_id } => Some(request_id),
                _ => None,
            })
            .unwrap();
        let reply = |request_id, compaction| super::ClaudeModelPreferencesReply {
            roles: super::ClaudeRoleAssignmentsReply {
                request_id,
                assignments: Some(Default::default()),
                web_search: None,
                error: None,
            },
            compaction: Some(compaction),
        };
        cx.update(|_, app| {
            view.update(app, |s, cx| {
                assert!(s.receive_model_preferences(
                    &reply(
                        id,
                        json!({"mode":"custom","providerId":"sample","model":"mini"})
                    ),
                    cx
                ));
                s.compaction.draft.as_mut().unwrap().mode = "follow".into();
                assert!(s.compaction_dirty());
                s.assignment_action(&super::AssignmentAction::Restore, None, cx);
                assert!(!s.compaction_dirty());
                assert_eq!(s.compaction.draft.as_ref().unwrap().model, "mini");
                assert!(drain().is_empty());
                s.compaction.draft.as_mut().unwrap().mode = "follow".into();
                s.assignment_action(&super::AssignmentAction::Save, None, cx);
                let sent = drain();
                let [
                    Command::SetClaudeModelPreferences {
                        request_id,
                        assignments,
                        web_search: None,
                        compaction: Some(summary),
                    },
                ] = sent.as_slice()
                else {
                    panic!("expected one summary-only write")
                };
                assert!(assignments.is_null());
                assert_eq!(summary["mode"], "follow");
                assert!(s.receive_model_preferences(&reply(*request_id, summary.clone()), cx));
                assert!(!s.compaction_dirty());
            })
        });
    }

    #[test]
    fn window_presets_respect_model_limit_and_keep_an_existing_custom_value() {
        for cap in [1_000_000, 1_048_576] {
            let options =
                super::window_options("antigravity", cap, None, super::InterfaceLocale::Chinese);
            assert_eq!(options.last().unwrap(), &("1M".into(), json!(1_000_000)));
        }
        let choices = super::window_options(
            "codex",
            200_000,
            Some(96_000),
            super::InterfaceLocale::Chinese,
        );
        let values = choices.into_iter().map(|(_, v)| v).collect::<Vec<_>>();
        assert_eq!(
            json!(values),
            json!([null, 128000, 200000, 96000, "custom"])
        );
    }
}
