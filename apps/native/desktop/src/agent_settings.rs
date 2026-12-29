//! Shared connection directory and independent main-session choices.
//! Claude uses the existing assignment, search and compaction editors.
use super::*;
#[path = "agent_allocation.rs"]
mod allocation;
use allocation::*;
use matou_native_core::provider_config::{preset_chat_endpoint, chat_fallback, ANTIGRAVITY_SUBSCRIPTION, CODEX_SUBSCRIPTION, ProviderConfigStore, managed_subscription_catalog};
use matou_native_desktop::provider_context_editor::compact_tokens;

const AGY_MANAGED: bool = ProviderConfigStore::AGY_MANAGED;

pub(super) const TABS: [(&str, &str, &str); 4] = [
    ("claude-code", "Claude Code", "anthropic-messages"),
    ("antigravity", "Antigravity", "gemini"),
    ("codex", "Codex", "openai-responses"),
    ("dsh", "DSH", "openai-completions"),
];

pub(super) const PROTOCOL_LABELS: [&str; 4] = [
    "Anthropic Messages",
    "Gemini",
    "OpenAI Responses",
    "OpenAI Completions",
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
    pub(super) dsh_profiles: Vec<String>,
    pub(super) dsh_selected: Option<String>,
    pub(super) dsh_busy: bool,
    pub(super) dsh_error: Option<&'static str>,
    sources: SourceDrafts,
    pending_summary: HashSet<&'static str>,
    picker: Option<(Field, usize, usize)>,
    render_row: usize,
    model_dialog: Option<ModelDialog>,
    bounds: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    scroll: ScrollHandle,
    buttons: std::collections::HashMap<String, FocusHandle>,
    catalog_open: bool,
    search_catalog: bool,
    endpoints: Option<[Entity<RenameInput>; 2]>,
    new_fields: Option<[Entity<RenameInput>; 3]>,
    catalogs: std::collections::HashMap<String, (Entity<RenameInput>, Entity<RenameInput>)>,

    editing: HashMap<String, Value>,
    submitted: Option<(String, Vec<Value>)>,
    windows: HashMap<String, WindowEdit>,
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
        let max_label = compact_tokens(limit);
        let mut options = vec![(
            format!("{} · {max_label}", l.text("默认", "Default")),
            Value::Null,
        )];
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
        if !options.iter().any(|(lbl, v)| *v == limit || *lbl == max_label) {
            options.push((max_label, json!(limit)));
        }
        if let Some(n) = current
            && n > 0
            && n <= limit
            && !options.iter().any(|(_, v)| *v == n)
        {
            options.push((compact_tokens(n), json!(n)));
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
    options.push((compact_tokens(limit), json!(limit)));
    if let Some(n) = current
        && !options.iter().any(|(_, v)| *v == n)
    {
        options.push((compact_tokens(n), json!(n)));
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
        _ => l.text("跟随原生", "Native"),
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

pub(super) fn automatic_main(row: &Value, agent: &str) -> bool {
    let catalog = &row["agentCatalogs"][agent];
    if catalog["searchModels"].is_array() || catalog["searchEndpoint"].is_string() {
        return false;
    }
    match agent {
        "dsh" => row["automaticChat"] == true,
        "claude-code" if row["cli"] == agent => row["automaticChat"] == true && catalog.is_null(),
        _ => chat_fallback(row, agent).is_some(),
    }
}

fn automatic_limit(draft: &ProviderDraft) -> Option<u64> {
    let id = draft.model.trim();
    draft.model_metadata(id).and_then(|m| m["contextWindow"].as_u64())
        .or_else(|| matou_native_core::provider_config::preset_limit(&draft.endpoint, id))
}

fn catalog_models<'a>(row: &'a Value, agent: &str, protocol: &str) -> Option<&'a Vec<Value>> {
    let fallback = matou_native_core::provider_config::chat_fallback(row, agent).or_else(|| matou_native_core::provider_config::upstream_fallback(row, agent));
    let catalog = fallback.unwrap_or(&row["agentCatalogs"][agent]);
    (fallback.is_some() || catalog["protocol"] == protocol)
        .then(|| catalog["models"].as_array())
        .flatten()
        .filter(|m| !m.is_empty())
}

// Account entitlements are projected independently for each receiving agent.
// Own-brand managed subscriptions stay out of their home agent tab so the user
// never sees duplicate native + managed entries for the same service.
fn main_sources<'a>(
    agent: &str,
    providers: &'a super::ProviderSettings,
) -> std::borrow::Cow<'a, [Value]> {
    let mut rows = std::borrow::Cow::Borrowed(providers.shared.as_slice());
    for account in providers.providers() {
        if account["subscription"]["provider"].as_str() == Some(agent) {
            continue;
        }
        if let Some(mut row) = managed_subscription_catalog(account, agent) {
            let home = if account["subscription"]["provider"] == "codex" { "ChatGPT" } else { "Antigravity" };
            let name = row["name"].as_str().unwrap_or(home);
            if !name.to_ascii_lowercase().starts_with(&home.to_ascii_lowercase()) {
                row["name"] = json!(format!("{home} · {name}"));
            }
            rows.to_mut().push(row);
        }
    }
    rows
}

pub(crate) fn route_badge(row: &Value, agent: &str, locale: InterfaceLocale) -> &'static str {
    let source = row["source"].as_str().or_else(|| row["cli"].as_str()).unwrap_or_default();
    let home = match source {
        "codex-subscription" => Some("codex"),
        "antigravity-subscription" => Some("antigravity"),
        _ if row["kind"] == "subscription" => row["subscription"]["provider"].as_str(),
        _ => None,
    };
    if let Some(home) = home {
        return if home == agent { locale.text("受管订阅", "Subscription") }
            else { locale.text("跨端订阅", "Cross-agent sub") };
    }
    if row["viaChat"] == true || row["upstreamProtocol"].is_string() || chat_fallback(row, agent).is_some() || matou_native_core::provider_config::upstream_fallback(row, agent).is_some() {
        locale.text("协议转换", "Converted")
    } else { locale.text("直连", "Direct") }
}

fn targeted_efforts(
    agent: &str,
    target: &Value,
    sources: &[Value],
    locale: InterfaceLocale,
) -> Vec<(String, Value)> {
    let declared = sources.iter()
        .find(|p| p["cli"] == target["source"] && p["id"] == target["providerId"])
        .and_then(|provider| matou_native_core::provider_config::effort_options(provider,agent,target["model"].as_str()?));
    let label = match &declared {
        None if target["model"].is_string() => locale.text("档位未确认", "Unverified"),
        Some(levels) if levels.is_empty() => locale.text("模型默认", "Model default"),
        _ => locale.text("跟随原生", "Native"),
    };
    let mut choices = vec![(label.to_string(),Value::Null)];
    choices.extend(declared.unwrap_or_default().into_iter().map(|level| (editor_effort_name(level,locale).to_owned(),json!(level))));
    choices
}

fn group() -> Div {
    div().flex().items_center().flex_wrap().gap(px(6.))
}
fn field_box(
    input: Entity<RenameInput>,
    window: &Window,
    colors: &EditorColors,
    cx: &mut App,
) -> Div {
    div()
        .min_w(px(118.))
        .flex_1()
        .child(rename_field(input, 34., 9., window, colors, cx))
}

impl SettingsShell {
    pub(super) fn update_agent_notice(&mut self, update: &ProviderUpdate, cx: &mut Context<Self>) {
        if let ProviderUpdate::AllocationSaved(agent) = update {
            self.agents.windows.retain(|k, _| !belongs(k, agent));
            self.agents.sources.0.retain(|k, _| !belongs(k, agent));
            self.agents.pending_summary.remove(agent.as_str());
        }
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
                .top(px(10.))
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

    pub(crate) fn claude_account_changed(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        self.set_claude_account_label(name);
        self.assignments.invalidate_account_catalog();
        self.load_assignment_catalog(true, cx);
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
        if self.agents.tab == 0
            && work.id.as_deref() == Some("anthropic-official")
            && !work.is_codex()
        {
            if let Some(handle) = self.agents.buttons.get("agent-account") {
                order.push(handle.clone());
            }
            return;
        }
        if work.id.is_none() && self.agents.tab != 0 && preset_chat_endpoint(&work.endpoint).is_some() {
            if !work.model.trim().is_empty() && automatic_limit(work).is_none()
                && let Some(inputs) = &self.agents.new_fields {
                order.push(inputs[0].read(cx).focus.clone());
            }
            return;
        }
        if work.id.is_none() && self.agents.tab != 0 {
            if let Some(fields) = &self.agents.new_fields {
                if automatic_limit(work).is_none() || !fields[0].read(cx).text.is_empty() {
                    order.push(fields[0].read(cx).focus.clone());
                }
                if let Some(handle) = self.agents.buttons.get("catalog-toggle") { order.push(handle.clone()); }
                if !self.agents.catalog_open { return; }
            }
        }
        if self.providers.shared.iter().any(|row| row["cli"] == work.cli
            && row["id"] == work.id.as_deref().unwrap_or_default()
            && automatic_main(row, TABS[self.agents.tab].0)) {
            return;
        }
        let has_catalog = work.id.as_deref().is_some_and(|id| {
            self.providers
                .shared
                .iter()
                .any(|r| r["cli"] == work.cli && r["id"] == id)
        });
        if has_catalog && let Some(handle) = self.agents.buttons.get("catalog-toggle") {
            order.push(handle.clone());
        }
        if has_catalog && !self.agents.catalog_open {
            return;
        }
        if let Some(inputs) = &self.agents.endpoints {
            for input in inputs.iter().take(if self.agents.tab == 0 { 1 } else { 2 }) {
                order.push(input.read(cx).focus.clone());
            }
        }
        if let Some(inputs) = &self.agents.new_fields {
            for input in &inputs[1..] {
                order.push(input.read(cx).focus.clone());
            }
        }
        let Some(id) = work.id.as_deref() else { return };
        let agent = TABS[self.agents.tab].0;
        if self.agents.tab != 0 {
            for k in ["catalog-main", "catalog-search"] {
                if let Some(h) = self.agents.buttons.get(k) {
                    order.push(h.clone());
                }
            }
        }
        let key = format!(
            "{agent}/{}/{id}{}",
            work.cli,
            if self.agents.search_catalog {
                "/search"
            } else {
                ""
            }
        );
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
            && let Some(models) = row["agentCatalogs"][agent][if self.agents.search_catalog {
                "searchModels"
            } else {
                "models"
            }]
            .as_array()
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
        let profile_keys = (0..self.agents.dsh_profiles.len())
            .map(|i| format!("dsh-profile-{i}"))
            .collect::<Vec<_>>();
        let dsh_keys = std::iter::once("account-details")
            .chain(profile_keys.iter().map(String::as_str))
            .chain(["account-close"])
            .collect::<Vec<_>>();
        let modal = self.model_focus_keys();
        let modal_keys = modal.iter().map(String::as_str).collect::<Vec<_>>();
        let keys: &[&str] = if self.agents.model_dialog.is_some() {
            self.close_agent_picker(cx);
            &modal_keys
        } else if let Some(dialog) = &self.agents.removal {
            if self.removable_channel(&dialog.row) {
                &["remove-cancel", "remove-accept"]
            } else {
                &["remove-cancel"]
            }
        } else if self.agents.account_open {
            if self.agents.tab == 0 {
                &["account-details", "manage-claude", "account-close"]
            } else if self.agents.tab == 3 {
                &dsh_keys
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

    pub(super) fn local_identity(&self, agent: &str) -> String {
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
        if agent == "codex"
            && let Some(line) = self.codex_official_identity_line()
        {
            return line;
        }
        if agent == "antigravity"
            && let Some(line) = self.agy_official_identity_line()
        {
            return line;
        }
        if agent == "dsh" {
            if let Some(name) = self
                .agents
                .dsh_selected
                .as_deref()
                .filter(|n| !n.is_empty())
            {
                return format!("{} · {name}", l.text("当前配置", "Current profile"));
            }
            if self.agents.dsh_busy {
                return l.text("正在读取本机配置…", "Reading local profiles…").to_owned();
            }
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

    pub(super) fn account_button(&mut self, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = if self.agents.tab == 3 {
            self.locale.text("管理配置", "Profile")
        } else {
            self.locale.text("管理账号", "Account")
        };
        self.agent_button(
            "agent-account".into(),
            label.into(),
            self.agents.account_open,
            |this, cx| {
                this.agents.account_open = !this.agents.account_open;
                if this.agents.account_open && this.agents.tab == 3 {
                    this.dsh_profiles(None, cx);
                }
            },
            cx,
        )
    }

    pub(super) fn dsh_profiles(&mut self, choice: Option<String>, cx: &mut Context<Self>) {
        use matou_native_runtime::dsh_launch;
        if self.agents.dsh_busy {
            return;
        }
        let Some(root) = self.data_root.clone() else {
            return;
        };
        self.agents.dsh_busy = true;
        self.agents.dsh_error = None;
        let worker = cx.background_executor().spawn(async move {
            let env = std::env::vars_os().collect::<std::collections::BTreeMap<_, _>>();
            let failed = choice
                .is_some_and(|name| dsh_launch::choose_profile(&root, &name, env.clone()).is_err());
            (dsh_launch::profiles(&root, &env).ok(), failed)
        });
        cx.spawn(async move |this, cx| {
            let (result, failed) = worker.await;
            let _ = this.update(cx, |this, cx| {
                let panel = &mut this.agents;
                (panel.dsh_selected, panel.dsh_profiles) = result
                    .map(|(name, names)| (Some(name), names))
                    .unwrap_or_default();
                if failed {
                    panel.dsh_error = Some(this.locale.text(
                        "未能验证或保存此配置，请检查 DSH 终端界面。",
                        "Could not verify or save this profile. Check the DSH TUI.",
                    ));
                }
                panel.dsh_busy = false;
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn agent_usage(&self, row: &Value) -> Vec<&'static str> {
        let (agent, _, _) = TABS[self.agents.tab];
        let slots = &self.providers.agents[agent];
        let plan = &slots["allocation"];
        let matches = |target: &Value| {
            if row["builtIn"] == true {
                target.is_null() || *target == native_target(agent)
            } else {
                let source_matches = target["source"] == row["cli"]
                    || row["kind"] == "subscription"
                        && matches!(target["source"].as_str(), Some("codex-subscription" | "antigravity-subscription"));
                source_matches && target["providerId"] == row["id"]
            }
        };
        let mut used = Vec::new();
        if matches(plan["defaultIndex"].as_u64()
            .and_then(|i| plan["rows"].get(i as usize))
            .map(|row| &row["target"])
            .unwrap_or(&slots["default"]["target"]))
        {
            used.push(self.locale.text("主模型", "Main model"));
        }
        let saved = if plan.is_object() {
            plan
        } else {
            &slots["default"]
        };
        for (field, label) in [
            ("compaction", self.locale.text("对话压缩", "Compaction")),
            ("webSearch", self.locale.text("网页搜索", "Web search")),
        ] {
            if saved[field].is_object() && matches(&saved[field]) {
                used.push(label);
            }
        }
        used
    }

    pub(super) fn agent_capacity(&self, row: &Value) -> String {
        let (agent, _, protocol) = TABS[self.agents.tab];
        let saved = &self.providers.agents[agent]["default"];
        let label = route_badge(row, agent, self.locale);
        let projected = managed_subscription_catalog(row, agent);
        let row = projected.as_ref().unwrap_or(row);
        if row["builtIn"] == true {
            return native_source(agent, self.locale).into();
        }
        let catalog = &row["agentCatalogs"][agent];
        let Some(models) = catalog_models(row, agent, protocol) else {
            let status = if catalog.is_object() && catalog["protocol"] != protocol {
                self.locale.text("协议不兼容", "Incompatible")
            } else {
                if catalog["searchModels"]
                    .as_array()
                    .is_some_and(|m| !m.is_empty())
                {
                    self.locale.text("仅配置搜索型号", "Search models only")
                } else {
                    self.locale.text("未配置型号", "No models")
                }
            };
            return format!("{label} · {status}");
        };
        let target = &saved["target"];
        let active = target["source"] == row["cli"] && target["providerId"] == row["id"];
        if active
            && let Some(limit) = saved["contextWindow"].as_u64().or_else(|| {
                models.iter().find(|m| m["id"] == target["model"])?["contextWindow"].as_u64()
            })
        {
            return format!("{label} · {}", compact_tokens(limit));
        }
        let limits = models
            .iter()
            .filter_map(|model| model["contextWindow"].as_u64());
        match (limits.clone().min(), limits.max()) {
            (Some(min), Some(max)) if min != max => {
                format!("{label} · {}–{}", compact_tokens(min), compact_tokens(max))
            }
            (Some(n), _) => format!("{label} · {}", compact_tokens(n)),
            _ => label.into(),
        }
    }

    pub(super) fn account_dialog(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        if self.agents.account_open && self.page == SettingsPage::ClaudeCode {
            let (agent, name, _) = TABS[self.agents.tab];
            let l = self.locale;
            let p = self.skin.palette.workspace;
            let help=match agent{
                "claude-code"=>l.text("直接在上方「Anthropic 官方」行内展开账号列表即可切换、添加和查看额度。切换会改变本机默认账号。","Expand \"Anthropic (official)\" above to switch, add, or inspect Claude accounts. Switching changes the device default."),
                "antigravity"=>l.text("使用 Antigravity 管理 Google 登录，或在「已接入通道」中管理共享订阅账号。沿用本机设置也可能使用网关。","Manage Google sign-in in Antigravity or shared subscription accounts in Connected providers. Local settings may use a gateway."),
                "codex"=>l.text("可在「已接入通道」中直接新增或展开切换 ChatGPT / Antigravity 订阅账号，再在这里选用模型。选择本机配置则由 Codex 自行登录。","Add or switch shared ChatGPT / Antigravity accounts directly in Connected providers. Local mode uses Codex sign-in."),
                _=>l.text("选择新会话使用的配置。已有会话沿用原配置，不修改 DSH 文件。","Choose a profile for new sessions. Existing sessions keep their profile. DSH files stay unchanged.")};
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
                    if this.agents.tab == 3 {
                        this.dsh_profiles(None, cx);
                    }
                    this.refresh_agent_diagnostics(cx);
                    cx.notify();
                },
                cx,
            );
            let profiles = (agent == "dsh").then(|| {
                let mut list = div()
                    .id("dsh-profiles")
                    .max_h(px(180.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(4.));
                if self.agents.dsh_busy {
                    list = list.child(l.text("检查中…", "Checking…"));
                } else if self.agents.dsh_profiles.is_empty() {
                    list = list.child(l.text("未找到本机配置", "No local profiles found"));
                } else {
                    if let Some(name) = &self.agents.dsh_selected
                        && !self.agents.dsh_profiles.contains(name)
                    {
                        list = list.child(format!(
                            "{} · {name}",
                            l.text("当前配置不可用", "Profile unavailable")
                        ));
                    }
                    for (i, name) in self.agents.dsh_profiles.clone().into_iter().enumerate() {
                        let selected = self.agents.dsh_selected.as_ref() == Some(&name);
                        list = list.child(
                            self.agent_button(
                                format!("dsh-profile-{i}"),
                                name.clone(),
                                selected,
                                move |this, cx| this.dsh_profiles(Some(name.clone()), cx),
                                cx,
                            )
                            .flex_shrink_0()
                            .overflow_hidden(),
                        );
                    }
                }
                list.children(self.agents.dsh_error)
            });
            let mut actions = group().child(check);
            if agent == "claude-code" {
                actions = actions.child(self.agent_button(
                    "manage-claude".into(),
                    l.text("打开账号管理", "Manage accounts").into(),
                    false,
                    |this, cx| {
                        this.agents.account_open = false;
                        this.inline_accounts.expanded = Some("anthropic-official".into());
                        cx.emit(SettingsShellEvent::ClaudeAccountAction(
                            matou_native_runtime::claude_accounts::ClaudeAccountCommand::List,
                        ));
                        cx.notify();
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
                            .children(profiles)
                            .children(self.agents.error)
                            .child(actions.justify_end()),
                    ),
            );
        }
        None
    }

    pub(super) fn request_shared_removal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.editor else { return };
        let Some(row) = self.providers.shared.iter().find(|r| {
            r["cli"] == editor.draft.cli
                && r["id"] == editor.draft.id.as_deref().unwrap_or_default()
        }) else {
            return;
        };
        self.agents.removal = Some(Removal {
            row: row.clone(),
            opener: editor.focus.delete.clone(),
            error: None,
        });
        let cancel = self
            .agents
            .buttons
            .entry("remove-cancel".into())
            .or_insert_with(|| cx.focus_handle().tab_stop(true));
        window.focus(cancel);
        cx.notify();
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
        // The Claude projection may include derived rows for Codex connections.
        // Show each editable connection once, in its original provider order.
        if self.agents.tab == 0 {
            return self
                .providers
                .providers()
                .iter()
                .filter(|r| r.get("sharedProviderId").is_none())
                .chain(self.providers.shared.iter().filter(|r| r["cli"] != "claude-code"))
                .cloned()
                .collect();
        }
        let agent = TABS[self.agents.tab].0;
        let l = self.locale;
        let name = match agent {
            "antigravity" => l.text("Google 官方订阅", "Google subscription"),
            "codex" => l.text("ChatGPT 官方", "ChatGPT official"),
            _ => l.text("DSH 原生配置", "DSH native profile"),
        };
        let mut rows = vec![json!({"builtIn":true,"id":agent,"name":name})];
        rows.extend(self.providers.shared.iter().cloned());
        rows.extend(
            self.providers
                .providers()
                .iter()
                .filter(|row| {
                    row["kind"] == "subscription"
                        && row["subscription"]["provider"].as_str() != Some(agent)
                })
                .cloned(),
        );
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
                    self.agents.sources.0.iter().any(|(k, staged)| {
                        belongs(k, key) && staged["source"] == source && staged["providerId"] == id
                    }) || ["default", "draft", "allocation", "allocationDraft"]
                        .iter()
                        .any(|slot| {
                            let data = &self.providers.agents[key][slot];
                            references(data, source, id)
                                || (source == "claude-code"
                                    && (references(data, CODEX_SUBSCRIPTION, id)
                                        || references(data, "antigravity-subscription", id)))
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
        let remove_model =
            key.starts_with("remove-") && key.chars().last().is_some_and(|c| c.is_ascii_digit());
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
            .hover(move |s| s.border_color(rgba(color.accent)))
            .when(!remove_model, |b| b.child(label))
            .when(remove_model, |b| {
                b.px(px(6.))
                    .h(px(32.))
                    .items_center()
                    .border_color(rgba(0))
                    .bg(rgba(0))
                    .child(icon("trash-2", 14., color.muted >> 8))
            });
        if self.busy() || self.providers.is_reading() {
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
        let mut row = group().mt(px(16.));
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
                let slots = &self.providers.agents[agent];
                slots["draft"].is_object()
                    || slots["allocationDraft"].is_object()
                    || self.agents.pending_summary.contains(agent)
                    || self
                        .agents
                        .sources
                        .0
                        .keys()
                        .chain(self.agents.windows.keys())
                        .any(|key| belongs(key, agent))
            };
            let button = self.agent_button(
                format!("agent-tab-{agent}"),
                name.into(),
                i == self.agents.tab,
                move |this, cx| {
                    this.agents.tab = i;
                    this.agents.picker = None;
                    this.agents.account_open = false;
                    this.agents.toast = None;
                    this.compaction.open = None;
                    this.inline_accounts.expanded = None;
                    if i == 3 && this.agents.dsh_selected.is_none() && this.agents.dsh_profiles.is_empty() {
                        this.dsh_profiles(None, cx);
                    }
                },
                cx,
            );
            row = row.child(button.relative().when(dirty, |button| {
                button.child(
                    div()
                        .absolute()
                        .top(px(4.))
                        .right(px(4.))
                        .size(px(4.))
                        .rounded_full()
                        .bg(rgba(self.skin.palette.workspace.accent)),
                )
            }));
        }
        row
    }

    pub(super) fn clear_catalog_editor(&mut self) {
        self.agents.catalog_open = false;
        self.agents.search_catalog = false;
        self.agents.endpoints = None;
        self.agents.new_fields = None;
        self.agents.catalogs.clear();
        self.agents.editing.clear();
        self.agents.submitted = None;
        self.agents.error = None;
    }
    fn model_inputs_dirty(&self, cx: &App) -> bool {
        self.agents.catalogs.iter().any(|(key, (model, limit))| {
            let original = self.agents.editing.get(key).unwrap_or(&Value::Null);
            model.read(cx).text.trim() != original["id"].as_str().unwrap_or_default()
                || limit.read(cx).text.trim()
                    != original["contextWindow"]
                        .as_u64()
                        .map(|n| n.to_string())
                        .unwrap_or_default()
        })
    }
    pub(super) fn catalog_dirty(&self, cx: &App) -> bool {
        if self.model_inputs_dirty(cx)
            || self
                .agents
                .new_fields
                .as_ref()
                .is_some_and(|fields| fields.iter().any(|e| !e.read(cx).text.trim().is_empty()))
        {
            return true;
        }
        let (Some(paths), Some(editor)) = (&self.agents.endpoints, &self.editor) else {
            return false;
        };
        let cat = self
            .providers
            .shared
            .iter()
            .find(|r| {
                r["cli"] == editor.draft.cli
                    && r["id"] == editor.draft.id.as_deref().unwrap_or_default()
            })
            .map(|r| &r["agentCatalogs"][TABS[self.agents.tab].0])
            .unwrap_or(&Value::Null);
        ["endpoint", "searchEndpoint"]
            .iter()
            .enumerate()
            .any(|(i, k)| paths[i].read(cx).text.trim() != cat[*k].as_str().unwrap_or_default())
    }
    pub(super) fn apply_catalog_form(
        &self,
        draft: &mut ProviderDraft,
        cx: &App,
    ) -> Result<(), String> {
        if self.model_inputs_dirty(cx) {
            return Err(self
                .locale
                .text(
                    "请先添加或保存正在编辑的型号。",
                    "Finish adding or saving the model first.",
                )
                .into());
        }
        if draft.id.is_none() && self.agents.tab != 0 && preset_chat_endpoint(&draft.endpoint).is_some() {
            let model = draft.model.trim();
            if model.is_empty() { return Ok(()); }
            let limit = automatic_limit(draft).or_else(|| {
                self.agents.new_fields.as_ref()?[0].read(cx).text.trim().parse::<u64>().ok().filter(|n| *n > 0 && *n <= i64::MAX as u64)
            }).ok_or_else(|| self.locale.text("未获取到上下文窗口，请补充模型上限。", "Enter the missing context limit.").to_owned())?;
            let metadata = draft.fetched_metadata.get_or_insert_with(|| json!([]));
            let models = metadata.as_array_mut().ok_or_else(|| "Invalid model catalog".to_owned())?;
            if let Some(item) = models.iter_mut().find(|m| m["id"] == model) {
                item["contextWindow"] = json!(limit);
            } else {
                models.push(json!({"id":model,"contextWindow":limit}));
            }
            return Ok(());
        }
        let Some(paths) = &self.agents.endpoints else {
            return Ok(());
        };
        let (agent, _, protocol) = TABS[self.agents.tab];
        let text = |e: &Entity<RenameInput>| e.read(cx).text.trim().to_owned();
        let main = text(&paths[0]);
        let search = text(&paths[1]);
        let mut cat = json!({"protocol":protocol,"models":[]});
        let mut item = None;
        if let Some(fields) = &self.agents.new_fields {
            // A row stored in claude-code is already trusted by all four Claude tiers.
            // Use the other shared directory until Messages is explicitly confirmed.
            draft.cli = "codex".into();
            // A successful probe supplies the protocol. The tab that opened the
            // editor alone cannot attest to a native endpoint.
            if main.is_empty() && search.is_empty()
                && fields.iter().all(|field| text(field).is_empty())
                && draft.catalog_patch.as_ref().is_some_and(|catalogs| {
                    catalogs.as_object().is_some_and(|map| map.values().any(|catalog| {
                        catalog["models"].as_array().is_some_and(|models| {
                            models.iter().any(|model| model["id"] == draft.model.trim())
                        })
                    }))
                })
            {
                return Ok(());
            }
            let limit = |field: &Entity<RenameInput>| {
                text(field)
                    .parse::<u64>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| {
                        self.locale
                            .text(
                                "请填写型号的最大窗口（正整数）。",
                                "Enter a positive model token limit.",
                            )
                            .to_owned()
                    })
            };
            if draft.model.trim().is_empty() {
                return Err(self
                    .locale
                    .text("请填写默认模型 ID。", "Enter the default model ID.")
                    .into());
            }
            let capacity = if text(&fields[0]).is_empty() {
                automatic_limit(draft).map(Ok).unwrap_or_else(|| limit(&fields[0]))?
            } else { limit(&fields[0])? };
            let mut models = vec![json!({"id":draft.model.trim(),"contextWindow":capacity})];
            if main.is_empty() {
                for item in draft.available_models() {
                    if let (Some(id),Some(n)) = (item["id"].as_str(),item["contextWindow"].as_u64())
                        && id != draft.model.trim() && n > 0 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./:".contains(&b)) && !id.starts_with('-') {
                        models.push(json!({"id":id,"contextWindow":n}));
                    }
                }
            }
            cat["models"] = Value::Array(models);
            let id = text(&fields[1]);
            if !id.is_empty() {
                item = Some(json!({"id":id,"contextWindow":limit(&fields[2])?}));
            } else if !text(&fields[2]).is_empty() || !search.is_empty() {
                return Err(self
                    .locale
                    .text("请填写搜索型号。", "Enter the search model ID.")
                    .into());
            }
        } else {
            let Some(row) = self.providers.shared.iter().find(|p| {
                p["cli"] == draft.cli && p["id"] == draft.id.as_deref().unwrap_or_default()
            }) else {
                return Ok(());
            };
            let original = &row["agentCatalogs"][agent];
            if main == original["endpoint"].as_str().unwrap_or_default()
                && search == original["searchEndpoint"].as_str().unwrap_or_default()
            {
                return Ok(());
            }
            if draft.endpoint.trim() != draft.original_endpoint.trim() {
                return Err(self
                    .locale
                    .text(
                        "请先单独保存共享地址，再配置本端路径。",
                        "Save the shared URL separately first.",
                    )
                    .into());
            }
            cat["models"] = original["models"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into();
        }
        // The stock DSH provider uses Messages for search, not its chat URL.
        let search = if agent == "dsh"
            && item.is_some()
            && search.is_empty()
            && draft.endpoint.trim_end_matches('/') == "https://api.deepseek.com/v1"
        {
            "https://api.deepseek.com/anthropic/v1"
        } else {
            &search
        };
        set_catalog_fields(&mut cat, agent, &main, search, item);
        let patch = draft.catalog_patch.get_or_insert_with(|| json!({}));
        patch[agent] = cat;
        Ok(())
    }
    fn catalog_paths(&mut self, cat: &Value, host: &Window, cx: &mut Context<Self>) -> Div {
        let l = self.locale;
        let colors = EditorColors::new(&self.skin);
        let paths = self.agents.endpoints.get_or_insert_with(|| {
            [
                input_entity(
                    cat["endpoint"].as_str().unwrap_or_default(),
                    l.text(
                        "本端 API 地址（留空沿用共享地址）",
                        "Agent URL (shared by default)",
                    ),
                    cx,
                ),
                input_entity(
                    cat["searchEndpoint"].as_str().unwrap_or_default(),
                    l.text(
                        "搜索 API 地址（留空沿用共享地址）",
                        "Search URL (shared by default)",
                    ),
                    cx,
                ),
            ]
        });
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(l.text(
                "本端 API 地址 · 可选，同域名、协议和端口的完整地址",
                "Agent URL · optional, same scheme, host and port",
            ))
            .child(field_box(paths[0].clone(), host, &colors, cx));
        if self.agents.tab != 0 {
            let protocol = if self.agents.tab == 3 {
                PROTOCOL_LABELS[0]
            } else {
                PROTOCOL_LABELS[self.agents.tab]
            };
            body = body
                .child(format!("{} · {protocol}", l.text("搜索地址", "Search URL")))
                .child(field_box(paths[1].clone(), host, &colors, cx));
        }
        body
    }
    pub(super) fn catalog_editor(&mut self, host: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let edit = self.editor.as_ref()?;
        if edit.step != EditorStep::Form || edit.draft.subscription_kind.is_some() {
            return None;
        }
        let draft = &edit.draft;
        if draft.id.is_none() && self.agents.tab != 0 {
            let l = self.locale;
            let colors = EditorColors::new(&self.skin);
            let work = edit.working_draft(cx);
            let preset = preset_chat_endpoint(&work.endpoint).is_some();
            if preset && (work.model.trim().is_empty() || automatic_limit(&work).is_some()) {
                return None;
            }
            let paths = (!preset).then(|| self.catalog_paths(&Value::Null, host, cx));
            let fields = self.agents.new_fields.get_or_insert_with(|| {
                [
                    input_entity("", l.text("最大窗口（tokens）", "Max tokens"), cx),
                    input_entity(
                        "",
                        l.text("搜索模型 ID（可选）", "Search model ID (optional)"),
                        cx,
                    ),
                    input_entity("", l.text("搜索窗口（tokens）", "Search max tokens"), cx),
                ]
            });
            let fields = fields.clone();
            if preset {
                return Some(field_label(l.text("上下文窗口（未获取到，请补充）", "Missing context limit"), &colors)
                    .child(field_box(fields[0].clone(), host, &colors, cx)));
            }
            return Some(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .mt(px(12.))
                    .when(automatic_limit(&work).is_none() || !fields[0].read(cx).text.is_empty(), |body| {
                        body.child(l.text("未获取到窗口时，请填写默认模型的上限。", "Enter the limit if the provider did not supply one."))
                            .child(field_box(fields[0].clone(), host, &colors, cx))
                    })
                    .child(self.agent_button("catalog-toggle".into(), l.text("高级设置", "Advanced").into(),
                        self.agents.catalog_open, |this, _| this.agents.catalog_open = !this.agents.catalog_open, cx))
                    .when(self.agents.catalog_open, |body| body.children(paths).child(
                        group()
                            .child(field_box(fields[1].clone(), host, &colors, cx))
                            .child(field_box(fields[2].clone(), host, &colors, cx)),
                    )),
            );
        }
        if self.agents.tab == 0
            && draft.id.as_deref() == Some("anthropic-official")
            && !draft.is_codex()
        {
            return Some(group().child(self.account_button(cx)));
        }
        let row = self
            .providers
            .shared
            .iter()
            .find(|r| r["cli"] == draft.cli && r["id"] == draft.id.as_deref().unwrap_or_default())?
            .clone();
        let (agent, name, protocol) = TABS[self.agents.tab];
        if automatic_main(&row, agent) {
            return None;
        }
        let toggle = self.agent_button(
            "catalog-toggle".into(),
            self.locale.text("型号目录", "Model catalog").into(),
            self.agents.catalog_open,
            |this, _| this.agents.catalog_open = !this.agents.catalog_open,
            cx,
        );
        let section = div().flex().flex_col().gap(px(8.)).child(toggle);
        if !self.agents.catalog_open {
            return Some(section);
        }
        let source = row["cli"].as_str()?;
        let id = row["id"].as_str()?;
        let search = self.agents.search_catalog;
        let field = if search { "searchModels" } else { "models" };
        let key = format!(
            "{agent}/{source}/{id}{}",
            if search { "/search" } else { "" }
        );
        let locale = self.locale;
        let colors = EditorColors::new(&self.skin);
        let refs = self.agent_references(source, id);
        let mut body = self
            .model_card()
            .gap(px(6.))
            .p(px(9.))
            .mb(px(9.))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("{name} · {}", PROTOCOL_LABELS[self.agents.tab])),
            );
        if !refs.is_empty() {
            body = body.child(format!(
                "{} · {}",
                locale.text("使用中", "In use"),
                refs.join(" / ")
            ));
        }
        let catalog = &row["agentCatalogs"][agent];
        if self.agents.tab != 0 {
            body = body.child(
                group()
                    .child(self.agent_button(
                        "catalog-main".into(),
                        locale.text("主模型", "Models").into(),
                        !search,
                        |s, _| s.agents.search_catalog = false,
                        cx,
                    ))
                    .child(self.agent_button(
                        "catalog-search".into(),
                        locale.text("搜索型号", "Search models").into(),
                        search,
                        |s, _| s.agents.search_catalog = true,
                        cx,
                    )),
            );
        }
        body = body.child(locale.text(
            "仅在无法自动识别时补充。地址修改后请保存。",
            "Only needed when detection fails. Save any URL changes.",
        ));
        let paths = self.catalog_paths(catalog, host, cx);
        let models = catalog[field].as_array().cloned().unwrap_or_default();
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
                .child(field_box(model.clone(), host, &colors, cx))
                .child(field_box(window.clone(), host, &colors, cx));
            let mut input = json!({"cli":source,"id":id,"agentCatalogs":{agent:{"protocol":protocol,"models":catalog["models"].as_array().cloned().unwrap_or_default()}}});
            input["agentCatalogs"][agent][field] = json!(models);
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
                        let list = patch["agentCatalogs"][agent][field].as_array_mut().unwrap();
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
                remove["agentCatalogs"][agent][field]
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
        Some(section.child(body.child(paths)))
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

    pub(super) fn agent_models(&mut self, window: &Window, cx: &mut Context<Self>) -> Div {
        let locale = self.locale;
        let colors = self.skin.palette.workspace;
        let (agent, name, protocol) = TABS[self.agents.tab];
        let slots = self.providers.agents[agent].clone();
        let dirty = slots["draft"].is_object() || slots["allocationDraft"].is_object();
        let plan = allocation_for(agent, &slots);
        let mut pending = plan.clone();
        let rows = plan["rows"].as_array().unwrap();
        let primary_sources = main_sources(agent, &self.providers).into_owned();
        let mut valid_window = true;
        let mut staged = false;
        let mut incomplete_source = false;
        let row = || div().flex().items_start().gap(px(10.)).w_full();
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .mt(px(22.))
            .pt(px(20.))
            .border_t_1()
            .border_color(rgba(colors.line))
            .text_size(px(12.))
            .text_color(rgba(colors.text));
        if let Some(error) = self.agents.error {
            body = body.child(
                div()
                    .text_color(rgba(EditorColors::new(&self.skin).error_text))
                    .child(error),
            );
        }

        let agy = agent == "antigravity";
        let codex = agent == "codex";
        let levels = |target: &Value| targeted_efforts(agent, target, &primary_sources, locale);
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
        let add = self.agent_button(
            format!("add-model-{agent}"),
            locale.text("＋ 添加模型", "+ Add model").into(),
            false,
            move |s, _| s.add_model(agent, protocol, None),
            cx,
        );
        let title = heading(
            locale.text("模型分配", "Model allocation"),
            locale.text(
                "底栏只列出已保存的模型。默认模型和推理强度用于新卡片，卡片里手动改过的强度会保留。",
                "The footer lists saved models. New cards use these defaults. Each card keeps your manual effort changes.",
            ),
        );
        body = body.child(group().justify_between().child(title).child(add));
        let mut allocation = claude_role_assignments::allocation_card(&self.skin)
            .py(px(12.))
            .gap(px(12.))
            .debug_selector(|| "agent-allocation".into());
        let eligible_endpoint = |row: &Value| {
            row["agentCatalogs"][agent]["endpoint"]
                .as_str()
                .or_else(|| row["endpoint"].as_str())
                .is_some_and(matou_native_core::provider_config::codex_compaction_endpoint)
        };
        let wide = provider_container_width(f32::from(window.viewport_size().width)) >= 680.;
        let english = locale == InterfaceLocale::English;
        let action_width = if english { 148. } else { 120. };
        let window_width = if english { 130. } else { 112. };
        let effort_width = if english { 108. } else { 100. };
        let source_title = locale.text("供应商 / 账号", "Provider / account");
        let model_title = locale.text("模型", "Model");
        if wide {
            let ext = self.skin.settings_ext;
            let header = row()
                .debug_selector(|| "allocation-table-header".into())
                .relative()
                .when(self.skin.is_custom, |bar| {
                    bar.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(px(-6.))
                            .right(px(-6.))
                            .child(paint_skin_fill(
                                &self.skin.fills.settings_table_header_bg,
                                ext.table_header_radius,
                            )),
                    )
                })
                .py(px(7.))
                .text_size(px(11.))
                .font_weight(FontWeight(650.))
                .text_color(rgba(if self.skin.is_custom {
                    ext.table_header_text
                } else {
                    colors.muted
                }))
                .child(div().flex_1().child(source_title))
                .child(div().flex_1().child(model_title))
                .child(div().flex_none().w(px(effort_width)).child(reason))
                .child(div().flex_none().w(px(window_width)).child(window_label))
                .child(
                    div()
                        .flex_none()
                        .w(px(action_width))
                        .child(locale.text("新会话", "New session")),
                );
            allocation = allocation.child(header);
        }
        let caption = |title: &'static str| if wide { "" } else { title };
        for (i, current) in rows.iter().enumerate() {
            self.agents.render_row = i;
            let key = row_key(agent, i);
            let source_choice = self.agents.sources.selected(&key, current);
            if source_choice == source_of(current) {
                self.agents.sources.0.remove(&key);
            }
            let changed_source = self.agents.sources.0.contains_key(&key);
            staged |= changed_source;
            if changed_source {
                if source_choice.is_null() {
                    pending["rows"][i] = json!({"target":native_target(agent)});
                } else {
                    incomplete_source = true;
                }
            }
            let mut sources = vec![(native_source(agent, locale).to_owned(), Value::Null)];
            let mut model_choices = vec![];
            let mut capacity = None;
            let mut source_info = None;

            for row in &primary_sources {
                let source = row["cli"].as_str().unwrap_or_default();
                let id = row["id"].as_str().unwrap_or_default();
                let Some(models) = catalog_models(row, agent, protocol) else {
                    continue;
                };
                let channel = json!({"source":source,"providerId":id});
                sources.push((format!("{} · {}", channel_name(row, &primary_sources), route_badge(row, agent, locale)), channel.clone()));
                if channel != source_choice {
                    continue;
                }
                source_info = Some((
                    ProviderLogo::new(row),
                    short_endpoint(
                        row["agentCatalogs"][agent]["endpoint"]
                            .as_str()
                            .or_else(|| row["endpoint"].as_str())
                            .unwrap_or_default(),
                    ),
                ));
                for item in models {
                    let target = json!({"source":source,"providerId":id,"model":item["id"]});
                    if current["target"] == target {
                        capacity = item["contextWindow"].as_u64();
                    }
                    model_choices
                        .push((item["id"].as_str().unwrap_or_default().to_owned(), target));
                }
            }
            let native = source_choice.is_null();
            let unavailable_subscription = !changed_source
                && matches!(source_choice["source"].as_str(), Some("codex-subscription" | "antigravity-subscription"))
                && capacity.is_none();
            if unavailable_subscription {
                incomplete_source = true;
                if !sources.iter().any(|(_, source)| *source == source_choice) {
                    sources.push((
                        locale
                            .text("订阅 · 需重新登录", "Subscription · Sign in again")
                            .into(),
                        source_choice.clone(),
                    ));
                }
                model_choices.push((
                    current["target"]["model"]
                        .as_str()
                        .unwrap_or("—")
                        .to_owned(),
                    current["target"].clone(),
                ));
            }
            let mut src = self.agent_picker(
                Field::Source,
                caption(source_title),
                sources,
                source_choice.clone(),
                window,
                cx,
            );
            if !wide && let Some((logo, endpoint)) = source_info {
                src = src.child(
                    group()
                        .child(logo.render(16., &self.skin))
                        .child(div().min_w_0().flex_1().truncate().child(endpoint)),
                );
            }
            let model_title = caption(model_title);
            let window_label = caption(window_label);
            let reason = caption(reason);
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
            let (effort, win) = if let Some(limit) = capacity {
                let opts = targeted_efforts(agent, &current["target"], &primary_sources, locale);
                let effort = if opts.len() == 1 {
                    self.inactive_field(reason, &opts[0].0)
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
                let selected = if self.agents.windows.contains_key(&key) {
                    json!("custom")
                } else {
                    json!(saved)
                };
                let win = if agy && !AGY_MANAGED {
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
            let tools = self.allocation_actions(agent, &plan, i, cx);
            let line = row().when(i > 0, |r| {
                r.pt(px(10.)).border_t_1().border_color(rgba(colors.line))
            });
            allocation = if !wide {
                allocation
                    .child(line.child(src).child(model))
                    .child(row().child(effort).child(win).child(tools))
            } else {
                allocation.child(
                    line.child(src)
                        .child(model)
                        .child(div().flex_none().w(px(effort_width)).child(effort))
                        .child(div().flex_none().w(px(window_width)).child(win))
                        .child(tools.flex_none().w(px(action_width))),
                )
            };
            if unavailable_subscription {
                allocation = allocation.child(div().debug_selector(||format!("unavailable-codex-row-{i}"))
                    .text_color(rgba(EditorColors::new(&self.skin).error_text))
                    .child(locale.text("无法使用这项订阅配置。请重新登录或刷新型号，也可以更换供应商或移除此行。", "Subscription unavailable. Sign in, refresh models, change provider or remove this row.")));
            } else if !native && capacity.is_none() {
                allocation = allocation.child(locale.text(
                    "请选择该来源的主模型，再保存分配。",
                    "Choose a model from this source before saving.",
                ));
            } else if let Some(limit) = capacity.filter(|_| !agy) {
                if let Some(edit) = self.agents.windows.get(&key) {
                    allocation = allocation.child(
                        group()
                            .child(locale.text("自定义窗口（tokens）", "Custom window (tokens)"))
                            .child(
                                field_box(
                                    edit.input.clone(),
                                    window,
                                    &EditorColors::new(&self.skin),
                                    cx,
                                )
                                .debug_selector(|| "agent-window-input".into()),
                            )
                            .child(format!("≤ {}", format_tokens(limit))),
                    );
                    if let Some(tokens) = edit.tokens(cx).filter(|n| *n <= limit) {
                        pending["rows"][i]["contextWindow"] = json!(tokens);
                    } else {
                        valid_window = false;
                        allocation = allocation.child(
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
        }
        self.agents.render_row = 0;
        let choice = projected(&pending);
        let current = &choice;
        let native = source_of(current).is_null();
        let provider = primary_sources.iter().find(|p| {
            p["cli"] == current["target"]["source"] && p["id"] == current["target"]["providerId"]
        });
        let capacity = provider
            .and_then(|p| catalog_models(p, agent, protocol))
            .and_then(|ms| ms.iter().find(|m| m["id"] == current["target"]["model"]))
            .is_some();
        let codex_supports_summary = codex
            && provider.is_some_and(|p| matches!(p["cli"].as_str(), Some(CODEX_SUBSCRIPTION | "antigravity-subscription")) || eligible_endpoint(p));
        let summary = &plan["compaction"];
        allocation = allocation
            .child(self.search_row_for_agent(agent, &plan, !native || codex, &levels, window, cx));
        body = body.child(allocation);
        let dsh = agent == "dsh" && capacity;
        let checked = self.providers.dsh_checked.as_ref() == Some(current);
        let managed_codex = codex_supports_summary && capacity;
        let enabled = (agy && AGY_MANAGED && (capacity || native))
            || managed_codex
            || dsh && (checked || summary.is_object());
        let manual_only = agy
            && enabled
            && summary.is_object()
            && slots["default"]["compaction"] == *summary
            && slots["autoCompaction"] != true;
        let follow = if agy || codex {
            locale.text("用当前模型", "Current model")
        } else {
            label
        };
        let mut options = Vec::new();
        let mut models = Vec::new();
        let mut selected = Value::Null;
        let mut selected_name = follow.to_string();
        for provider in &primary_sources {
            let is_sub = matches!(
                provider["cli"].as_str(),
                Some(CODEX_SUBSCRIPTION | ANTIGRAVITY_SUBSCRIPTION)
            );
            if codex && !is_sub && !eligible_endpoint(provider) {
                continue;
            }
            let Some(items) = catalog_models(provider, agent, protocol) else {
                continue;
            };
            let target = |m: &Value| json!({"source":provider["cli"],"providerId":provider["id"],"model":m["id"]});
            let title = channel_name(provider, &primary_sources);
            let label = if is_sub {
                format!("{title} · {}", route_badge(provider, agent, locale))
            } else {
                title.clone()
            };
            options.push((label, target(&items[0])));
            if provider["cli"] == summary["source"] && provider["id"] == summary["providerId"] {
                selected = target(&items[0]);
                selected_name = title;
                models.extend(
                    items
                        .iter()
                        .map(|m| (m["id"].as_str().unwrap_or("—").to_owned(), target(m))),
                );
            }
        }
        let enabled = enabled && !options.is_empty();
        let desc = if manual_only {
            locale.text(
                "当前仅手动压缩。重新保存后，新会话也会在空闲时自动使用下方模型。",
                "Manual only. Save again to enable automatic compaction when new sessions are idle.",
            )
        } else if agy && native && AGY_MANAGED && options.is_empty() {
            locale.text(
                "请先在供应商中配置支持 Gemini 的型号。",
                "Configure a Gemini model in a provider first.",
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
        body = body.child(
            heading(locale.text("对话压缩模型", "Compaction model"), desc)
                .mt(px(14.))
                .pt(px(18.))
                .border_t_1()
                .border_color(rgba(colors.line)),
        );
        // Expanding the independent settings does not choose a provider or authorize delivery.
        if summary.is_object() || !enabled {
            self.agents.pending_summary.remove(agent);
        }
        let incomplete = self.agents.pending_summary.contains(agent);
        let custom = summary.is_object() || incomplete;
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
        let opts = levels(summary);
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
            .compaction_card()
            .debug_selector(|| "agent-summary".into())
            .child(self.compaction_modes(custom, enabled, self.busy(), cx))
            .when(custom, |card| {
                card.child(row().child(source).child(sm).child(effort))
            });
        if dsh && !checked && !summary.is_object() {
            let choice = current.clone();
            let controls = group().child(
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
            card = card.child(controls);
        }
        let consent = locale.text(
            "保存后，自动和手动压缩都会将对话历史交给所选供应商，可能包含工具记录和附件并产生费用。未发送的草稿不会发出。",
            "Saving authorizes manual and automatic compaction to send history, including tool records and attachments, to the selected provider. Charges may apply. Unsent drafts stay local.",
        );
        body = body.child(card).child(
            div()
                .text_size(px(11.))
                .text_color(rgba(colors.muted))
                .child(consent),
        );
        let changed = incomplete
            || dirty
            || staged
            || !valid_window
            || pending != plan
            || self.agents.windows.keys().any(|k| belongs(k, agent));
        let status = if self.providers.saving() {
            locale.text("正在保存…", "Saving…")
        } else if changed {
            locale.text("未保存", "Unsaved")
        } else {
            locale.text("已保存", "Saved")
        };
        let status = div()
            .text_size(px(11.))
            .text_color(rgba(colors.muted))
            .child(format!(
                "{name} · {status} · {}",
                locale.text("仅新会话生效", "New sessions only")
            ));
        let mut actions = group().gap(px(10.));
        let discard = locale.text("放弃修改", "Discard");
        let save = if manual_only {
            locale.text("保存并启用自动压缩", "Save and enable auto-compaction")
        } else {
            locale.text("保存分配", "Save allocation")
        };
        let compatible =
            !(native && (plan["webSearch"].is_object() || (!agy && summary.is_object())));
        let unique = pending["rows"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .all(|(i, r)| {
                !pending["rows"].as_array().unwrap()[..i]
                    .iter()
                    .any(|p| p["target"] == r["target"])
            });
        if !unique || !compatible {
            body = body.child(if !unique {
                locale.text("同一供应商下的型号重复。", "Duplicate model.")
            } else {
                locale.text(
                    "请先恢复原生搜索和受支持的压缩方式。",
                    "Restore native search and supported compaction first.",
                )
            });
        }
        let can_save = !incomplete
            && !incomplete_source
            && compatible
            && unique
            && valid_window
            && (manual_only || changed);
        let choice = pending;
        let palette = claude_role_assignments::AssignmentColors::new(&self.skin);
        let busy = self.busy() || self.providers.is_reading();
        for (key, label, primary, enabled) in [
            (format!("discard-{agent}"), discard, false, changed),
            (format!("save-{agent}"), save, true, can_save),
        ] {
            let focus = self
                .agents
                .buttons
                .entry(key.clone())
                .or_insert_with(|| cx.focus_handle().tab_stop(true))
                .clone();
            let choice = choice.clone();
            actions = actions.child(claude_role_assignments::assignment_action_button(
                key,
                label,
                primary,
                enabled && !busy,
                focus,
                self.keyboard_focus,
                &palette,
                &self.skin,
                cx,
                move |this, _, cx| {
                    if primary {
                        this.providers
                            .edit_allocation(locale, agent, false, Some(choice.clone()));
                    } else {
                        this.agents.pending_summary.remove(agent);
                        if dirty {
                            this.providers.edit_allocation(locale, agent, true, None);
                        }
                    }
                    if !primary {
                        this.agents.windows.retain(|k, _| !belongs(k, agent));
                        this.agents.sources.0.retain(|k, _| !belongs(k, agent));
                    }
                    cx.notify();
                },
            ));
        }
        body.child(
            actions
                .child(status)
                .debug_selector(|| "agent-actions".into()),
        )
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
            .when(!title.is_empty(), |field| field.child(title))
            .child(
                claude_role_assignments::agent_trigger(
                    format!("inactive-{title}-{label}"),
                    label.to_owned(),
                    false,
                    &self.skin,
                )
                .opacity(0.55),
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
    SearchSource,
    SearchModel,
    SearchEffort,
    AddSource,
    AddModel,
    AddEffort,
    AddWindow,
}

#[derive(Default)]
struct SourceDrafts(HashMap<String, Value>);

impl SourceDrafts {
    fn select(&mut self, agent: &str, value: Value, current: &Value) {
        if source_of(current) == value {
            self.0.remove(agent);
        } else {
            self.0.insert(agent.into(), value);
        }
    }
    fn selected(&self, agent: &str, current: &Value) -> Value {
        self.0
            .get(agent)
            .cloned()
            .unwrap_or_else(|| source_of(current))
    }
}

fn source_of(choice: &Value) -> Value {
    let target = &choice["target"];
    if target.is_object()
        && !matches!(
            target["source"].as_str(),
            Some("agy-native" | "dsh-native" | "codex-native")
        )
    {
        json!({"source":target["source"],"providerId":target["providerId"]})
    } else {
        Value::Null
    }
}

impl SettingsShell {
    pub(super) fn dismiss_model_dialog(&mut self, cx: &mut Context<Self>) -> bool {
        if self.agents.model_dialog.take().is_some() {
            self.agents.error = None;
            cx.notify();
            true
        } else {
            false
        }
    }
    pub(super) fn close_agent_picker(&mut self, cx: &mut Context<Self>) -> bool {
        if self.agents.picker.take().is_none() {
            return false;
        }
        cx.notify();
        true
    }

    pub(super) fn select_agent_compaction(
        &mut self,
        custom: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let agent = TABS[self.agents.tab].0;
        self.close_agent_picker(cx);
        if custom {
            self.agents.pending_summary.insert(agent);
        } else if !self.agents.pending_summary.remove(agent) {
            self.choose_agent_option(Field::SummarySource, Value::Null, window, cx);
        }
        cx.notify();
    }

    fn choose_agent_option(
        &mut self,
        field: Field,
        value: Value,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let i = self.agents.picker.map_or(0, |(_, _, row)| row);
        self.close_agent_picker(cx);
        if self.busy() || self.providers.is_reading() {
            return;
        }
        let agent = TABS[self.agents.tab].0;
        if agent == "claude-code" {
            return;
        }
        if let Some(ModelDialog::Add(r, _)) = &mut self.agents.model_dialog {
            match field {
                Field::AddSource | Field::AddModel => *r = value,
                Field::AddWindow => r["contextWindow"] = value,
                Field::AddEffort => r["effort"] = value,
                _ => return,
            }
            cx.notify();
            return;
        }
        let mut plan = allocation_for(agent, &self.providers.agents[agent]);
        let key = row_key(agent, i);
        let current = &plan["rows"][i];
        self.agents.error = None;
        if field == Field::Window {
            if value == "custom" {
                self.agents.windows.entry(key).or_insert_with(|| {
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
            self.agents.windows.remove(&key);
        }
        if field == Field::Source {
            self.agents.sources.select(&key, value, current);
            cx.notify();
            return;
        }
        if matches!(
            field,
            Field::Summary
                | Field::SummarySource
                | Field::SummaryEffort
                | Field::SearchSource
                | Field::SearchModel
                | Field::SearchEffort
        ) {
            let (route, effort) = if matches!(
                field,
                Field::SearchSource | Field::SearchModel | Field::SearchEffort
            ) {
                ("webSearch", "webSearchEffort")
            } else {
                ("compaction", "compactionEffort")
            };
            if matches!(field, Field::SummaryEffort | Field::SearchEffort) {
                plan[effort] = value;
            } else if plan[route] != value {
                plan[route] = value;
                plan[effort] = Value::Null;
            } else {
                return;
            }
        } else {
            let r = &mut plan["rows"][i];
            match field {
                Field::Model => {
                    if r["target"] == value {
                        return;
                    }
                    *r = json!({"target":value});
                    self.agents.windows.remove(&key);
                }
                Field::Effort => r["effort"] = value,
                Field::Window => r["contextWindow"] = value,
                _ => unreachable!(),
            }
        }
        self.stage_plan(agent, plan);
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
        let row = self.agents.render_row;
        let index = field as usize + row * 16;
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
            .filter(|(f, _, r)| *f == field && *r == row)
            .map(|(_, i, _)| i);
        let label = current
            .map(|i| options[i].0.clone())
            .unwrap_or_else(|| self.locale.text("请选择", "Select").into());
        let bounds = self.agents.bounds.clone();
        let label = if matches!(field, Field::Source | Field::AddSource)
            && let Some((name, badge)) = label.rsplit_once(" · ")
        {
            div().flex().flex_col()
                .child(div().truncate().line_height(px(15.)).child(name.to_owned()))
                .child(div().truncate().line_height(px(12.)).text_size(px(10.))
                    .text_color(rgba(colors.muted)).child(badge.to_owned()))
                .into_any_element()
        } else {
            label.into_any_element()
        };
        let mut trigger = claude_role_assignments::agent_trigger(
            key,
            label,
            active.is_some() || focus.is_focused(window),
            &self.skin,
        )
        .relative()
        .child(
            canvas(
                |_, _, _| (),
                move |painted, _, _, _| {
                    bounds.borrow_mut().insert(index, painted);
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
            .when(!title.is_empty(), |field| field.child(title));
        if self.busy() || self.providers.is_reading() || options.is_empty() {
            return container.child(trigger.opacity(0.6));
        }
        let len = options.len();
        let values = options.iter().map(|(_, v)| v.clone()).collect::<Vec<_>>();
        let mouse_focus = focus.clone();
        let open = move |this: &mut Self, cx: &mut Context<Self>| {
            let i = current.unwrap_or(0);
            this.agents.picker = Some((field, i, row));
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
                let Some((_, i, _)) = this
                    .agents
                    .picker
                    .filter(|(f, _, r)| *f == field && *r == row)
                else {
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
                    this.agents.picker = Some((field, next, row));
                    this.agents.scroll.scroll_to_item(next);
                    cx.notify();
                }
            }));
        container = container.child(trigger);
        let (Some(active), Some(bounds)) =
            (active, self.agents.bounds.borrow().get(&index).copied())
        else {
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
    use super::{AGY_MANAGED, Command, RuntimeCommands, SettingsShell, SourceDrafts, Value, json};
    use gpui::{Modifiers, TestAppContext, px, size};
    use matou_native_runtime::protocol::{ProviderSettingsReply, ProviderSettingsResult};
    #[test]
    fn effort_catalog_new_vendor_does_not_inherit_a_model_name() {
        let target=json!({"source":"claude-code","providerId":"api","model":"deepseek-flash"});
        let mut p=json!({"id":"api","cli":"claude-code","name":"DeepSeek","endpoint":"https://custom.invalid/v1","modelMetadata":[{"id":"deepseek-flash"}],"agentCatalogs":{"dsh":{"protocol":"openai-completions","models":[{"id":"deepseek-flash","contextWindow":128000}]}}});
        for agent in ["codex","antigravity","dsh"] {
            let levels=|provider:&Value| super::targeted_efforts(agent,&target,std::slice::from_ref(provider),super::InterfaceLocale::Chinese).into_iter().map(|(_,v)|v).collect::<Vec<_>>();
            p["modelMetadata"][0].as_object_mut().unwrap().remove("supportedEfforts");
            assert_eq!(levels(&p),[Value::Null],"{agent}");
            p["modelMetadata"][0]["supportedEfforts"]=json!(["low","high"]);
            assert_eq!(levels(&p),[Value::Null,json!("low"),json!("high")],"{agent}");
            p["modelMetadata"][0]["supportedEfforts"]=json!([]);
            assert_eq!(levels(&p),[Value::Null],"{agent}");
        }
    }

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
            assert!(
                toast.top() >= px(0.) && toast.bottom() < before[0].top(),
                "{toast:?} {before:?}"
            );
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
        cx.update(|window, app| {
            view.update(app, |s, _| {
                s.editor
                    .as_ref()
                    .unwrap()
                    .body_scroll
                    .scroll_to_bottom()
            });
            window.refresh();
            window.draw(app).clear();
        });
        click(cx, "catalog-toggle".into());
        cx.update(|window, app| {
            view.update(app, |s, _| {
                s.editor
                    .as_ref()
                    .unwrap()
                    .body_scroll
                    .scroll_to_bottom()
            });
            window.refresh();
            window.draw(app).clear();
        });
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
        click(cx, format!("channel-edit-codex-{id}"));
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
                    assert_eq!(shell.editor.as_ref().unwrap().draft.id.as_deref(), Some(id));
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
    fn single_choice(plan: &Value) -> matou_native_core::provider_config::AgentChoice {
        assert_eq!(plan["rows"].as_array().unwrap().len(), 1);
        assert_eq!(plan["defaultIndex"], 0);
        serde_json::from_value(super::projected(plan)).unwrap()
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
        if AGY_MANAGED {
            click!("agent-select-1-4");
            assert!(cx.debug_bounds("agent-choice-4-1").is_some());
            assert!(cx.debug_bounds("agent-choice-4-2").is_none());
            macro_rules! receive_draft {
                () => {{
                    let sent = drain();
                    let [
                        Command::SaveAgentAllocation {
                            agent,
                            draft: true,
                            allocation: Some(plan),
                            request_id,
                            ..
                        },
                    ] = sent.as_slice()
                    else {
                        panic!("expected draft")
                    };
                    let choice = &single_choice(plan);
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
            click!("compaction-mode-custom");
            assert!(drain().is_empty());
            click!("agent-select-1-5");
            click!("agent-choice-5-0");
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
            Command::SaveAgentAllocation {
                agent,
                draft: true,
                allocation: Some(plan),
                request_id,
                ..
            },
        ] = sent.as_slice()
        else {
            panic!("expected a single Neon draft")
        };
        let choice = &single_choice(plan);
        assert_eq!(agent, "antigravity");
        assert_eq!(choice.effort.as_deref(), Some("medium"));
        assert_eq!(choice.target.model, "gemini-4-neon");
        assert_eq!(
            choice.context_window,
            AGY_MANAGED.then_some(128000)
        );
        assert_eq!(
            choice.compaction_effort.as_deref(),
            AGY_MANAGED.then_some("low")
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
            Command::SaveAgentAllocation {
                agent,
                draft: false,
                allocation: Some(plan),
                ..
            },
        ] = sent.as_slice()
        else {
            panic!("expected a single explicit save")
        };
        let saved = &single_choice(plan);
        assert_eq!(saved, choice);
        let snapshot = store.edit_agent_choice(agent, false, Some(saved)).unwrap();
        let Command::SaveAgentAllocation { request_id, .. } = &sent[0] else {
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
        if AGY_MANAGED {
            // Simulate an older, manual-only saved record. Rendering it must not opt in.
            cx.update(|win, app| {
                view.update(app, |s, _| {
                    s.providers.agents["antigravity"]["autoCompaction"] = Value::Null;
                    let row = &s.providers.shared[0];
                    assert_eq!(s.agent_usage(row), vec!["主模型", "对话压缩"]);
                    assert_eq!(s.agent_capacity(row), "直连 · 128K");
                });
                win.refresh();
                win.draw(app).clear();
            });
            assert!(drain().is_empty());
            click!("save-antigravity");
            let commands = drain();
            let [
                Command::SaveAgentAllocation {
                    draft: false,
                    request_id,
                    allocation: Some(plan),
                    ..
                },
            ] = commands.as_slice()
            else {
                panic!("expected explicit authorization")
            };
            let reconfirmed = &single_choice(plan);
            assert_eq!(reconfirmed, saved);
            let snapshot = store
                .edit_agent_choice(agent, false, Some(reconfirmed))
                .unwrap();
            assert_eq!(snapshot["agentSettings"][agent]["autoCompaction"], true);
            cx.update(|win, app| {
                view.update(app, |s, cx| {
                    s.receive(
                        ProviderSettingsReply {
                            request_id: *request_id,
                            result: ProviderSettingsResult::Snapshot(snapshot),
                        },
                        win,
                        cx,
                    )
                });
                win.refresh();
                win.draw(app).clear();
            });
        }
        click!("agent-select-1-0");
        click!("agent-choice-0-0");
        cx.update(|_, app| {
            assert_eq!(
                view.read(app).agents.sources.0.get("antigravity"),
                Some(&Value::Null)
            )
        });
        assert!(cx.debug_bounds("agy-managed-window").is_some());
        if AGY_MANAGED {
            assert!(cx.debug_bounds("agent-select-1-5").is_some());
        }
        click!("discard-antigravity");
        cx.update(|_, app| assert!(!view.read(app).agents.sources.0.contains_key("antigravity")));
        assert!(drain().is_empty());
        assert_eq!(
            cx.debug_bounds("agent-select-1-4").is_some(),
            AGY_MANAGED
        );
        click!("agent-select-1-1");
        click!("agent-choice-1-1");
        let edited = drain();
        let [
            Command::SaveAgentAllocation {
                draft: true,
                allocation: Some(plan),
                request_id: draft_id,
                ..
            },
        ] = edited.as_slice()
        else {
            panic!("expected alternate model draft")
        };
        let other = &single_choice(plan);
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
        if AGY_MANAGED {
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
                Command::SaveAgentAllocation {
                    draft: false,
                    allocation: Some(plan),
                    ..
                },
            ] = saved.as_slice()
            else {
                panic!("expected native default with summary")
            };
            let native = &single_choice(plan);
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
    fn third_party_presets_do_not_send_other_protocols_to_messages() {
        let mut app = TestAppContext::single();
        let (commands, _) = RuntimeCommands::recording_for_test();
        let (view, cx) = app.add_window_view(|w, cx| SettingsShell::new(commands, w, cx));
        cx.update(|w, app| {
            view.update(app, |s, cx| {
                for (tab, endpoint) in [
                    (0, "https://api.deepseek.com/anthropic"),
                    (1, "https://api.deepseek.com/v1"),
                    (2, "https://api.deepseek.com/v1"),
                    (3, "https://api.deepseek.com/v1"),
                ] {
                    s.agents.tab = tab;
                    s.open_new_editor(w, cx);
                    s.editor.as_mut().unwrap().selection =
                        Some(super::PickChoice::Preset("deepseek"));
                    s.editor_next(w, cx);
                    let editor = s.editor.as_ref().unwrap();
                    let mut work = editor.working_draft(cx);
                    assert_eq!(work.endpoint, endpoint);
                    if tab != 0 {
                        work.model = "deepseek-flash".into();
                        s.apply_catalog_form(&mut work, cx).unwrap();
                        assert_eq!(work.fetched_metadata.unwrap()[0]["contextWindow"], 1048576);
                        assert!(work.catalog_patch.is_none());
                    }
                    s.close_editor(w, cx);
                }
            });
        });
    }

    #[test]
    fn new_provider_saves_agent_and_search_models_before_opening_add_dialog() {
        let mut app = TestAppContext::single();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (view, cx) = app.add_window_view(|w, cx| SettingsShell::new(commands, w, cx));
        let request = drain()
            .into_iter()
            .find_map(|c| {
                if let Command::GetProviderSettings { request_id } = c {
                    Some(request_id)
                } else {
                    None
                }
            })
            .unwrap();
        cx.simulate_resize(size(px(1200.), px(950.)));
        cx.update(|w, app| {
            view.update(app, |s, cx| {
                s.agents.tab = 3;
                s.receive(
                    ProviderSettingsReply {
                        request_id: request,
                        result: ProviderSettingsResult::Snapshot(
                            json!({"revision":2,"providers":{"claude-code":[],"codex":[]}}),
                        ),
                    },
                    w,
                    cx,
                );
                s.open_new_editor(w, cx);
                s.editor.as_mut().unwrap().selection = Some(super::PickChoice::Custom);
                s.editor_next(w, cx);
            });
            w.refresh();
            w.draw(app).clear();
        });
        drain();
        cx.update(|w, app| {
            view.update(app, |s, cx| {
                assert!(!s.catalog_dirty(cx));
                s.agents.new_fields.as_ref().unwrap()[0]
                    .update(cx, |field, cx| field.replace_document("64000", cx));
                assert!(s.catalog_dirty(cx));
                let e = s.editor.as_ref().unwrap();
                let paths = s.agents.endpoints.as_ref().unwrap();
                let fields = s.agents.new_fields.as_ref().unwrap();
                for (input, value) in [
                    (&e.name, "Example"),
                    (&e.model, "work"),
                    (&e.endpoint, "https://example.invalid/v1"),
                    (&paths[0], "https://example.invalid/work"),
                    (&paths[1], "https://example.invalid/search"),
                    (&fields[0], "64000"),
                    (&fields[1], "find"),
                    (&fields[2], "32000"),
                ] {
                    input.update(cx, |field, cx| field.replace_document(value, cx));
                }
                e.key.update(cx, |key, _| key.text = "fixture-only".into());
                s.editor_save(false, w, cx);
            });
        });
        let sent = drain();
        let [Command::SaveProvider { request_id, input }] = sent.as_slice() else {
            panic!("expected a single provider save")
        };
        assert_eq!(
            input["cli"], "codex",
            "an unconfirmed Messages connection must not enter Claude role menus"
        );
        assert_eq!(
            input["agentCatalogs"],
            json!({"dsh":{"protocol":"openai-completions","models":[{"id":"work","contextWindow":64000}],"searchModels":[{"id":"find","contextWindow":32000}],"endpoint":"https://example.invalid/work","searchEndpoint":"https://example.invalid/search"}})
        );
        let mut result = input.clone();
        result.as_object_mut().unwrap().remove("apiKey");
        result["id"] = json!("example");
        cx.update(|w, app| {
            view.update(app, |s, cx| {
                s.receive(
                    ProviderSettingsReply {
                        request_id: *request_id,
                        result: ProviderSettingsResult::Provider(result),
                    },
                    w,
                    cx,
                );
                let Some(super::ModelDialog::Add(row, false)) = &s.agents.model_dialog else {
                    panic!("new connection should open the model dialog")
                };
                assert_eq!(row["target"]["model"], "work");
                assert_eq!(row["target"]["providerId"], "example");
                assert!(s.editor.is_none());
            });
        });
    }

    #[test]
    fn managed_subscription_from_directory_is_not_a_shared_api_or_a_native_card() {
        let mut app = TestAppContext::single();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (view, cx) = app.add_window_view(|w, cx| SettingsShell::new(commands, w, cx));
        let request = drain()
            .into_iter()
            .find_map(|c| {
                if let Command::GetProviderSettings { request_id } = c {
                    Some(request_id)
                } else {
                    None
                }
            })
            .unwrap();
        let account = json!({"id":"plan1","name":"Work","kind":"subscription","cli":"claude-code","subscription":{"provider":"codex","account":{"status":"ready"},"modelMetadata":[{"id":"gpt-demo","contextWindow":256000,"supportedEfforts":["high"]},{"id":"gpt-image-1","contextWindow":100000}]}});
        let snapshot = json!({"revision":4,"providers":{"claude-code":[account],"codex":[]}});
        cx.simulate_resize(size(px(1200.), px(1150.)));
        cx.update(|w, app| {
            view.update(app, |s, cx| {
                s.agents.tab = 2;
                s.receive(
                    ProviderSettingsReply {
                        request_id: request,
                        result: ProviderSettingsResult::Snapshot(snapshot),
                    },
                    w,
                    cx,
                );
                assert!(s.providers.shared.is_empty());
                // Own-brand ChatGPT managed subscription does not duplicate native Codex.
                s.add_model("codex", "openai-responses", None);
                assert!(s.agents.model_dialog.is_none());
                // On Antigravity it is offered as a cross-agent subscription.
                s.agents.tab = 1;
                s.add_model("antigravity", "gemini", None);
                assert!(s.agents.model_dialog.is_some());
            });
            w.refresh();
            w.draw(app).clear();
        });
        std::thread::sleep(std::time::Duration::from_millis(
            super::SETTINGS_ANIMATION_MS + 10,
        ));
        cx.update(|w, app| {
            w.refresh();
            w.draw(app).clear();
        });
        drain();
        for key in [
            "agent-select-1-12",
            "agent-choice-12-1",
            "new-default",
            "model-confirm",
        ] {
            let bounds = cx.debug_bounds(key).expect(key);
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.update(|w, app| {
                w.refresh();
                w.draw(app).clear();
            });
            if key == "agent-select-1-12" {
                assert!(cx.debug_bounds("agent-choice-12-2").is_none());
            }
        }
        let sent = drain();
        let [
            Command::SaveAgentAllocation {
                allocation: Some(plan),
                draft: true,
                revision: 4,
                ..
            },
        ] = sent.as_slice()
        else {
            panic!("Expected an Antigravity draft")
        };
        assert_eq!(plan["defaultIndex"], 1);
        assert_eq!(
            plan["rows"][1]["target"],
            json!({"source":"codex-subscription","providerId":"plan1","model":"gpt-demo"})
        );
        assert_eq!(plan["rows"][1]["effort"], "high");
        let [Command::SaveAgentAllocation { request_id, .. }] = sent.as_slice() else {
            unreachable!()
        };
        cx.update(|w,app|{
            view.update(app,|s,cx|{
                let mut snapshot = json!({"revision":5,"agentSettings":{"antigravity":{"allocationDraft":plan}},"providers":{"claude-code":[account],"codex":[]}});
                snapshot["providers"]["claude-code"][0]["subscription"]["account"]["status"]=json!("needs-sign-in");
                s.receive(ProviderSettingsReply{request_id:*request_id,result:ProviderSettingsResult::Snapshot(snapshot)},w,cx);
            });w.refresh();w.draw(app).clear();
        });
        assert!(cx.debug_bounds("unavailable-codex-row-1").is_some());
        assert!(cx.debug_bounds("agent-select-1-16").is_some());
    }

    #[test]
    fn add_confirm_search_and_remove_use_one_revisioned_allocation() {
        let mut app = TestAppContext::single();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (view, cx) = app.add_window_view(|w, cx| SettingsShell::new(commands, w, cx));
        let request = drain()
            .into_iter()
            .find_map(|c| {
                if let Command::GetProviderSettings { request_id } = c {
                    Some(request_id)
                } else {
                    None
                }
            })
            .unwrap();
        cx.simulate_resize(size(px(1200.), px(1150.)));
        let mut snapshot = json!({"revision":5,"providers":{"claude-code":[],"codex":[{"cli":"codex","id":"gateway","name":"Local","endpoint":"http://127.0.0.1:19876","agentCatalogs":{"codex":{"protocol":"openai-responses","models":[{"id":"first","contextWindow":8192},{"id":"second","contextWindow":16384}],"searchModels":[{"id":"search","contextWindow":1000}]}}}]}});
        macro_rules! receive {
            ($id:expr) => {{
                cx.update(|w, app| {
                    view.update(app, |s, cx| {
                        s.agents.tab = 2;
                        s.receive(
                            ProviderSettingsReply {
                                request_id: $id,
                                result: ProviderSettingsResult::Snapshot(snapshot.clone()),
                            },
                            w,
                            cx,
                        );
                    });
                    w.refresh();
                    w.draw(app).clear();
                });
            }};
        }
        receive!(request);
        std::thread::sleep(std::time::Duration::from_millis(
            super::SETTINGS_ANIMATION_MS + 10,
        ));
        cx.update(|w, app| {
            w.refresh();
            w.draw(app).clear();
        });
        drain();
        macro_rules! click {
            ($id:literal) => {{
                let rect = cx.debug_bounds($id).expect($id);
                cx.simulate_click(rect.center(), Modifiers::none());
                cx.update(|w, app| {
                    w.refresh();
                    w.draw(app).clear();
                });
            }};
        }
        macro_rules! draft {
            () => {{
                let sent = drain();
                let [
                    Command::SaveAgentAllocation {
                        request_id,
                        agent,
                        draft: true,
                        revision,
                        allocation: Some(a),
                    },
                ] = sent.as_slice()
                else {
                    panic!("expected a single draft")
                };
                assert_eq!(agent, "codex");
                assert_eq!(snapshot["revision"], *revision);
                snapshot["revision"] = json!(revision + 1);
                snapshot["agentSettings"]["codex"]["allocationDraft"] = a.clone();
                receive!(*request_id);
                a.clone()
            }};
        }
        click!("add-model-codex");
        click!("agent-select-2-11");
        click!("agent-choice-11-1");
        click!("new-default");
        assert!(drain().is_empty());
        click!("model-confirm");
        let a = draft!();
        assert_eq!(a["defaultIndex"], 1);
        assert_eq!(a["rows"][1]["target"]["model"], "second");
        click!("agent-select-2-7");
        click!("agent-choice-7-1");
        let b = draft!();
        assert_eq!(b["webSearch"]["model"], "search");
        assert_eq!(b["rows"], a["rows"]);
        click!("add-model-codex");
        click!("model-confirm");
        let c = draft!();
        assert_eq!(c["rows"][2]["target"]["model"], "first");
        assert!(cx.debug_bounds("allocation-table-header").is_some());
        for (first, second) in [
            ("agent-select-2-16", "agent-select-2-32"),
            ("agent-select-2-20", "agent-select-2-36"),
        ] {
            let a = cx.debug_bounds(first).unwrap();
            let b = cx.debug_bounds(second).unwrap();
            assert!(a.size.width >= px(90.), "collapsed model field: {a:?}");
            assert_eq!(a.left(), b.left());
            assert_eq!(a.size.width, b.size.width);
        }
        click!("remove-codex-2");
        click!("model-cancel");
        assert!(drain().is_empty());
        click!("remove-codex-2");
        click!("model-confirm");
        assert_eq!(draft!(), b);
        click!("discard-codex");
        assert!(matches!(
            drain().as_slice(),
            [Command::SaveAgentAllocation {
                allocation: None,
                draft: true,
                revision: 9,
                ..
            }]
        ));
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
            assert!(
                rect.size.width >= px(42.) && rect.size.height >= px(26.),
                "{rect:?}"
            );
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
            click!("settings-add-provider");
            let picker = inspect(cx);
            assert_eq!(picker.labels["title"], "添加供应商");
            assert_eq!(
                cx.debug_bounds("provider-setup-panel").unwrap().size.width,
                px(520.)
            );
            cx.update(|window, app| {
                view.update(app, |s, cx| {
                    let editor = s.editor.as_mut().unwrap();
                    assert!(editor.step == super::EditorStep::Pick);
                    editor.selection = Some(super::PickChoice::Custom);
                    s.editor_next(window, cx);
                })
            });
            let form = inspect(cx);
            assert_eq!(
                form.labels["save"],
                if tab == "agent-tab-claude-code" {
                    "仅保存"
                } else {
                    "保存并添加模型"
                }
            );
            assert_eq!(
                form.labels["protocol"],
                super::PROTOCOL_LABELS[cx.update(|_, app| view.read(app).agents.tab)]
            );
            assert!(!form.labels.contains_key("delete"));
            let claude = tab == "agent-tab-claude-code";
            assert_eq!(form.labels.contains_key("add-all"), claude);
            if claude {
                assert!(form.bounds["save"].right() < form.bounds["add-all"].left());
                assert_eq!(form.context_mode.as_deref(), Some("default"));
                cx.update(|_, app| {
                    view.read(app)
                        .editor
                        .as_ref()
                        .unwrap()
                        .body_scroll
                        .scroll_to_bottom()
                });
                let picker = inspect(cx);
                assert!(picker.bounds["context-512k"].bottom() < picker.bounds["save"].top());
                cx.simulate_click(picker.bounds["context-512k"].center(), Modifiers::none());
                assert_eq!(inspect(cx).context_mode.as_deref(), Some("512k"));
                for _ in 0..2 {
                    cx.update(|_, app| {
                        view.read(app)
                            .editor
                            .as_ref()
                            .unwrap()
                            .body_scroll
                            .scroll_to_bottom()
                    });
                    let toggle = inspect(cx).bounds["recommendations"];
                    cx.simulate_click(toggle.center(), Modifiers::none());
                    assert_eq!(inspect(cx).context_mode.as_deref(), Some("512k"));
                }
                cx.update(|_, app| {
                    view.read(app)
                        .editor
                        .as_ref()
                        .unwrap()
                        .body_scroll
                        .scroll_to_bottom()
                });
                let default = inspect(cx).bounds["context-default"].center();
                cx.simulate_click(default, Modifiers::none());
                assert_eq!(inspect(cx).context_mode.as_deref(), Some("default"));
            } else {
                assert!(form.context_mode.is_none());
                assert!(!form.labels.contains_key("recommendations"));
            }
            click!("provider-setup-back");
            cx.update(|_, app| {
                assert!(view.read(app).editor.as_ref().unwrap().step == super::EditorStep::Pick)
            });
            click!("provider-setup-close");
            click!("channel-edit-codex-gateway");
            let form = inspect(cx);
            assert_eq!(form.labels["save"], "保存");
            assert!(form.labels.contains_key("delete"));
            assert!(form.labels.contains_key("codex-effort"));
            assert!(!form.labels.contains_key("add-all"));
            cx.update(|_, app| {
                view.read(app)
                    .editor
                    .as_ref()
                    .unwrap()
                    .body_scroll
                    .scroll_to_bottom()
            });
            inspect(cx);
            assert!(cx.debug_bounds("catalog-toggle").is_some());
            click!("catalog-toggle");
            cx.update(|_, app| assert!(view.read(app).agents.catalog_open));
            click!("provider-setup-close");
            cx.update(|_, app| assert!(view.read(app).editor.is_none()));
            assert!(drain().is_empty());
        }
        click!("channel-edit-claude-code-anthropic-official");
        cx.update(|_, app| {
            view.read(app)
                .editor
                .as_ref()
                .unwrap()
                .body_scroll
                .scroll_to_bottom()
        });
        inspect(cx);
        click!("agent-account");
        assert!(cx.debug_bounds("manage-claude").is_some());
        click!("account-close");
        click!("provider-setup-close");
        let panel = inspect(cx);
        assert!(
            panel
                .labels
                .contains_key("provider-window-badge-anthropic-official")
        );
        assert!(panel.bounds.contains_key("allocation-collapsed"));
        assert!(panel.bounds.contains_key("allocation-tier-4"));
        assert!(!panel.bounds.contains_key("allocation-tier-0"));
        click!("claude-assignment-expand");
        let panel = inspect(cx);
        let tiers = [0, 1, 2, 3, 4].map(|i| panel.bounds[&format!("allocation-tier-{i}")]);
        for pair in tiers.windows(2) {
            assert!(
                pair[0].size.height >= px(58.) && pair[0].bottom() <= pair[1].top(),
                "{tiers:?}"
            );
        }
        click!("claude-assignment-5-0");
        assert!(inspect(cx).bounds.contains_key("allocation-menu"));
        cx.simulate_keystrokes("escape");
        assert!(!inspect(cx).bounds.contains_key("allocation-menu"));
        assert!(drain().is_empty());
        cx.simulate_resize(size(px(1200.), px(565.)));
        let before = inspect(cx).bounds["allocation-tier-0"];
        let save_before = cx.debug_bounds("claude-assignment-save").unwrap();
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: point(before.center().x, px(440.)),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-1500.))),
            ..Default::default()
        });
        let after = inspect(cx).bounds["allocation-tier-0"];
        assert!(
            after.top() < before.top() - px(50.),
            "{before:?} -> {after:?}"
        );
        let save_after = cx.debug_bounds("claude-assignment-save").unwrap();
        assert_eq!(
            save_before.top() - save_after.top(),
            before.top() - after.top()
        );
        cx.update(|_, app| view.read(app).scroll.set_offset(point(px(0.), px(0.))));
        cx.simulate_resize(size(px(1200.), px(950.)));
        inspect(cx);
        click!("agent-tab-dsh");
        let modes = inspect(cx);
        assert!(modes.enabled["compaction-mode-follow"]);
        assert!(!modes.enabled["compaction-mode-custom"]);
        assert!(cx.debug_bounds("provider-accounts-toggle-dsh").is_some());
        let official = cx.debug_bounds("agent-official-card").unwrap();
        let api = cx.debug_bounds("agent-shared-card").unwrap();
        assert_eq!(official.size.width, api.size.width);
        assert_eq!(official.bottom(), api.top());
        assert!(cx.debug_bounds("agent-allocation").is_some());
        let summary = cx.debug_bounds("agent-summary").unwrap();
        assert!(summary.top() > cx.debug_bounds("agent-allocation").unwrap().bottom());
        assert!(summary.size.height > px(58.));
        assert!(cx.debug_bounds("channel-edit-codex-gateway").is_some());
        click!("channel-edit-codex-gateway");
        assert!(cx.debug_bounds("channel-delete-codex-gateway").is_some());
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
        click!("provider-accounts-toggle-dsh");
        assert!(cx.debug_bounds("inline-tray-dsh").is_some());
        let expanded_top = cx.debug_bounds("agent-allocation").unwrap().top();
        click!("provider-accounts-toggle-dsh");
        cx.update(|_, app| assert!(view.read(app).inline_accounts.expanded.is_none()));
        assert!(
            cx.debug_bounds("agent-allocation").unwrap().top() < expanded_top,
            "collapsing inline DSH tray should pull allocation back up"
        );
        click!("agent-tab-codex");
        // GPUI retains debug bounds across recycled frames. Verify both state and layout.
        cx.update(|_, app| {
            let panel = &view.read(app).agents;
            assert_eq!(panel.tab, 2);
            assert!(!panel.account_open);
            assert!(view.read(app).inline_accounts.expanded.is_none());
        });

        let bar = cx.debug_bounds("agent-actions").unwrap();
        assert!(
            bar.bottom() <= px(950.)
                && bar.top() > cx.debug_bounds("agent-summary").unwrap().bottom(),
            "{bar:?}"
        );
        click!("channel-edit-codex-gateway");
        click!("channel-delete-codex-gateway");
        assert!(cx.debug_bounds("remove-confirm").is_some());
        cx.update(|_, app| {
            let s = view.read(app);
            assert_eq!(
                s.editor.as_ref().unwrap().draft.id.as_deref(),
                Some("gateway")
            );
            assert!(s.removable_channel(&s.agents.removal.as_ref().unwrap().row));
        });
        click!("remove-cancel");
        click!("provider-setup-close");
        cx.update(|_, app| assert!(view.read(app).agents.removal.is_none()));
        assert!(drain().is_empty());
        let tab_before = cx.debug_bounds("agent-tab-dsh").unwrap();
        click!("agent-select-2-0");
        click!("agent-choice-0-1");
        assert_eq!(cx.debug_bounds("agent-tab-dsh").unwrap(), tab_before);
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
        click!("channel-edit-codex-gateway");
        click!("channel-delete-codex-gateway");
        assert!(cx.debug_bounds("remove-blocked").is_some());
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                assert_eq!(
                    s.editor.as_ref().unwrap().draft.id.as_deref(),
                    Some("gateway")
                );
                assert!(!s.removable_channel(&s.agents.removal.as_ref().unwrap().row));
                assert_eq!(s.agent_references("codex", "gateway"), vec!["Codex"]);
                s.escape(window, cx);
                assert!(s.agents.removal.is_none());
            })
        });
        assert!(drain().is_empty());
        inspect(cx);
        click!("provider-setup-close");
        click!("agent-select-2-1");
        click!("agent-choice-1-1");
        let sent = drain();
        let [
            Command::SaveAgentAllocation {
                request_id,
                agent,
                draft: true,
                allocation: Some(plan),
                ..
            },
        ] = sent.as_slice()
        else {
            panic!("expected only a draft")
        };
        let choice = &single_choice(plan);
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
        // The original dark settings surface adds 18px padding and a 1px border on each side.
        let dark_bar = cx.debug_bounds("agent-actions").unwrap();
        assert_eq!(dark_bar.size.width, bar.size.width - px(38.));
        assert_eq!(dark_bar.size.height, bar.size.height);
        assert!(dark_bar.top() > cx.debug_bounds("agent-summary").unwrap().bottom());
        click!("save-codex");
        let sent = drain();
        let [
            Command::SaveAgentAllocation {
                agent,
                draft: false,
                allocation: Some(plan),
                request_id,
                ..
            },
        ] = sent.as_slice()
        else {
            panic!("expected explicit save")
        };
        let saved = &single_choice(plan);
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
        cx.update(|_, app| {
            let shell = view.read(app);
            let row = &shell.providers.shared[0];
            assert_eq!(shell.agent_capacity(row), "直连 · 16K");
            assert_eq!(shell.agent_usage(row), vec!["主模型"]);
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
            Command::SaveAgentAllocation {
                agent,
                draft: false,
                allocation: Some(plan),
                ..
            },
        ] = sent.as_slice()
        else {
            panic!("expected a single window save")
        };
        let window = &single_choice(plan);
        assert_eq!(agent, "codex");
        assert_eq!(window.context_window, Some(12000));
        assert_eq!(window.target, saved.target);
        if AGY_MANAGED {
            let Command::SaveAgentAllocation { request_id, .. } = &sent[0] else {
                unreachable!()
            };
            cx.update(|win, app| {
                view.update(app, |s, cx| {
                    let mut result =
                        json!({"providers":{"claude-code":[],"codex":s.providers.shared}});
                    result["agentSettings"]["codex"]["default"] = json!(window);
                    s.receive(
                        ProviderSettingsReply {
                            request_id: *request_id,
                            result: ProviderSettingsResult::Snapshot(result),
                        },
                        win,
                        cx,
                    );
                });
                win.refresh();
                win.draw(app).clear();
            });
            click!("compaction-mode-custom");
            assert!(drain().is_empty());
            cx.update(|_, app| view.read(app).scroll.scroll_to_bottom());
            inspect(cx);
            click!("agent-select-2-5");
            click!("agent-choice-5-0");
            let sent = drain();
            let [
                Command::SaveAgentAllocation {
                    allocation: Some(plan),
                    draft: true,
                    ..
                },
            ] = sent.as_slice()
            else {
                panic!("expected a separate Codex compaction draft");
            };
            let draft = &single_choice(plan);
            assert_eq!(draft.target, saved.target);
            assert_eq!(draft.compaction.as_ref().unwrap().model, "first");
            assert!(draft.compaction_effort.is_none());
        }
    }

    #[test]
    fn claude_assignment_restore_and_save_do_not_overwrite_independent_compaction() {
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
                assert!(s.compaction_dirty());
                assert_eq!(s.compaction.draft.as_ref().unwrap().model, "mini");
                assert!(drain().is_empty());
                s.compaction.draft.as_mut().unwrap().mode = "follow".into();
                s.assignment_action(&super::AssignmentAction::Save, None, cx);
                assert!(drain().is_empty());
                s.compaction.draft.as_mut().unwrap().mode = "custom".into();
                s.select_compaction_mode("follow", cx);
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
            assert_eq!(options[0], ("默认 · 1M".into(), Value::Null));
            assert_eq!(options.last().unwrap(), &("1M".into(), json!(1_000_000)));
        }
        let astra = super::window_options(
            "antigravity",
            872_000,
            None,
            super::InterfaceLocale::Chinese,
        );
        assert_eq!(
            astra,
            vec![
                ("默认 · 872K".into(), Value::Null),
                ("128K".into(), json!(128_000)),
                ("256K".into(), json!(256_000)),
                ("512K".into(), json!(512_000)),
                ("872K".into(), json!(872_000)),
            ]
        );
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

    #[test]
    fn known_preset_provider_models_are_applied_automatically_in_other_agents() {
        use matou_native_core::provider_config::{ProviderConfigLocale, ProviderConfigStore};
        let root = std::env::temp_dir().join(format!("agent-auto-{}", uuid::Uuid::new_v4()));
        let store = ProviderConfigStore::new(&root, ProviderConfigLocale::ZhCn);
        let row = store
            .upsert(&json!({
                "cli":"claude-code","name":"DeepSeek","model":"deepseek-flash",
                "endpoint":"https://api.deepseek.com/anthropic","apiKey":"fixture-only",
                "modelMetadata":[{"id":"deepseek-flash","contextWindow":1048576}]
            }))
            .unwrap();
        let id = row["id"].as_str().unwrap().to_owned();
        let snapshot = store.snapshot().unwrap();
        assert_eq!(snapshot["providers"]["claude-code"][1]["agentCatalogs"]["dsh"]["protocol"], "openai-completions");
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
        let roles_load = requests
            .iter()
            .find_map(|cmd| match cmd {
                Command::GetClaudeRoleAssignments { request_id } => Some(*request_id),
                _ => None,
            })
            .unwrap();
        let settings_load = requests
            .iter()
            .find_map(|cmd| match cmd {
                Command::GetProviderSettings { request_id } => Some(*request_id),
                _ => None,
            })
            .unwrap();
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                assert!(s.receive_model_preferences(
                    &super::ClaudeModelPreferencesReply {
                        roles: super::ClaudeRoleAssignmentsReply {
                            request_id: summary_load,
                            assignments: Some(Default::default()),
                            web_search: None,
                            error: None,
                        },
                        compaction: Some(json!({"mode":"follow"})),
                    },
                    cx,
                ));
                assert_eq!(
                    s.assignments.receive(super::ClaudeRoleAssignmentsReply {
                        request_id: roles_load,
                        assignments: Some(Default::default()),
                        web_search: None,
                        error: None,
                    }),
                    None
                );
                s.receive(
                    ProviderSettingsReply {
                        request_id: settings_load,
                        result: ProviderSettingsResult::Snapshot(snapshot.clone()),
                    },
                    window,
                    cx,
                );
            });
            window.refresh();
            window.draw(app).clear();
        });
        std::thread::sleep(std::time::Duration::from_millis(
            super::SETTINGS_ANIMATION_MS + 10,
        ));
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, app| {
                window.refresh();
                window.draw(app).clear();
            });
        };
        let click = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
            let rect = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector}"));
            cx.simulate_click(rect.center(), Modifiers::none());
            cx.update(|window, app| {
                window.refresh();
                window.draw(app).clear();
            });
        };
        let scroll_bottom = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, app| {
                view.update(app, |s, _| {
                    s.editor
                        .as_ref()
                        .unwrap()
                        .body_scroll
                        .scroll_to_bottom()
                });
                window.refresh();
                window.draw(app).clear();
            });
        };
        let inspect = |cx: &mut gpui::VisualTestContext| {
            super::super::probe_provider_editor(|| {
                cx.update(|window, app| {
                    window.refresh();
                    window.draw(app).clear();
                });
            })
        };
        cx.simulate_resize(size(px(1200.), px(950.)));
        draw(cx);
        for tab in ["agent-tab-antigravity", "agent-tab-codex", "agent-tab-dsh"] {
            click(cx, tab);
            let selector: &'static str = Box::leak(format!("channel-edit-claude-code-{id}").into_boxed_str());
            click(cx, selector);
            scroll_bottom(cx);
            let form = inspect(cx);
            assert!(form.labels.contains_key("model-label"));
            assert!(cx.debug_bounds("catalog-toggle").is_none(), "{tab}");
            assert!(cx.debug_bounds("catalog-search").is_none());
            cx.update(|_, app| {
                let shell = view.read(app);
                let (agent, _, protocol) = super::TABS[shell.agents.tab];
                assert!(shell.agents.endpoints.is_none());
                let models = super::catalog_models(&shell.providers.shared[0], agent, protocol).unwrap();
                assert_eq!(models[0]["id"], "deepseek-flash");
                assert_eq!(models[0]["contextWindow"], 1048576);
                let shared=&shell.providers.shared;
                let target=json!({"source":shared[0]["cli"],"providerId":shared[0]["id"],"model":"deepseek-flash"});
                let levels=super::targeted_efforts(agent,&target,shared,super::InterfaceLocale::Chinese);
                let values:Vec<_>=levels.into_iter().map(|(_,v)|v).collect();
                assert_eq!(json!(values),json!([null,"none","low","high","max"]),"{agent}");
                assert!(values.contains(&json!("high")));
                assert!(matou_native_core::provider_config::search_catalog(&shared[0],agent).is_some());
            });
            click(cx, "provider-setup-close");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod chat_catalog_tests {
    use super::{TABS, catalog_models};
    use serde_json::json;
    #[test]
    fn chat_only_shared_models_are_selectable_without_reentering_a_key() {
        let shared = json!({"cli":"codex","id":"shared","agentCatalogs":{"dsh":{"protocol":"openai-completions","models":[{"id":"verified","contextWindow":128000}]}}});
        for (agent, _, protocol) in TABS {
            assert_eq!(
                catalog_models(&shared, agent, protocol).map(Vec::len),
                Some(1),
                "{agent}"
            );
        }
    }
}

#[cfg(test)]
mod unified_route_tests {
    use super::{Command, RuntimeCommands, SettingsShell, TABS, catalog_models, route_badge, managed_subscription_catalog, InterfaceLocale, json, SETTINGS_ANIMATION_MS};
    use gpui::px;
    use matou_native_runtime::protocol::{ProviderSettingsReply, ProviderSettingsResult};
    #[test]
    fn four_agent_channel_cards_render_subscription_badges_and_account_actions() {
        use gpui::{TestAppContext, size};
        let mut app = TestAppContext::single();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (view, cx) = app.add_window_view(|window, cx| SettingsShell::new(commands, window, cx));
        let request = drain().into_iter().find_map(|command| match command {
            Command::GetProviderSettings { request_id } => Some(request_id), _ => None,
        }).unwrap();
        let account = |id: &str, provider: &str| json!({
            "cli":"claude-code","id":id,"name":id,"kind":"subscription",
            "subscription":{"provider":provider,"account":{"status":"ready","email":"fixture@example.invalid"},
            "modelMetadata":[{"id":"gemini-demo","contextWindow":200000}]}
        });
        let snapshot = json!({"revision":1,"providers":{"claude-code":[
            {"id":"official","builtIn":true,"cli":"claude-code","name":"Official"},
            account("ChatGPT fixture", "codex"), account("Antigravity fixture", "antigravity")], "codex":[]}});
        cx.simulate_resize(size(px(1200.), px(1400.)));
        cx.update(|window, app| {
            view.update(app, |shell, cx| {
                shell.receive(ProviderSettingsReply { request_id:request,
                    result:ProviderSettingsResult::Snapshot(snapshot) }, window, cx);
            });
            window.refresh();
            window.draw(app).clear();
        });
        std::thread::sleep(std::time::Duration::from_millis(SETTINGS_ANIMATION_MS + 10));
        for (tab, (agent, _, _)) in TABS.into_iter().enumerate() {
            cx.update(|window, app| {
                view.update(app, |shell, _| shell.agents.tab = tab);
                window.refresh();
                window.draw(app).clear();
            });
            let probe = super::super::probe_provider_editor(|| cx.update(|window, app| {
                window.refresh();
                window.draw(app).clear();
            }));
            for id in ["ChatGPT fixture", "Antigravity fixture"] {
                let home = if id == "ChatGPT fixture" { "codex" } else { "antigravity" };
                if home == agent {
                    assert!(
                        !probe.bounds.contains_key(&format!("provider-row-{id}")),
                        "own-brand managed subscription should not duplicate native {agent}"
                    );
                    continue;
                }
                let row = &probe.bounds[&format!("provider-row-{id}")];
                let actions = &probe.bounds[&format!("provider-actions-{id}")];
                assert!(actions.left() >= row.left() && actions.right() <= row.right(), "{agent} {id}");
                let badge = &probe.labels[&format!("provider-route-{id}")];
                assert!(badge.contains("跨端订阅"), "{agent} {badge}");
                let edit = if home == "codex" {
                    "channel-edit-claude-code-ChatGPT fixture"
                } else {
                    "channel-edit-claude-code-Antigravity fixture"
                };
                assert!(cx.debug_bounds(edit).is_some());
            }
            assert_eq!(probe.labels["refresh-models"], "刷新模型");
            assert!(probe.enabled["refresh-models"]);
        }
    }

    #[test]
    fn subscription_badges_follow_receiving_agent_and_never_show_transport_identity() {
        for (source, home) in [("codex-subscription", "codex"), ("antigravity-subscription", "antigravity")] {
            for (agent, _, _) in TABS {
                let row = json!({"source":source});
                assert_eq!(route_badge(&row, agent, InterfaceLocale::English),
                    if home == agent { "Subscription" } else { "Cross-agent sub" });
                assert_eq!(route_badge(&row, agent, InterfaceLocale::Chinese),
                    if home == agent { "受管订阅" } else { "跨端订阅" });
            }
        }
        assert_eq!(route_badge(&json!({"viaChat":true}), "codex", InterfaceLocale::English), "Converted");
        assert_eq!(route_badge(&json!({}), "codex", InterfaceLocale::English), "Direct");
    }

    #[test]
    fn both_ready_managed_accounts_are_available_to_every_agent() {
        for provider in ["codex", "antigravity"] {
            let account = json!({"cli":"claude-code","id":"account","kind":"subscription","name":"Work",
                "subscription":{"provider":provider,"account":{"status":"ready"},"modelMetadata":[
                    {"id":"gemini-demo","contextWindow":272000,"maxContextWindow":872000}
                ]}});
            for (agent, _, protocol) in TABS {
                let row = managed_subscription_catalog(&account, agent).unwrap();
                let models = catalog_models(&row, agent, protocol).unwrap();
                assert_eq!(models.len(), 1);
                assert_eq!(models[0]["contextWindow"], 872000);
            }
        }
    }

    #[test]
    fn non_claude_search_and_compaction_pickers_include_managed_subscriptions() {
        use gpui::{TestAppContext, size};
        let mut app = TestAppContext::single();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (view, cx) = app.add_window_view(|window, cx| SettingsShell::new(commands, window, cx));
        let request = drain()
            .into_iter()
            .find_map(|command| match command {
                Command::GetProviderSettings { request_id } => Some(request_id),
                _ => None,
            })
            .unwrap();
        let snapshot = json!({
            "revision": 1,
            "providers": {
                "claude-code": [
                    {"id": "anthropic-official", "builtIn": true, "cli": "claude-code", "name": "Anthropic 官方"},
                    {
                        "id": "chatgpt-sub", "cli": "claude-code", "kind": "subscription", "name": "ChatGPT",
                        "subscription": {
                            "provider": "codex",
                            "account": {"status": "ready", "email": "fixture@example.invalid"},
                            "modelMetadata": [{
                                "id": "gpt-6.3-astra",
                                "contextWindow": 272000,
                                "maxContextWindow": 872000,
                                "supportedEfforts": ["low", "medium", "high", "xhigh"]
                            }]
                        }
                    },
                    {
                        "id": "ds", "cli": "claude-code", "name": "DeepSeek",
                        "endpoint": "https://api.deepseek.com/anthropic", "hasApiKey": true,
                        "model": "deepseek-flash",
                        "agentCatalogs": {"dsh": {"protocol": "openai-completions", "endpoint": "https://api.deepseek.com/v1", "models": [{"id": "deepseek-flash", "contextWindow": 1048576}]}}
                    },
                    {
                        "id": "oc", "cli": "claude-code", "name": "opencode",
                        "endpoint": "https://opencode.ai/inference/go/anthropic", "hasApiKey": true,
                        "model": "deepseek-v4.1-flash",
                        "agentCatalogs": {"dsh": {"protocol": "openai-completions", "endpoint": "https://opencode.ai/inference/go/v1", "models": [{"id": "deepseek-v4.1-flash", "contextWindow": 1048576}]}}
                    }
                ],
                "codex": []
            },
            "agentSettings": {
                "antigravity": {
                    "allocation": {
                        "defaultIndex": 0,
                        "rows": [{"target": {"source": "codex-subscription", "providerId": "chatgpt-sub", "model": "gpt-6.3-astra"}}],
                        "webSearch": {"source": "codex-subscription", "providerId": "chatgpt-sub", "model": "gpt-6.3-astra"},
                        "compaction": {"source": "codex-subscription", "providerId": "chatgpt-sub", "model": "gpt-6.3-astra"}
                    }
                },
                "codex": {
                    "allocation": {
                        "defaultIndex": 0,
                        "rows": [{"target": {"source": "codex-native", "providerId": "", "model": ""}}],
                        "webSearch": {"source": "claude-code", "providerId": "ds", "model": "deepseek-flash"}
                    }
                },
                "dsh": {
                    "allocation": {
                        "defaultIndex": 0,
                        "rows": [{"target": {"source": "codex-subscription", "providerId": "chatgpt-sub", "model": "gpt-6.3-astra"}}],
                        "webSearch": {"source": "codex-subscription", "providerId": "chatgpt-sub", "model": "gpt-6.3-astra"},
                        "compaction": {"source": "codex-subscription", "providerId": "chatgpt-sub", "model": "gpt-6.3-astra"}
                    }
                }
            }
        });
        cx.simulate_resize(size(px(1200.), px(1400.)));
        cx.update(|window, app| {
            view.update(app, |shell, cx| {
                shell.receive(
                    ProviderSettingsReply {
                        request_id: request,
                        result: ProviderSettingsResult::Snapshot(snapshot),
                    },
                    window,
                    cx,
                );
            });
            window.refresh();
            window.draw(app).clear();
        });
        std::thread::sleep(std::time::Duration::from_millis(SETTINGS_ANIMATION_MS + 10));
        for tab in 1..4 {
            cx.update(|window, app| {
                view.update(app, |shell, _| shell.agents.tab = tab);
                window.refresh();
                window.draw(app).clear();
            });
            // Trigger rendering of search & compaction pickers with saved subscription targets.
            assert!(cx.debug_bounds("agent-search").is_some(), "tab {tab}");
            assert!(cx.debug_bounds("agent-summary").is_some(), "tab {tab}");
            cx.update(|_, app| {
                let shell = view.read(app);
                let agent = TABS[tab].0;
                let sources = super::main_sources(agent, &shell.providers);
                let has_chatgpt = sources.iter().any(|r| r["cli"] == "codex-subscription");
                assert_eq!(has_chatgpt, agent != "codex", "tab {tab} ({agent})");
            });
        }
    }
}
