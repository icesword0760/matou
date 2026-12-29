//! Inline multi-account dropdown tray rendered directly beneath official and
//! subscription provider rows (`Anthropic 官方`, `Google 官方订阅`,
//! `ChatGPT 官方`, `DSH 原生配置`, `ChatGPT`, `Antigravity`) in
//! `设置 → Agent → 已接入通道`.
use super::*;
use matou_native_runtime::claude_accounts::{
    ClaudeAccount, ClaudeAccountCommand, ClaudeAccountsState,
};
use matou_native_runtime::native_accounts::{
    AgyAccountCommand, AgyAccountState, CodexAccount, CodexAccountCommand, CodexAccountsState,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ClaudeInlineFlow {
    Add,
    Reauth { id: String, name: String },
    LoginCode,
    SaveDraft,
    SaveDetected,
    Rename { id: String },
    ConfirmSwitch { id: String, name: String, remember: bool },
    ConfirmRemove { id: String, name: String },
    Renewed { id: String, name: String, current: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CodexInlineFlow {
    Rename { id: String },
    ConfirmRemove { id: String, name: String },
}

#[derive(Default)]
pub(super) struct InlineAccountsState {
    pub(super) expanded: Option<String>,
    pub(super) claude_state: ClaudeAccountsState,
    pub(super) claude_busy: bool,
    pub(super) claude_notice: Option<String>,
    pub(super) claude_flow: Option<ClaudeInlineFlow>,
    pub(super) claude_input: Option<Entity<RenameInput>>,
    pub(super) codex_state: CodexAccountsState,
    pub(super) codex_loaded: bool,
    pub(super) codex_busy: bool,
    pub(super) codex_notice: Option<String>,
    pub(super) codex_flow: Option<CodexInlineFlow>,
    pub(super) codex_input: Option<Entity<RenameInput>>,
    pub(super) agy_state: AgyAccountState,
    pub(super) agy_loaded: bool,
    pub(super) agy_busy: bool,
    pub(super) agy_notice: Option<String>,
    /// `(provider_id, account_id, display_label, auto_switch_fallback_label)`
    pub(super) pending_sub_remove: Option<(String, String, String, Option<String>)>,
    pub(super) buttons: HashMap<String, FocusHandle>,
}

pub(crate) fn claude_state_has_alert(state: &ClaudeAccountsState) -> bool {
    let Some(current_id) = state.current_id.as_deref() else {
        return false;
    };
    let Some(current) = state.accounts.iter().find(|a| a.id == current_id) else {
        return false;
    };
    if current.needs_login {
        return true;
    }
    if let Some(usage) = current.usage.as_ref() {
        let exhausted = [usage.five_hour.as_ref(), usage.weekly.as_ref()]
            .into_iter()
            .flatten()
            .any(|w| w.used >= 99.5);
        if exhausted {
            return true;
        }
    }
    false
}

pub(crate) fn codex_state_has_alert(state: &CodexAccountsState) -> bool {
    if let Some(current_id) = state.current_id.as_deref()
        && let Some(current) = state.accounts.iter().find(|a| a.id == current_id)
        && current.needs_login
    {
        return true;
    }
    state.cli_available && !state.signed_in && !state.accounts.is_empty()
}

pub(crate) fn agy_state_has_alert(state: &AgyAccountState) -> bool {
    state.signed_in
        && state
            .quota
            .iter()
            .any(|b| b.used_percent.is_finite() && b.used_percent >= 99.5)
}

fn native_account_error_text(locale: InterfaceLocale, code: &str) -> String {
    match code {
        "codex-cli-missing" => locale
            .text(
                "未找到 Codex CLI，请先安装 codex 命令行工具。",
                "Codex CLI not found. Install the codex CLI first.",
            )
            .into(),
        "agy-cli-missing" => locale
            .text(
                "未找到 Antigravity CLI（agy），请先安装或确保在 PATH 中。",
                "Antigravity CLI (agy) not found. Install it or add it to PATH.",
            )
            .into(),
        "login-cancelled" => locale
            .text("已取消登录，当前原账号保持不变。", "Sign-in cancelled. Previous account preserved.")
            .into(),
        "empty-name" => locale
            .text("请填写账户名称。", "Enter an account name.")
            .into(),
        "account-not-found" => locale
            .text("未找到对应账号，请刷新列表后重试。", "Account not found. Refresh and try again.")
            .into(),
        "runtime" => locale
            .text("暂时无法连接账户服务，请稍后重试。", "Unable to reach the account service. Try again shortly.")
            .into(),
        other => other.to_owned(),
    }
}

fn format_codex_account_identity(account: &CodexAccount) -> String {
    let email = account.email.trim();
    let plan = account.plan.as_deref().unwrap_or("").trim();
    let core = match (email.is_empty(), plan.is_empty()) {
        (false, false) => format!("{email} · {plan}"),
        (false, true) => email.to_owned(),
        (true, false) => plan.to_owned(),
        (true, true) => String::new(),
    };
    let name = account.name.trim();
    let email_local = email.split('@').next().unwrap_or("");
    let custom_alias = !name.is_empty() && name != email && name != email_local;
    if custom_alias && !core.is_empty() {
        format!("{name} · {core}")
    } else if !core.is_empty() {
        core
    } else {
        name.to_owned()
    }
}

fn agy_bucket_short_label(id: &str, fallback: &str, locale: InterfaceLocale) -> String {
    match id {
        "gemini-5h" => "Gemini 5h".into(),
        "gemini-weekly" => locale.text("Gemini 周", "Gemini wk").into(),
        "3p-5h" => "Claude 5h".into(),
        "3p-weekly" => locale.text("Claude 周", "Claude wk").into(),
        _ => fallback.to_owned(),
    }
}

fn claude_quota_summary(account: &ClaudeAccount, locale: InterfaceLocale) -> String {
    let Some(usage) = account.usage.as_ref() else {
        return String::new();
    };
    let mut parts = Vec::new();
    if let Some(w) = usage.five_hour.as_ref() {
        let left = crate::ui_text::remaining_percent(100. - w.used);
        parts.push(match locale {
            InterfaceLocale::Chinese => format!("5 小时剩余 {left}"),
            InterfaceLocale::English => format!("5h {left} left"),
        });
    }
    if let Some(w) = usage.weekly.as_ref() {
        let left = crate::ui_text::remaining_percent(100. - w.used);
        parts.push(match locale {
            InterfaceLocale::Chinese => format!("每周剩余 {left}"),
            InterfaceLocale::English => format!("Weekly {left} left"),
        });
    }
    parts.join(" · ")
}

fn quota_bar_color(remaining: f64, skin: &ResolvedSkin, dark: bool) -> u32 {
    if remaining <= 1.0 {
        if skin.is_custom {
            skin.popover.danger_text
        } else if dark {
            0xf07570ff
        } else {
            0xc83e37ff
        }
    } else if remaining <= 20.0 {
        if dark { 0xe8a854ff } else { 0xc97b1aff }
    } else if skin.is_custom {
        skin.settings_ext.badge_cool_text
    } else if dark {
        0x52c788ff
    } else {
        0x1d8a55ff
    }
}

fn render_quota_bar(
    label: &str,
    used_percent: f64,
    skin: &ResolvedSkin,
    dark: bool,
    locale: InterfaceLocale,
) -> Div {
    let remaining = (100.0 - used_percent).clamp(0.0, 100.0);
    let ratio = (remaining / 100.0) as f32;
    let fill = quota_bar_color(remaining, skin, dark);
    let track = if skin.is_custom {
        skin.palette.workspace.line
    } else if dark {
        0xffffff1a
    } else {
        0x00000012
    };
    let left_text = crate::ui_text::remaining_percent(remaining);
    let caption = match locale {
        InterfaceLocale::Chinese => format!("{label} 剩余 {left_text}"),
        InterfaceLocale::English => format!("{label} {left_text} left"),
    };
    div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .min_w(px(120.))
        .max_w(px(180.))
        .flex_1()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .text_size(px(10.))
                .line_height(px(13.))
                .text_color(rgba(if remaining <= 1.0 {
                    fill
                } else {
                    skin.palette.workspace.muted
                }))
                .child(caption),
        )
        .child(
            div()
                .w_full()
                .h(px(4.))
                .rounded_full()
                .overflow_hidden()
                .bg(rgba(track))
                .child(
                    div()
                        .h_full()
                        .w(relative(ratio))
                        .rounded_full()
                        .bg(rgba(fill)),
                ),
        )
}

fn claude_error_text(locale: InterfaceLocale, code: &str) -> String {
    match code {
        "browser-missing" => locale
            .text(
                "未找到可用的 Chrome、Edge 或 Brave 浏览器，无法打开独立登录窗口。",
                "No supported Chrome, Edge, or Brave browser was found for the private sign-in window.",
            )
            .into(),
        "invalid-code" => locale
            .text("授权码无效或已过期，请重新复制完整授权码。", "The authorization code is invalid or expired.")
            .into(),
        "empty-name" => locale
            .text("请填写账户名称。", "Enter an account name.")
            .into(),
        "runtime" => locale
            .text("暂时无法连接账户服务，请稍后重试。", "Unable to reach the account service. Try again shortly.")
            .into(),
        other => other.to_owned(),
    }
}

impl SettingsShell {
    pub(crate) fn has_agent_account_alert(&self) -> bool {
        claude_state_has_alert(&self.inline_accounts.claude_state)
            || codex_state_has_alert(&self.inline_accounts.codex_state)
            || agy_state_has_alert(&self.inline_accounts.agy_state)
            || self.providers.has_subscription_alert()
    }

    pub(crate) fn sync_codex_accounts_state(
        &mut self,
        state: CodexAccountsState,
        busy: bool,
        cx: &mut Context<Self>,
    ) {
        let switched = state.switched;
        let has_error = state.error.is_some();
        if !has_error && !busy && !state.login_in_progress {
            self.inline_accounts.codex_flow = None;
            self.inline_accounts.codex_input = None;
        }
        if switched {
            self.inline_accounts.codex_notice = Some(
                self.locale
                    .text(
                        "✓ 已切换本机 Codex 账号，空闲会话正在无感切过去，忙碌会话会在本轮结束后自动重连。",
                        "✓ Switched local Codex account. Idle sessions reconnect seamlessly; busy ones switch once idle.",
                    )
                    .into(),
            );
        }
        self.inline_accounts.codex_loaded = self.inline_accounts.codex_loaded
            || !busy
            || state.cli_available
            || state.signed_in
            || !state.accounts.is_empty()
            || state.error.is_some();
        self.inline_accounts.codex_state = state;
        self.inline_accounts.codex_busy = busy;
        cx.notify();
    }

    pub(crate) fn sync_agy_account_state(
        &mut self,
        state: AgyAccountState,
        busy: bool,
        cx: &mut Context<Self>,
    ) {
        if state.switched {
            self.inline_accounts.agy_notice = Some(
                self.locale
                    .text(
                        "✓ 已切换 Google 官方账号，空闲会话正在无感切过去（不同 Google 账号的云端历史由官方隔离）。",
                        "✓ Switched Google account. Idle sessions reconnect seamlessly (cloud history is isolated per Google account).",
                    )
                    .into(),
            );
        }
        self.inline_accounts.agy_loaded = self.inline_accounts.agy_loaded
            || !busy
            || state.cli_available
            || state.signed_in
            || state.error.is_some();
        self.inline_accounts.agy_state = state;
        self.inline_accounts.agy_busy = busy;
        cx.notify();
    }

    pub(super) fn codex_official_identity_line(&self) -> Option<String> {
        let l = self.locale;
        let state = &self.inline_accounts.codex_state;
        if !self.inline_accounts.codex_loaded {
            return self.inline_accounts.codex_busy.then(|| {
                l.text("正在检测本机 Codex 账号…", "Checking local Codex account…")
                    .to_owned()
            });
        }
        if let Some(id) = state.current_id.as_deref()
            && let Some(acct) = state.accounts.iter().find(|a| a.id == id)
        {
            let formatted = format_codex_account_identity(acct);
            if !formatted.is_empty() {
                return Some(formatted);
            }
        }
        if state.cli_available && !state.signed_in {
            return Some(
                l.text(
                    "尚未登录 · 点右侧「账号」登录 ChatGPT",
                    "Not signed in · open Accounts to sign in",
                )
                .to_owned(),
            );
        }
        if !state.cli_available {
            return Some(l.text("未找到 Codex CLI", "Codex CLI not found").to_owned());
        }
        None
    }

    pub(super) fn agy_official_identity_line(&self) -> Option<String> {
        let l = self.locale;
        let state = &self.inline_accounts.agy_state;
        if !self.inline_accounts.agy_loaded {
            return self.inline_accounts.agy_busy.then(|| {
                l.text("正在检测本机 Google 账号…", "Checking local Google account…")
                    .to_owned()
            });
        }
        if state.signed_in {
            if let Some(email) = state.email.as_deref().filter(|e| !e.is_empty()) {
                return Some(email.to_owned());
            }
            return Some(
                l.text("已登录 Google 官方账号", "Signed in to Google account")
                    .to_owned(),
            );
        }
        if state.cli_available {
            return Some(
                l.text(
                    "尚未登录 · 点右侧「账号」登录 Google",
                    "Not signed in · open Accounts to sign in",
                )
                .to_owned(),
            );
        }
        Some(
            l.text("未找到 Antigravity CLI", "Antigravity CLI not found")
                .to_owned(),
        )
    }

    pub(super) fn agy_official_quota_line(&self) -> String {
        let l = self.locale;
        let state = &self.inline_accounts.agy_state;
        if !state.signed_in {
            return String::new();
        }
        if !state.quota.is_empty() {
            return state
                .quota
                .iter()
                .filter(|b| b.used_percent.is_finite())
                .map(|b| {
                    let left = crate::ui_text::remaining_percent(100.0 - b.used_percent);
                    let short = agy_bucket_short_label(&b.id, &b.label, l);
                    match l {
                        InterfaceLocale::Chinese => format!("{short} 剩 {left}"),
                        InterfaceLocale::English => format!("{short} {left} left"),
                    }
                })
                .collect::<Vec<_>>()
                .join(" · ");
        }
        if state.quota_loading {
            return l.text("正在获取实时额度…", "Fetching live quota…").to_owned();
        }
        String::new()
    }

    pub(super) fn native_official_status_label(&self, agent: &str) -> &'static str {
        let l = self.locale;
        match agent {
            "codex" if codex_state_has_alert(&self.inline_accounts.codex_state) => {
                l.text("需要重新登录", "Sign-in required")
            }
            "antigravity" if agy_state_has_alert(&self.inline_accounts.agy_state) => {
                l.text("额度已用尽", "Quota exhausted")
            }
            _ => "",
        }
    }

    pub(super) fn native_official_dropdown_button(
        &mut self,
        agent: &str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.skin.palette;
        let row_key = agent.to_owned();
        let expanded = self.inline_accounts.expanded.as_deref() == Some(row_key.as_str());
        let caret = if expanded { "▴" } else { "▾" };
        let (label, alert) = match agent {
            "codex" => {
                let count = self.inline_accounts.codex_state.accounts.len();
                let label = if count > 0 {
                    match self.locale {
                        InterfaceLocale::Chinese => format!("账号 ({count}) {caret}"),
                        InterfaceLocale::English => format!("Accounts ({count}) {caret}"),
                    }
                } else {
                    match self.locale {
                        InterfaceLocale::Chinese => format!("账号 {caret}"),
                        InterfaceLocale::English => format!("Accounts {caret}"),
                    }
                };
                (label, codex_state_has_alert(&self.inline_accounts.codex_state))
            }
            "antigravity" => {
                let label = match self.locale {
                    InterfaceLocale::Chinese => format!("账号 {caret}"),
                    InterfaceLocale::English => format!("Account {caret}"),
                };
                (label, agy_state_has_alert(&self.inline_accounts.agy_state))
            }
            _ => {
                let count = self.agents.dsh_profiles.len();
                let label = if count > 0 {
                    match self.locale {
                        InterfaceLocale::Chinese => format!("配置 ({count}) {caret}"),
                        InterfaceLocale::English => format!("Profiles ({count}) {caret}"),
                    }
                } else {
                    match self.locale {
                        InterfaceLocale::Chinese => format!("配置 {caret}"),
                        InterfaceLocale::English => format!("Profile {caret}"),
                    }
                };
                (label, false)
            }
        };
        let btn_id = format!("provider-accounts-toggle-{row_key}");
        let focus = self
            .inline_accounts
            .buttons
            .entry(btn_id.clone())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let border = if expanded {
            palette.workspace.accent
        } else {
            palette.workspace.line_strong
        };
        let bg = if expanded {
            if self.skin.is_custom {
                self.skin.settings_ext.card_muted_bg
            } else {
                palette.workspace.panel
            }
        } else {
            palette.settings.provider_action_background
        };
        let text = if expanded {
            palette.workspace.accent
        } else {
            palette.settings.provider_action_text
        };
        let danger_dot = if self.skin.is_custom {
            self.skin.popover.danger_text
        } else {
            0xc83e37ff
        };
        let button = div()
            .id(SharedString::from(btn_id.clone()))
            .debug_selector(move || btn_id.clone())
            .h(px(32.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .px(px(9.))
            .rounded(px(6.))
            .border_1()
            .border_color(rgba(border))
            .bg(rgba(bg))
            .text_size(px(11.))
            .font_weight(FontWeight(600.))
            .text_color(rgba(text))
            .whitespace_nowrap()
            .children(alert.then(|| div().size(px(6.)).rounded_full().bg(rgba(danger_dot))))
            .child(label);
        let toggle_key = row_key.clone();
        let hover_bg = palette.workspace.panel;
        wire_button(
            button
                .cursor_pointer()
                .hover(move |style| style.bg(rgba(hover_bg))),
            &focus,
            6.,
            self.keyboard_focus,
            move |this, _, cx| {
                this.inline_accounts.pending_sub_remove = None;
                if this.inline_accounts.expanded.as_deref() == Some(toggle_key.as_str()) {
                    this.inline_accounts.expanded = None;
                } else {
                    this.inline_accounts.expanded = Some(toggle_key.clone());
                    match toggle_key.as_str() {
                        "codex" => {
                            if !this.inline_accounts.codex_state.login_in_progress {
                                cx.emit(SettingsShellEvent::CodexAccountAction(
                                    CodexAccountCommand::List,
                                ));
                            }
                        }
                        "antigravity" => {
                            if !this.inline_accounts.agy_state.login_in_progress {
                                cx.emit(SettingsShellEvent::AgyAccountAction(
                                    AgyAccountCommand::Status,
                                ));
                            }
                        }
                        "dsh" => {
                            this.dsh_profiles(None, cx);
                        }
                        _ => {}
                    }
                }
                cx.notify();
            },
            cx,
        )
    }

    pub(crate) fn sync_claude_accounts_state(
        &mut self,
        state: ClaudeAccountsState,
        busy: bool,
        cx: &mut Context<Self>,
    ) {
        let prev_current = self.inline_accounts.claude_state.current_id.clone();
        let prev_detected = self
            .inline_accounts
            .claude_state
            .detected
            .as_ref()
            .map(|a| a.id.clone());
        let switched = state.switched;
        let has_error = state.error.is_some();

        if !has_error {
            if state.draft.is_some() {
                let default_name = state
                    .draft
                    .as_ref()
                    .map(|a| a.name.clone())
                    .unwrap_or_default();
                let is_reauth = state.reauth_id.is_some();
                if self.inline_accounts.claude_flow != Some(ClaudeInlineFlow::SaveDraft) {
                    self.inline_accounts.claude_flow = Some(ClaudeInlineFlow::SaveDraft);
                    self.inline_accounts.claude_input = (!is_reauth).then(|| {
                        self.make_inline_input(&default_name, "", cx)
                    });
                }
            } else if state.login_attempt_id.is_some() {
                if self.inline_accounts.claude_flow != Some(ClaudeInlineFlow::LoginCode) {
                    self.inline_accounts.claude_flow = Some(ClaudeInlineFlow::LoginCode);
                    self.inline_accounts.claude_input = Some(self.make_inline_input(
                        "",
                        self.locale.text("粘贴授权码", "Paste authorization code"),
                        cx,
                    ));
                }
            } else if matches!(
                self.inline_accounts.claude_flow,
                Some(
                    ClaudeInlineFlow::LoginCode
                        | ClaudeInlineFlow::SaveDraft
                        | ClaudeInlineFlow::SaveDetected
                        | ClaudeInlineFlow::Rename { .. }
                        | ClaudeInlineFlow::ConfirmSwitch { .. }
                        | ClaudeInlineFlow::ConfirmRemove { .. }
                        | ClaudeInlineFlow::Renewed { .. }
                )
            ) && !busy
            {
                if let Some(reauth_id) = state.renewed_ids.first().cloned()
                    && self.inline_accounts.claude_flow == Some(ClaudeInlineFlow::SaveDraft)
                    && let Some(acct) = state.accounts.iter().find(|a| a.id == reauth_id)
                {
                    let current = state.current_id.as_deref() == Some(reauth_id.as_str());
                    self.inline_accounts.claude_flow = Some(ClaudeInlineFlow::Renewed {
                        id: reauth_id,
                        name: acct.name.clone(),
                        current,
                    });
                } else {
                    self.inline_accounts.claude_flow = None;
                }
                self.inline_accounts.claude_input = None;
            }
        }
        if switched {
            self.inline_accounts.claude_notice = Some(
                self.locale
                    .text(
                        "✓ 已切换默认 Claude 账户，正在运行的官方会话约 30 秒内切过去。",
                        "✓ Switched default Claude account. Running official sessions pick it up in ~30s.",
                    )
                    .into(),
            );
        }
        let current_name = state
            .current_id
            .as_deref()
            .and_then(|id| state.accounts.iter().find(|a| a.id == id))
            .map(|a| a.name.clone());
        let identity_changed = switched
            || prev_current != state.current_id
            || prev_detected != state.detected.as_ref().map(|a| a.id.clone());
        self.inline_accounts.claude_state = state;
        self.inline_accounts.claude_busy = busy;
        if identity_changed {
            self.claude_account_changed(current_name, cx);
        } else {
            self.set_claude_account_label(current_name);
            cx.notify();
        }
    }

    fn make_inline_input(
        &self,
        initial: &str,
        placeholder: &str,
        cx: &mut Context<Self>,
    ) -> Entity<RenameInput> {
        let palette = self.skin.palette.workspace;
        cx.new(|cx| {
            let mut input = RenameInput::new(initial.into(), cx);
            input.search_style = true;
            input.focus = input.focus.clone().tab_stop(true);
            input.placeholder = placeholder.into();
            input.placeholder_color = Some(rgba(palette.muted));
            input.text_color = Some(rgba(palette.text));
            input
        })
    }

    fn inline_button(
        &mut self,
        id: String,
        label: impl Into<SharedString>,
        primary: bool,
        danger: bool,
        disabled: bool,
        activate: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.skin.palette;
        let colors = EditorColors::new(&self.skin);
        let focus = self
            .inline_accounts
            .buttons
            .entry(id.clone())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let (bg, border, text, hover_bg) = if primary {
            let primary_bg = if self.skin.is_custom {
                self.skin.popover_primary_bg()
            } else {
                colors.primary
            };
            let primary_text = if self.skin.is_custom {
                self.skin.popover_primary_text()
            } else {
                0xffffffff
            };
            (primary_bg, primary_bg, primary_text, colors.primary_hover)
        } else if danger {
            (
                colors.error_bg,
                colors.error_line,
                colors.error_text,
                colors.error_bg,
            )
        } else {
            (
                palette.settings.provider_action_background,
                palette.workspace.line_strong,
                palette.settings.provider_action_text,
                palette.workspace.panel,
            )
        };
        let btn = div()
            .id(SharedString::from(id))
            .h(px(28.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .px(px(9.))
            .rounded(px(6.))
            .border_1()
            .border_color(rgba(border))
            .bg(rgba(bg))
            .text_size(px(11.))
            .font_weight(FontWeight(600.))
            .text_color(rgba(text))
            .whitespace_nowrap()
            .child(label.into());
        if disabled {
            btn.opacity(0.5).cursor(CursorStyle::OperationNotAllowed)
        } else {
            wire_button(
                btn.cursor_pointer()
                    .hover(move |style| style.bg(rgba(hover_bg))),
                &focus,
                6.,
                self.keyboard_focus,
                activate,
                cx,
            )
        }
    }

    pub(super) fn claude_official_summary(&self) -> (String, String, bool, usize) {
        let state = &self.inline_accounts.claude_state;
        let count = state.accounts.len();
        let current = state
            .current_id
            .as_deref()
            .and_then(|id| state.accounts.iter().find(|a| a.id == id));
        let Some(current) = current else {
            return (String::new(), String::new(), false, count);
        };
        let identity = if current.email.is_empty() {
            current.name.clone()
        } else {
            format!("{} · {}", current.name, current.email)
        };
        let quota = if current.needs_login {
            String::new()
        } else {
            claude_quota_summary(current, self.locale)
        };
        (identity, quota, current.needs_login, count)
    }

    pub(super) fn subscription_account_count(&self, provider: &Value) -> usize {
        let id = provider["id"].as_str().unwrap_or_default();
        if let Some(details) = self.providers.subscription_details(id)
            && let Some(arr) = details["accounts"].as_array()
            && !arr.is_empty()
        {
            return arr.len();
        }
        provider["subscription"]["accounts"]
            .as_array()
            .map(|a| a.len())
            .filter(|n| *n > 0)
            .unwrap_or(1)
    }

    pub(super) fn accounts_dropdown_button(
        &mut self,
        row_key: String,
        count: usize,
        alert: bool,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.skin.palette;
        let expanded = self.inline_accounts.expanded.as_deref() == Some(row_key.as_str());
        let caret = if expanded { "▴" } else { "▾" };
        let label = if count > 0 {
            match self.locale {
                InterfaceLocale::Chinese => format!("账号 ({count}) {caret}"),
                InterfaceLocale::English => format!("Accounts ({count}) {caret}"),
            }
        } else {
            match self.locale {
                InterfaceLocale::Chinese => format!("账号 {caret}"),
                InterfaceLocale::English => format!("Accounts {caret}"),
            }
        };
        let btn_id = format!("provider-accounts-toggle-{row_key}");
        let focus = self
            .inline_accounts
            .buttons
            .entry(btn_id.clone())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let border = if expanded {
            palette.workspace.accent
        } else {
            palette.workspace.line_strong
        };
        let bg = if expanded {
            if self.skin.is_custom {
                self.skin.settings_ext.card_muted_bg
            } else {
                palette.workspace.panel
            }
        } else {
            palette.settings.provider_action_background
        };
        let text = if expanded {
            palette.workspace.accent
        } else {
            palette.settings.provider_action_text
        };
        let danger_dot = if self.skin.is_custom {
            self.skin.popover.danger_text
        } else {
            0xc83e37ff
        };
        let button = div()
            .id(SharedString::from(btn_id.clone()))
            .debug_selector(move || btn_id.clone())
            .h(px(32.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .px(px(9.))
            .rounded(px(6.))
            .border_1()
            .border_color(rgba(border))
            .bg(rgba(bg))
            .text_size(px(11.))
            .font_weight(FontWeight(600.))
            .text_color(rgba(text))
            .whitespace_nowrap()
            .children(alert.then(|| {
                div()
                    .size(px(6.))
                    .rounded_full()
                    .bg(rgba(danger_dot))
            }))
            .child(label);
        if disabled {
            button.opacity(0.55).cursor(CursorStyle::OperationNotAllowed)
        } else {
            let toggle_key = row_key.clone();
            let hover_bg = palette.workspace.panel;
            wire_button(
                button
                    .cursor_pointer()
                    .hover(move |style| style.bg(rgba(hover_bg))),
                &focus,
                6.,
                self.keyboard_focus,
                move |this, _, cx| {
                    this.inline_accounts.pending_sub_remove = None;
                    if this.inline_accounts.expanded.as_deref() == Some(toggle_key.as_str()) {
                        this.inline_accounts.expanded = None;
                    } else {
                        this.inline_accounts.expanded = Some(toggle_key.clone());
                        if toggle_key == "anthropic-official" {
                            cx.emit(SettingsShellEvent::ClaudeAccountAction(
                                ClaudeAccountCommand::List,
                            ));
                        }
                    }
                    cx.notify();
                },
                cx,
            )
        }
    }

    pub(super) fn render_inline_accounts_tray(
        &mut self,
        provider: &Value,
        row_key: &str,
        is_claude_official: bool,
        is_native_official: bool,
        is_subscription: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if self.inline_accounts.expanded.as_deref() != Some(row_key) {
            return None;
        }
        if is_claude_official {
            Some(self.render_claude_inline_tray(cx))
        } else if is_native_official {
            match row_key {
                "codex" => Some(self.render_codex_inline_tray(cx)),
                "antigravity" => Some(self.render_agy_inline_tray(cx)),
                "dsh" => Some(self.render_dsh_inline_tray(cx)),
                _ => None,
            }
        } else if is_subscription {
            Some(self.render_subscription_inline_tray(provider, cx))
        } else {
            None
        }
    }

    fn tray_shell(&self) -> Div {
        let palette = self.skin.palette;
        let dark = self.skin.settings_is_dark();
        let bg = if self.skin.is_custom {
            self.skin.settings_ext.card_muted_bg
        } else if dark {
            0xffffff08
        } else {
            0x00000005
        };
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(16.))
            .py(px(12.))
            .border_t_1()
            .border_color(rgba(palette.workspace.line))
            .bg(rgba(bg))
    }

    fn render_claude_inline_tray(&mut self, cx: &mut Context<Self>) -> Div {
        let palette = self.skin.palette;
        let dark = self.skin.settings_is_dark();
        let colors = EditorColors::new(&self.skin);
        let locale = self.locale;
        let state = self.inline_accounts.claude_state.clone();
        let busy = self.inline_accounts.claude_busy;
        let flow = self.inline_accounts.claude_flow.clone();

        let refresh_btn = self.inline_button(
            "inline-claude-refresh".into(),
            if busy {
                locale.text("刷新中…", "Refreshing…")
            } else {
                locale.text("刷新额度", "Refresh usage")
            },
            false,
            false,
            busy,
            |this, _, cx| {
                this.inline_accounts.claude_notice = None;
                cx.emit(SettingsShellEvent::ClaudeAccountAction(
                    ClaudeAccountCommand::RefreshUsage,
                ));
            },
            cx,
        );
        let add_btn = self.inline_button(
            "inline-claude-add".into(),
            locale.text("＋ 添加账号", "+ Add account"),
            true,
            false,
            busy,
            |this, _, cx| {
                this.inline_accounts.claude_notice = None;
                this.inline_accounts.claude_flow = Some(ClaudeInlineFlow::Add);
                this.inline_accounts.claude_input = None;
                cx.notify();
            },
            cx,
        );

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(8.))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgba(palette.workspace.muted))
                    .child(locale.text(
                        "本机默认 Claude 账户 · 切换后正在运行的官方会话约 30 秒内切过去",
                        "Device-default Claude accounts · Running official sessions switch in ~30s",
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(refresh_btn)
                    .child(add_btn),
            );

        let mut tray = self.tray_shell().child(header);

        if let Some(error) = state.error.as_deref() {
            tray = tray.child(
                div()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(rgba(colors.error_line))
                    .bg(rgba(colors.error_bg))
                    .text_size(px(11.))
                    .text_color(rgba(colors.error_text))
                    .child(claude_error_text(locale, error)),
            );
        }

        if let Some(notice) = self.inline_accounts.claude_notice.clone() {
            tray = tray.child(
                div()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(7.))
                    .bg(rgba(if self.skin.is_custom {
                        self.skin.settings_ext.badge_cool_bg
                    } else if dark {
                        0x35b87925
                    } else {
                        0x22965a1f
                    }))
                    .text_size(px(11.))
                    .text_color(rgba(if self.skin.is_custom {
                        self.skin.settings_ext.badge_cool_text
                    } else if dark {
                        0x8ce3b3ff
                    } else {
                        0x16794bff
                    }))
                    .child(notice),
            );
        }

        if let Some(detected) = state.detected.as_ref()
            && flow.is_none()
        {
            let name = detected.name.clone();
            let save_btn = self.inline_button(
                "inline-claude-save-detected".into(),
                locale.text("保存当前账户", "Save current account"),
                true,
                false,
                busy,
                move |this, _, cx| {
                    this.inline_accounts.claude_flow = Some(ClaudeInlineFlow::SaveDetected);
                    this.inline_accounts.claude_input =
                        Some(this.make_inline_input(&name, "", cx));
                    cx.notify();
                },
                cx,
            );
            tray = tray.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .px(px(11.))
                    .py(px(9.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgba(palette.workspace.line_strong))
                    .bg(rgba(palette.workspace.panel))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.))
                            .text_color(rgba(palette.workspace.text))
                            .child(format!(
                                "{} · {}",
                                locale.text("发现本机已有 Claude 登录", "Existing Claude sign-in found"),
                                detected.email
                            )),
                    )
                    .child(save_btn),
            );
        }

        if let Some(active_flow) = flow {
            tray = tray.child(self.render_claude_inline_flow(active_flow, &state, busy, cx));
        }

        if state.accounts.is_empty() {
            tray = tray.child(
                div()
                    .py(px(12.))
                    .text_size(px(11.5))
                    .text_color(rgba(palette.workspace.muted))
                    .child(if busy {
                        locale.text("正在读取本机 Claude 账户…", "Reading local Claude accounts…")
                    } else {
                        locale.text(
                            "暂无已保存的 Claude 账户。点右上角「＋ 添加账号」登录，支持保存多个号随时切换。",
                            "No saved Claude accounts yet. Click \"+ Add account\" to sign in and save multiple accounts.",
                        )
                    }),
            );
            return tray;
        }

        for account in &state.accounts {
            let current = state.current_id.as_deref() == Some(account.id.as_str());
            let renewed = state.renewed_ids.contains(&account.id);
            let card_bg = if current {
                if self.skin.is_custom {
                    self.skin.popover_card_active_bg()
                } else if dark {
                    0x293549ff
                } else {
                    0xf4f8feff
                }
            } else {
                palette.workspace.panel
            };
            let card_border = if current {
                if self.skin.is_custom {
                    self.skin.popover_card_active_border()
                } else {
                    palette.workspace.accent
                }
            } else {
                palette.workspace.line
            };
            let quota_exhausted = !account.needs_login
                && account.usage.as_ref().is_some_and(|u| {
                    [u.five_hour.as_ref(), u.weekly.as_ref()]
                        .into_iter()
                        .flatten()
                        .any(|w| w.used >= 99.5)
                });

            let mut badges = div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight(650.))
                        .text_color(rgba(palette.workspace.text))
                        .child(account.name.clone()),
                );
            if current {
                badges = badges.child(
                    div()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded_full()
                        .text_size(px(10.))
                        .line_height(px(12.))
                        .bg(rgba(if self.skin.is_custom {
                            self.skin.settings_ext.badge_cool_bg
                        } else if dark {
                            0x35b87925
                        } else {
                            0x22965a1f
                        }))
                        .text_color(rgba(if self.skin.is_custom {
                            self.skin.settings_ext.badge_cool_text
                        } else if dark {
                            0x8ce3b3ff
                        } else {
                            0x16794bff
                        }))
                        .child(locale.text("当前默认", "Default")),
                );
            }
            if account.needs_login {
                badges = badges.child(
                    div()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded_full()
                        .text_size(px(10.))
                        .line_height(px(12.))
                        .bg(rgba(colors.error_bg))
                        .text_color(rgba(colors.error_text))
                        .child(locale.text("需要重新登录", "Sign-in required")),
                );
            } else if quota_exhausted {
                badges = badges.child(
                    div()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded_full()
                        .text_size(px(10.))
                        .line_height(px(12.))
                        .bg(rgba(colors.error_bg))
                        .text_color(rgba(colors.error_text))
                        .child(locale.text("额度已满", "Quota full")),
                );
            }

            let mut actions = div().flex().items_center().flex_none().gap(px(6.));
            if account.needs_login {
                let id = account.id.clone();
                let name = account.name.clone();
                actions = actions.child(self.inline_button(
                    format!("inline-claude-reauth-{}", account.id),
                    if renewed {
                        locale.text("继续处理", "Continue")
                    } else {
                        locale.text("重新登录", "Sign in again")
                    },
                    true,
                    false,
                    busy,
                    move |this, _, cx| {
                        this.inline_accounts.claude_flow = Some(if renewed {
                            ClaudeInlineFlow::Renewed {
                                id: id.clone(),
                                name: name.clone(),
                                current,
                            }
                        } else {
                            ClaudeInlineFlow::Reauth {
                                id: id.clone(),
                                name: name.clone(),
                            }
                        });
                        this.inline_accounts.claude_input = None;
                        cx.notify();
                    },
                    cx,
                ));
            } else if !current {
                let id = account.id.clone();
                let name = account.name.clone();
                let remember_scope = state.remember_scope;
                actions = actions.child(self.inline_button(
                    format!("inline-claude-switch-{}", account.id),
                    locale.text("切换到此号", "Switch to this"),
                    true,
                    false,
                    busy,
                    move |this, _, cx| {
                        this.inline_accounts.claude_notice = None;
                        if renewed {
                            this.inline_accounts.claude_flow = Some(ClaudeInlineFlow::Renewed {
                                id: id.clone(),
                                name: name.clone(),
                                current: false,
                            });
                            cx.notify();
                        } else if remember_scope {
                            cx.emit(SettingsShellEvent::ClaudeAccountAction(
                                ClaudeAccountCommand::Switch {
                                    id: id.clone(),
                                    remember_scope: true,
                                },
                            ));
                        } else {
                            this.inline_accounts.claude_flow =
                                Some(ClaudeInlineFlow::ConfirmSwitch {
                                    id: id.clone(),
                                    name: name.clone(),
                                    remember: false,
                                });
                            cx.notify();
                        }
                    },
                    cx,
                ));
            }

            let rename_id = account.id.clone();
            let rename_name = account.name.clone();
            actions = actions.child(self.inline_button(
                format!("inline-claude-rename-{}", account.id),
                locale.text("重命名", "Rename"),
                false,
                false,
                busy,
                move |this, _, cx| {
                    this.inline_accounts.claude_flow =
                        Some(ClaudeInlineFlow::Rename { id: rename_id.clone() });
                    this.inline_accounts.claude_input =
                        Some(this.make_inline_input(&rename_name, "", cx));
                    cx.notify();
                },
                cx,
            ));

            let remove_id = account.id.clone();
            let remove_name = account.name.clone();
            actions = actions.child(self.inline_button(
                format!("inline-claude-remove-{}", account.id),
                locale.text("移除", "Remove"),
                false,
                true,
                busy,
                move |this, _, cx| {
                    this.inline_accounts.claude_flow = Some(ClaudeInlineFlow::ConfirmRemove {
                        id: remove_id.clone(),
                        name: remove_name.clone(),
                    });
                    cx.notify();
                },
                cx,
            ));

            let mut card = div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .px(px(12.))
                .py(px(10.))
                .rounded(px(8.))
                .border_1()
                .border_color(rgba(card_border))
                .bg(rgba(card_bg))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(badges)
                                .when(!account.email.is_empty(), |col| {
                                    col.child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(rgba(palette.workspace.muted))
                                            .child(account.email.clone()),
                                    )
                                }),
                        )
                        .child(actions),
                );

            if !account.needs_login {
                if let Some(usage) = account.usage.as_ref() {
                    let mut bars = div().flex().items_center().flex_wrap().gap(px(14.));
                    if let Some(five) = usage.five_hour.as_ref() {
                        bars = bars.child(render_quota_bar(
                            locale.text("5 小时", "5h"),
                            five.used,
                            &self.skin,
                            dark,
                            locale,
                        ));
                    }
                    if let Some(weekly) = usage.weekly.as_ref() {
                        bars = bars.child(render_quota_bar(
                            locale.text("每周", "Weekly"),
                            weekly.used,
                            &self.skin,
                            dark,
                            locale,
                        ));
                    }
                    card = card.child(bars);
                } else {
                    card = card.child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgba(palette.workspace.muted))
                            .child(locale.text(
                                "使用此账户后自动记录额度，或点右上角「刷新额度」立即查看",
                                "Usage records after use, or click \"Refresh usage\"",
                            )),
                    );
                }
            }

            tray = tray.child(card);
        }

        tray
    }

    fn render_claude_inline_flow(
        &mut self,
        flow: ClaudeInlineFlow,
        state: &ClaudeAccountsState,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let palette = self.skin.palette;
        let colors = EditorColors::new(&self.skin);
        let locale = self.locale;
        let mut box_div = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(12.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgba(palette.workspace.accent))
            .bg(rgba(palette.workspace.panel));

        let input_box = self.inline_accounts.claude_input.clone().map(|input| {
            div()
                .rounded(px(6.))
                .border_1()
                .border_color(rgba(if self.skin.is_custom {
                    self.skin.settings_ext.input_border
                } else {
                    palette.workspace.line_strong
                }))
                .bg(rgba(palette.settings.input_background))
                .px(px(10.))
                .child(input)
        });

        let cancel_btn = self.inline_button(
            "inline-claude-flow-cancel".into(),
            locale.text("取消", "Cancel"),
            false,
            false,
            false,
            |this, _, cx| {
                let was_login = matches!(
                    this.inline_accounts.claude_flow,
                    Some(ClaudeInlineFlow::LoginCode | ClaudeInlineFlow::SaveDraft)
                );
                this.inline_accounts.claude_flow = None;
                this.inline_accounts.claude_input = None;
                if was_login {
                    cx.emit(SettingsShellEvent::ClaudeAccountAction(
                        ClaudeAccountCommand::CancelLogin,
                    ));
                }
                cx.notify();
            },
            cx,
        );

        match flow {
            ClaudeInlineFlow::Add => {
                let start = self.inline_button(
                    "inline-claude-start-add".into(),
                    locale.text("打开独立隐私窗口登录", "Open private sign-in window"),
                    true,
                    false,
                    busy,
                    |_, _, cx| {
                        cx.emit(SettingsShellEvent::ClaudeAccountAction(
                            ClaudeAccountCommand::Login { replace_id: None },
                        ));
                    },
                    cx,
                );
                box_div = box_div
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight(650.))
                            .text_color(rgba(palette.workspace.text))
                            .child(locale.text("添加 Claude 账户", "Add Claude account")),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgba(palette.workspace.muted))
                            .child(locale.text(
                                "将在独立隐私浏览器窗口中打开 Claude 官方登录页，不会覆盖你常用浏览器的登录态。",
                                "Opens Claude sign-in in a separate private browser window.",
                            )),
                    )
                    .child(div().flex().items_center().gap(px(8.)).child(start).child(cancel_btn));
            }
            ClaudeInlineFlow::Reauth { id, name } => {
                let start = self.inline_button(
                    "inline-claude-start-reauth".into(),
                    locale.text("打开隐私窗口重新登录", "Open private window to sign in again"),
                    true,
                    false,
                    busy,
                    move |_, _, cx| {
                        cx.emit(SettingsShellEvent::ClaudeAccountAction(
                            ClaudeAccountCommand::Login {
                                replace_id: Some(id.clone()),
                            },
                        ));
                    },
                    cx,
                );
                box_div = box_div
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight(650.))
                            .text_color(rgba(palette.workspace.text))
                            .child(format!(
                                "{}「{name}」",
                                locale.text("重新登录", "Sign in again ")
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgba(palette.workspace.muted))
                            .child(locale.text(
                                "请使用原账户重新授权。",
                                "Authorize the original Claude account again.",
                            )),
                    )
                    .child(div().flex().items_center().gap(px(8.)).child(start).child(cancel_btn));
            }
            ClaudeInlineFlow::LoginCode => {
                let attempt_id = state.login_attempt_id.clone().unwrap_or_default();
                let submit = self.inline_button(
                    "inline-claude-submit-code".into(),
                    locale.text("提交授权码", "Submit code"),
                    true,
                    false,
                    busy || attempt_id.is_empty() || state.login_code_submitted,
                    move |this, _, cx| {
                        let Some(input) = this.inline_accounts.claude_input.clone() else {
                            return;
                        };
                        let code = input.read(cx).text.clone();
                        input.update(cx, |i, cx| i.clear_sensitive(cx));
                        cx.emit(SettingsShellEvent::ClaudeAccountAction(
                            ClaudeAccountCommand::SubmitLoginCode {
                                attempt_id: attempt_id.clone(),
                                code,
                            },
                        ));
                    },
                    cx,
                );
                box_div = box_div
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight(650.))
                            .text_color(rgba(palette.workspace.text))
                            .child(locale.text("在独立窗口完成登录", "Finish sign-in in browser")),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgba(palette.workspace.muted))
                            .child(if state.login_code_submitted {
                                locale.text("授权码已提交，正在核对账户…", "Code submitted. Verifying…")
                            } else {
                                locale.text(
                                    "授权完成后，将页面给出的完整授权码粘贴到下方并提交。",
                                    "After authorizing in the browser, paste the full code below.",
                                )
                            }),
                    )
                    .children((!state.login_code_submitted).then_some(input_box).flatten())
                    .child(div().flex().items_center().gap(px(8.)).child(submit).child(cancel_btn));
            }
            ClaudeInlineFlow::SaveDraft | ClaudeInlineFlow::SaveDetected => {
                let is_draft = flow == ClaudeInlineFlow::SaveDraft;
                let repairing = is_draft && state.reauth_id.is_some();
                let email = if is_draft {
                    state.draft.as_ref().map(|a| a.email.clone())
                } else {
                    state.detected.as_ref().map(|a| a.email.clone())
                };
                let save = self.inline_button(
                    "inline-claude-save-account".into(),
                    if repairing {
                        locale.text("保存新登录", "Save renewed sign-in")
                    } else {
                        locale.text("保存账户", "Save account")
                    },
                    true,
                    false,
                    busy,
                    move |this, _, cx| {
                        let name = this
                            .inline_accounts
                            .claude_input
                            .as_ref()
                            .map(|i| i.read(cx).text.clone())
                            .unwrap_or_default();
                        let action = if is_draft {
                            ClaudeAccountCommand::SaveDraft { name }
                        } else {
                            ClaudeAccountCommand::SaveDetected { name }
                        };
                        cx.emit(SettingsShellEvent::ClaudeAccountAction(action));
                    },
                    cx,
                );
                box_div = box_div
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight(650.))
                            .text_color(rgba(palette.workspace.text))
                            .child(if repairing {
                                locale.text("保存新的授权凭证", "Save renewed sign-in")
                            } else {
                                locale.text("为该账户起个备注名", "Name this account")
                            }),
                    )
                    .children(email.map(|email| {
                        div()
                            .text_size(px(11.))
                            .text_color(rgba(palette.workspace.muted))
                            .child(email)
                    }))
                    .children((!repairing).then_some(input_box).flatten())
                    .child(div().flex().items_center().gap(px(8.)).child(save).child(cancel_btn));
            }
            ClaudeInlineFlow::Rename { id } => {
                let save = self.inline_button(
                    "inline-claude-save-rename".into(),
                    locale.text("保存名称", "Save name"),
                    true,
                    false,
                    busy,
                    move |this, _, cx| {
                        let name = this
                            .inline_accounts
                            .claude_input
                            .as_ref()
                            .map(|i| i.read(cx).text.clone())
                            .unwrap_or_default();
                        cx.emit(SettingsShellEvent::ClaudeAccountAction(
                            ClaudeAccountCommand::Rename {
                                id: id.clone(),
                                name,
                            },
                        ));
                    },
                    cx,
                );
                box_div = box_div
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight(650.))
                            .text_color(rgba(palette.workspace.text))
                            .child(locale.text("重命名账户", "Rename account")),
                    )
                    .children(input_box)
                    .child(div().flex().items_center().gap(px(8.)).child(save).child(cancel_btn));
            }
            ClaudeInlineFlow::ConfirmSwitch { id, name, remember } => {
                let toggle_remember = self.inline_button(
                    "inline-claude-remember-scope".into(),
                    format!(
                        "{} {}",
                        if remember { "☑" } else { "☐" },
                        locale.text("已了解影响范围，下次直接切换", "Remember and switch directly next time")
                    ),
                    false,
                    false,
                    false,
                    move |this, _, cx| {
                        if let Some(ClaudeInlineFlow::ConfirmSwitch { remember, .. }) =
                            &mut this.inline_accounts.claude_flow
                        {
                            *remember = !*remember;
                            cx.notify();
                        }
                    },
                    cx,
                );
                let confirm = self.inline_button(
                    "inline-claude-confirm-switch".into(),
                    locale.text("立即切换", "Switch now"),
                    true,
                    false,
                    busy,
                    move |_, _, cx| {
                        cx.emit(SettingsShellEvent::ClaudeAccountAction(
                            ClaudeAccountCommand::Switch {
                                id: id.clone(),
                                remember_scope: remember,
                            },
                        ));
                    },
                    cx,
                );
                box_div = box_div
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight(650.))
                            .text_color(rgba(palette.workspace.text))
                            .child(format!("{}「{name}」", locale.text("切换到", "Switch to "))),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgba(palette.workspace.muted))
                            .child(locale.text(
                                "会切换本机默认 Claude 登录（共享本机登录的外部终端/编辑器也会跟着切）；现有运行中的会话通常约 30 秒内切过去。",
                                "Changes the device-default Claude sign-in (including external terminals/editors sharing it). Running sessions usually pick it up within ~30s.",
                            )),
                    )
                    .child(toggle_remember)
                    .child(div().flex().items_center().gap(px(8.)).child(confirm).child(cancel_btn));
            }
            ClaudeInlineFlow::ConfirmRemove { id, name } => {
                let confirm = self.inline_button(
                    "inline-claude-confirm-remove".into(),
                    locale.text("确认移除", "Remove account"),
                    false,
                    true,
                    busy,
                    move |_, _, cx| {
                        cx.emit(SettingsShellEvent::ClaudeAccountAction(
                            ClaudeAccountCommand::Remove { id: id.clone() },
                        ));
                    },
                    cx,
                );
                box_div = box_div
                    .border_color(rgba(colors.error_line))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight(650.))
                            .text_color(rgba(colors.error_text))
                            .child(format!("{}「{name}」？", locale.text("移除账户", "Remove account "))),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgba(palette.workspace.muted))
                            .child(locale.text(
                                "会删除码头里保存的该账户登录副本，下次使用需重新登录。",
                                "Deletes the saved sign-in copy in Matou. You will need to sign in again later.",
                            )),
                    )
                    .child(div().flex().items_center().gap(px(8.)).child(confirm).child(cancel_btn));
            }
            ClaudeInlineFlow::Renewed { id, name, current } => {
                let apply = self.inline_button(
                    "inline-claude-apply-renewed".into(),
                    if current {
                        locale.text("应用到本机默认登录", "Apply to device default")
                    } else {
                        locale.text("切换到此号", "Switch to this")
                    },
                    true,
                    false,
                    busy,
                    move |_, _, cx| {
                        let action = if current {
                            ClaudeAccountCommand::Reauth { id: id.clone() }
                        } else {
                            ClaudeAccountCommand::Switch {
                                id: id.clone(),
                                remember_scope: true,
                            }
                        };
                        cx.emit(SettingsShellEvent::ClaudeAccountAction(action));
                    },
                    cx,
                );
                box_div = box_div
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight(650.))
                            .text_color(rgba(palette.workspace.text))
                            .child(format!("{} · {name}", locale.text("新登录已保存", "Renewed sign-in saved"))),
                    )
                    .child(div().flex().items_center().gap(px(8.)).child(apply).child(cancel_btn));
            }
        }
        box_div
    }

    fn render_subscription_inline_tray(
        &mut self,
        provider: &Value,
        cx: &mut Context<Self>,
    ) -> Div {
        let palette = self.skin.palette;
        let dark = self.skin.settings_is_dark();
        let colors = EditorColors::new(&self.skin);
        let locale = self.locale;
        let provider_id = provider["id"].as_str().unwrap_or_default().to_owned();
        let kind = provider["subscription"]["provider"]
            .as_str()
            .unwrap_or("codex")
            .to_owned();
        let busy = self.busy() || self.providers.subscription_account_busy(&provider_id);
        let connected = self.subscription_connected();

        // Merge public snapshot accounts with live runtime account details (quotas + fresh status).
        let live_details = self.providers.subscription_details(&provider_id).cloned();
        let entries: Vec<Value> = if let Some(arr) = live_details
            .as_ref()
            .and_then(|d| d["accounts"].as_array())
            .filter(|a| !a.is_empty())
        {
            arr.clone()
        } else if let Some(arr) = provider["subscription"]["accounts"]
            .as_array()
            .filter(|a| !a.is_empty())
        {
            arr.iter()
                .map(|item| {
                    let active = item["active"] == true;
                    let quota = if active {
                        live_details
                            .as_ref()
                            .map(|d| d["quota"].clone())
                            .unwrap_or_else(|| json!([]))
                    } else {
                        json!([])
                    };
                    json!({
                        "id": item["id"],
                        "active": active,
                        "account": {
                            "email": item["email"],
                            "plan": item["plan"],
                            "status": item["status"],
                            "reason": item["reason"],
                        },
                        "quota": quota,
                    })
                })
                .collect()
        } else {
            vec![json!({
                "id": "default",
                "active": true,
                "account": provider["subscription"]["account"],
                "quota": live_details
                    .as_ref()
                    .map(|d| d["quota"].clone())
                    .unwrap_or_else(|| json!([])),
            })]
        };

        let refresh_id = provider_id.clone();
        let refresh_btn = self.inline_button(
            format!("inline-sub-refresh-{provider_id}"),
            if self.providers.subscription_account_busy(&provider_id) {
                locale.text("处理中…", "Working…")
            } else {
                locale.text("刷新额度", "Refresh usage")
            },
            false,
            false,
            busy || !connected,
            move |this, _, cx| {
                this.providers
                    .refresh_subscription_accounts(&refresh_id, this.locale);
                cx.notify();
            },
            cx,
        );

        let add_provider = provider.clone();
        let add_btn = self.inline_button(
            format!("inline-sub-add-{provider_id}"),
            locale.text("＋ 添加账号", "+ Add account"),
            true,
            false,
            busy || !connected,
            move |this, window, cx| {
                let opener = this.new_provider_focus.clone();
                this.open_subscription_add_account(add_provider.clone(), opener, window, cx);
            },
            cx,
        );

        let subtitle = if kind == "antigravity" {
            locale.text(
                "已接入的 Antigravity 账号池 · 切换后引用此通道的档位自动生效（反代反重力可能导致封号需谨慎）",
                "Antigravity account pool · Bound tiers follow automatically (reverse-proxying may risk a ban)",
            )
        } else {
            locale.text(
                "已接入的 ChatGPT 账号池 · 切换后下方引用此通道的模型档位自动生效",
                "ChatGPT account pool · Model tiers bound to this provider switch automatically",
            )
        };

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(11.))
                    .text_color(rgba(if kind == "antigravity" {
                        colors.error_text
                    } else {
                        palette.workspace.muted
                    }))
                    .whitespace_normal()
                    .child(subtitle),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(refresh_btn)
                    .child(add_btn),
            );

        let mut tray = self.tray_shell().child(header);

        if let Some((pid, aid, label, fallback)) = self.inline_accounts.pending_sub_remove.clone()
            && pid == provider_id
        {
            let confirm_pid = pid.clone();
            let confirm_aid = aid.clone();
            let confirm = self.inline_button(
                format!("inline-sub-remove-confirm-{pid}-{aid}"),
                locale.text("确认移除", "Confirm remove"),
                false,
                true,
                busy,
                move |this, _, cx| {
                    this.inline_accounts.pending_sub_remove = None;
                    this.providers
                        .remove_subscription_account(&confirm_pid, &confirm_aid, this.locale);
                    cx.notify();
                },
                cx,
            );
            let cancel = self.inline_button(
                format!("inline-sub-remove-cancel-{pid}-{aid}"),
                locale.text("取消", "Cancel"),
                false,
                false,
                false,
                |this, _, cx| {
                    this.inline_accounts.pending_sub_remove = None;
                    cx.notify();
                },
                cx,
            );
            let desc = if let Some(next_label) = fallback {
                match locale {
                    InterfaceLocale::Chinese => format!(
                        "「{label}」当前正在使用中，移除后将自动切换到备用账号「{next_label}」。"
                    ),
                    InterfaceLocale::English => format!(
                        "\"{label}\" is currently active. Removing it will automatically switch to \"{next_label}\"."
                    ),
                }
            } else {
                match locale {
                    InterfaceLocale::Chinese => {
                        format!("确认从账号池移除「{label}」？不影响当前正在使用的账号。")
                    }
                    InterfaceLocale::English => {
                        format!("Remove \"{label}\" from this provider pool? The active account is unaffected.")
                    }
                }
            };
            tray = tray.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .p(px(11.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgba(colors.error_line))
                    .bg(rgba(colors.error_bg))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(rgba(colors.error_text))
                            .whitespace_normal()
                            .child(desc),
                    )
                    .child(div().flex().items_center().gap(px(8.)).child(confirm).child(cancel)),
            );
        }

        let total = entries.len();
        for (index, entry) in entries.iter().enumerate() {
            let account_id = entry["id"].as_str().unwrap_or("default").to_owned();
            let active = entry["active"] == true;
            let acct = &entry["account"];
            let email = acct["email"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if kind == "antigravity" {
                        "Google 账号"
                    } else {
                        "ChatGPT 账号"
                    }
                })
                .to_owned();
            let plan = acct["plan"].as_str().unwrap_or_default().to_owned();
            let status = acct["status"].as_str().unwrap_or("ready");
            let needs_relogin = matches!(status, "needs-sign-in" | "account-unavailable");
            let quotas = entry["quota"].as_array().cloned().unwrap_or_default();
            let quota_exhausted = !needs_relogin
                && quotas
                    .iter()
                    .any(|w| w["usedPercent"].as_f64().is_some_and(|u| u >= 99.5));

            let card_bg = if active {
                if self.skin.is_custom {
                    self.skin.popover_card_active_bg()
                } else if dark {
                    0x293549ff
                } else {
                    0xf4f8feff
                }
            } else {
                palette.workspace.panel
            };
            let card_border = if active {
                if self.skin.is_custom {
                    self.skin.popover_card_active_border()
                } else {
                    palette.workspace.accent
                }
            } else {
                palette.workspace.line
            };

            let mut title_row = div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight(650.))
                        .text_color(rgba(palette.workspace.text))
                        .child(email.clone()),
                );
            if !plan.is_empty() {
                title_row = title_row.child(context_window_badge_view(plan, &self.skin));
            }
            if active {
                title_row = title_row.child(
                    div()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded_full()
                        .text_size(px(10.))
                        .line_height(px(12.))
                        .bg(rgba(if self.skin.is_custom {
                            self.skin.settings_ext.badge_cool_bg
                        } else if dark {
                            0x35b87925
                        } else {
                            0x22965a1f
                        }))
                        .text_color(rgba(if self.skin.is_custom {
                            self.skin.settings_ext.badge_cool_text
                        } else if dark {
                            0x8ce3b3ff
                        } else {
                            0x16794bff
                        }))
                        .child(locale.text("当前使用", "Active")),
                );
            }
            if needs_relogin {
                title_row = title_row.child(
                    div()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded_full()
                        .text_size(px(10.))
                        .line_height(px(12.))
                        .bg(rgba(colors.error_bg))
                        .text_color(rgba(colors.error_text))
                        .child(if status == "account-unavailable" {
                            locale.text("账号不可用", "Unavailable")
                        } else {
                            locale.text("需要重新登录", "Sign-in required")
                        }),
                );
            } else if quota_exhausted {
                title_row = title_row.child(
                    div()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded_full()
                        .text_size(px(10.))
                        .line_height(px(12.))
                        .bg(rgba(colors.error_bg))
                        .text_color(rgba(colors.error_text))
                        .child(locale.text("额度已满", "Quota full")),
                );
            }

            let mut actions = div().flex().items_center().flex_none().gap(px(6.));
            if needs_relogin {
                let relogin_provider = provider.clone();
                actions = actions.child(self.inline_button(
                    format!("inline-sub-relogin-{provider_id}-{index}"),
                    locale.text("重新登录", "Sign in again"),
                    true,
                    false,
                    busy || !connected,
                    move |this, window, cx| {
                        let opener = this.new_provider_focus.clone();
                        this.open_subscription_relogin(relogin_provider.clone(), opener, window, cx);
                    },
                    cx,
                ));
            } else if !active {
                let switch_pid = provider_id.clone();
                let switch_aid = account_id.clone();
                actions = actions.child(self.inline_button(
                    format!("inline-sub-switch-{provider_id}-{index}"),
                    locale.text("切换到此号", "Switch to this"),
                    true,
                    false,
                    busy || !connected,
                    move |this, _, cx| {
                        this.inline_accounts.pending_sub_remove = None;
                        this.providers
                            .switch_subscription_account(&switch_pid, &switch_aid, this.locale);
                        cx.notify();
                    },
                    cx,
                ));
            }

            let fallback_label = if active && total > 1 {
                entries
                    .iter()
                    .find(|other| {
                        other["id"].as_str() != Some(account_id.as_str())
                            && other["account"]["status"].as_str() != Some("needs-sign-in")
                    })
                    .or_else(|| {
                        entries
                            .iter()
                            .find(|other| other["id"].as_str() != Some(account_id.as_str()))
                    })
                    .and_then(|other| other["account"]["email"].as_str())
                    .map(str::to_owned)
                    .or_else(|| Some(locale.text("备用账号", "backup account").to_owned()))
            } else {
                None
            };
            let rm_pid = provider_id.clone();
            let rm_aid = account_id.clone();
            let rm_label = email.clone();
            actions = actions.child(self.inline_button(
                format!("inline-sub-remove-{provider_id}-{index}"),
                locale.text("移除", "Remove"),
                false,
                true,
                busy || total <= 1,
                move |this, _, cx| {
                    this.inline_accounts.pending_sub_remove = Some((
                        rm_pid.clone(),
                        rm_aid.clone(),
                        rm_label.clone(),
                        fallback_label.clone(),
                    ));
                    cx.notify();
                },
                cx,
            ));

            let mut card = div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .px(px(12.))
                .py(px(10.))
                .rounded(px(8.))
                .border_1()
                .border_color(rgba(card_border))
                .bg(rgba(card_bg))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .gap(px(8.))
                        .child(div().flex_1().min_w_0().child(title_row))
                        .child(actions),
                );

            if !needs_relogin && !quotas.is_empty() {
                let mut bars = div().flex().items_center().flex_wrap().gap(px(14.));
                for window in &quotas {
                    let Some(used) = window["usedPercent"].as_f64().filter(|u| u.is_finite())
                    else {
                        continue;
                    };
                    let wlabel = match window["name"].as_str().unwrap_or_default() {
                        "five_hour" => locale.text("5 小时", "5h"),
                        "weekly" => locale.text("每周", "Weekly"),
                        "agy_gemini_five_hour" => "Gemini 5h",
                        "agy_gemini_weekly" => locale.text("Gemini 周", "Gemini wk"),
                        "agy_third_party_five_hour" => "Claude 5h",
                        "agy_third_party_weekly" => locale.text("Claude 周", "Claude wk"),
                        "agy_gemini_argon_weekly" => "Gemini Argon",
                        other => other,
                    };
                    bars = bars.child(render_quota_bar(wlabel, used, &self.skin, dark, locale));
                }
                card = card.child(bars);
            }

            if total <= 1 {
                card = card.child(
                    div()
                        .text_size(px(10.))
                        .text_color(rgba(palette.workspace.muted))
                        .child(locale.text(
                            "如需删除整条通道，请点右侧「编辑 → 删除」（会检查模型分配引用）",
                            "To remove the whole channel, use Edit → Delete (checks model assignments)",
                        )),
                );
            }

            tray = tray.child(card);
        }

        tray
    }

    fn render_codex_inline_tray(&mut self, cx: &mut Context<Self>) -> Div {
        let palette = self.skin.palette;
        let dark = self.skin.settings_is_dark();
        let colors = EditorColors::new(&self.skin);
        let locale = self.locale;
        let state = self.inline_accounts.codex_state.clone();
        let busy = self.inline_accounts.codex_busy;
        let logging_in = state.login_in_progress;
        let flow = self.inline_accounts.codex_flow.clone();

        let refresh_btn = self.inline_button(
            "inline-codex-refresh".into(),
            if busy && !logging_in {
                locale.text("刷新中…", "Refreshing…")
            } else {
                locale.text("刷新", "Refresh")
            },
            false,
            false,
            busy || logging_in,
            |this, _, cx| {
                this.inline_accounts.codex_notice = None;
                cx.emit(SettingsShellEvent::CodexAccountAction(
                    CodexAccountCommand::Refresh,
                ));
            },
            cx,
        );
        let primary_btn = if logging_in {
            self.inline_button(
                "inline-codex-cancel-login".into(),
                locale.text("取消登录", "Cancel sign-in"),
                false,
                true,
                false,
                |this, _, cx| {
                    this.inline_accounts.codex_notice = None;
                    cx.emit(SettingsShellEvent::CodexAccountAction(
                        CodexAccountCommand::CancelLogin,
                    ));
                },
                cx,
            )
        } else {
            self.inline_button(
                "inline-codex-add".into(),
                locale.text("＋ 添加账号", "+ Add account"),
                true,
                false,
                busy || !state.cli_available,
                |this, _, cx| {
                    this.inline_accounts.codex_notice = None;
                    this.inline_accounts.codex_flow = None;
                    this.inline_accounts.codex_input = None;
                    cx.emit(SettingsShellEvent::CodexAccountAction(
                        CodexAccountCommand::AddLogin,
                    ));
                },
                cx,
            )
        };

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(8.))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgba(palette.workspace.muted))
                    .child(locale.text(
                        "本机 Codex 账号 · 切换后空闲会话无感切过去，不关卡片、不丢历史",
                        "Local Codex accounts · Idle sessions reconnect seamlessly without losing history",
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(refresh_btn)
                    .child(primary_btn),
            );

        let mut tray = self.tray_shell()
            .debug_selector(|| "inline-tray-codex".into())
            .child(header);

        if let Some(error) = state.error.as_deref() {
            tray = tray.child(
                div()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(rgba(colors.error_line))
                    .bg(rgba(colors.error_bg))
                    .text_size(px(11.))
                    .text_color(rgba(colors.error_text))
                    .child(native_account_error_text(locale, error)),
            );
        }

        if let Some(notice) = self.inline_accounts.codex_notice.clone() {
            tray = tray.child(
                div()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(7.))
                    .bg(rgba(if self.skin.is_custom {
                        self.skin.settings_ext.badge_cool_bg
                    } else if dark {
                        0x35b87925
                    } else {
                        0x22965a1f
                    }))
                    .text_size(px(11.))
                    .text_color(rgba(if self.skin.is_custom {
                        self.skin.settings_ext.badge_cool_text
                    } else if dark {
                        0x8ce3b3ff
                    } else {
                        0x16794bff
                    }))
                    .child(notice),
            );
        }

        if logging_in {
            tray = tray.child(
                div()
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgba(palette.workspace.accent))
                    .bg(rgba(palette.workspace.panel))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight(650.))
                            .text_color(rgba(palette.workspace.text))
                            .child(locale.text(
                                "正在浏览器中完成 ChatGPT 登录…",
                                "Completing ChatGPT sign-in in your browser…",
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgba(palette.workspace.muted))
                            .child(locale.text(
                                "登录成功后会自动保存为新号并切过去；如果中途取消或失败，原账号会自动恢复不受影响。",
                                "Once completed, the new account is saved and activated. Cancelling restores your previous account.",
                            )),
                    ),
            );
        }

        if let Some(active_flow) = flow {
            tray = tray.child(self.render_codex_inline_flow(active_flow, &state, busy, cx));
        }

        if state.accounts.is_empty() {
            tray = tray.child(
                div()
                    .py(px(12.))
                    .text_size(px(11.5))
                    .text_color(rgba(palette.workspace.muted))
                    .child(if !state.cli_available {
                        locale.text(
                            "本机未检测到 Codex CLI。安装后即可在此登录并管理多个 ChatGPT 账号。",
                            "Codex CLI not detected on this device.",
                        )
                    } else if busy {
                        locale.text("正在读取本机 Codex 账号…", "Reading local Codex accounts…")
                    } else {
                        locale.text(
                            "当前尚未登录 Codex。点右上角「＋ 添加账号」通过官方浏览器登录，支持保存多个号随时无感切换。",
                            "Not signed in to Codex yet. Click \"+ Add account\" to sign in and manage multiple accounts.",
                        )
                    }),
            );
            return tray;
        }

        for account in &state.accounts {
            let current = state.current_id.as_deref() == Some(account.id.as_str());
            let card_bg = if current {
                if self.skin.is_custom {
                    self.skin.popover_card_active_bg()
                } else if dark {
                    0x293549ff
                } else {
                    0xf4f8feff
                }
            } else {
                palette.workspace.panel
            };
            let card_border = if current {
                if self.skin.is_custom {
                    self.skin.popover_card_active_border()
                } else {
                    palette.workspace.accent
                }
            } else {
                palette.workspace.line
            };

            let mut badges = div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight(650.))
                        .text_color(rgba(palette.workspace.text))
                        .child(account.name.clone()),
                );
            if current {
                badges = badges.child(
                    div()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded_full()
                        .text_size(px(10.))
                        .line_height(px(12.))
                        .bg(rgba(if self.skin.is_custom {
                            self.skin.settings_ext.badge_cool_bg
                        } else if dark {
                            0x35b87925
                        } else {
                            0x22965a1f
                        }))
                        .text_color(rgba(if self.skin.is_custom {
                            self.skin.settings_ext.badge_cool_text
                        } else if dark {
                            0x8ce3b3ff
                        } else {
                            0x16794bff
                        }))
                        .child(locale.text("当前使用", "Active")),
                );
            }
            if let Some(plan) = account.plan.as_deref().filter(|p| !p.is_empty()) {
                badges = badges.child(
                    div()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded_full()
                        .text_size(px(10.))
                        .line_height(px(12.))
                        .bg(rgba(if self.skin.is_custom {
                            self.skin.settings_ext.card_muted_bg
                        } else if dark {
                            0xffffff14
                        } else {
                            0x0000000a
                        }))
                        .text_color(rgba(palette.workspace.muted))
                        .child(plan.to_owned()),
                );
            }
            if account.needs_login {
                badges = badges.child(
                    div()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded_full()
                        .text_size(px(10.))
                        .line_height(px(12.))
                        .bg(rgba(colors.error_bg))
                        .text_color(rgba(colors.error_text))
                        .child(locale.text("需重新登录", "Sign-in required")),
                );
            }

            let mut actions = div().flex().items_center().flex_wrap().gap(px(6.));
            if !current {
                let switch_id = account.id.clone();
                actions = actions.child(self.inline_button(
                    format!("inline-codex-switch-{}", account.id),
                    locale.text("切换到此号", "Switch to this"),
                    true,
                    false,
                    busy || logging_in,
                    move |this, _, cx| {
                        this.inline_accounts.codex_notice = None;
                        this.inline_accounts.codex_flow = None;
                        cx.emit(SettingsShellEvent::CodexAccountAction(
                            CodexAccountCommand::Switch {
                                id: switch_id.clone(),
                            },
                        ));
                    },
                    cx,
                ));
            }
            let rename_id = account.id.clone();
            let rename_name = account.name.clone();
            actions = actions.child(self.inline_button(
                format!("inline-codex-rename-{}", account.id),
                locale.text("重命名", "Rename"),
                false,
                false,
                busy || logging_in,
                move |this, _, cx| {
                    this.inline_accounts.codex_notice = None;
                    this.inline_accounts.codex_flow = Some(CodexInlineFlow::Rename {
                        id: rename_id.clone(),
                    });
                    this.inline_accounts.codex_input =
                        Some(this.make_inline_input(&rename_name, "", cx));
                    cx.notify();
                },
                cx,
            ));
            let rm_id = account.id.clone();
            let rm_name = account.name.clone();
            actions = actions.child(self.inline_button(
                format!("inline-codex-remove-{}", account.id),
                locale.text("移除", "Remove"),
                false,
                true,
                busy || logging_in,
                move |this, _, cx| {
                    this.inline_accounts.codex_notice = None;
                    this.inline_accounts.codex_flow = Some(CodexInlineFlow::ConfirmRemove {
                        id: rm_id.clone(),
                        name: rm_name.clone(),
                    });
                    this.inline_accounts.codex_input = None;
                    cx.notify();
                },
                cx,
            ));

            let card = div()
                .flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.))
                .px(px(12.))
                .py(px(10.))
                .rounded(px(8.))
                .border_1()
                .border_color(rgba(card_border))
                .bg(rgba(card_bg))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(badges)
                        .when(!account.email.is_empty(), |col| {
                            col.child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgba(palette.workspace.muted))
                                    .child(account.email.clone()),
                            )
                        }),
                )
                .child(actions);

            tray = tray.child(card);
        }

        tray
    }

    fn render_codex_inline_flow(
        &mut self,
        flow: CodexInlineFlow,
        state: &CodexAccountsState,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let palette = self.skin.palette;
        let locale = self.locale;
        let mut box_div = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(12.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgba(palette.workspace.accent))
            .bg(rgba(palette.workspace.panel));

        let input_box = self.inline_accounts.codex_input.clone().map(|input| {
            div()
                .rounded(px(6.))
                .border_1()
                .border_color(rgba(if self.skin.is_custom {
                    self.skin.settings_ext.input_border
                } else {
                    palette.workspace.line_strong
                }))
                .bg(rgba(palette.settings.input_background))
                .px(px(10.))
                .child(input)
        });

        let cancel_btn = self.inline_button(
            "inline-codex-flow-cancel".into(),
            locale.text("取消", "Cancel"),
            false,
            false,
            false,
            |this, _, cx| {
                this.inline_accounts.codex_flow = None;
                this.inline_accounts.codex_input = None;
                cx.notify();
            },
            cx,
        );

        match flow {
            CodexInlineFlow::Rename { id } => {
                let save_btn = self.inline_button(
                    "inline-codex-rename-save".into(),
                    locale.text("保存名称", "Save name"),
                    true,
                    false,
                    busy,
                    move |this, _, cx| {
                        let name = this
                            .inline_accounts
                            .codex_input
                            .as_ref()
                            .map(|i| i.read(cx).text.trim().to_owned())
                            .unwrap_or_default();
                        cx.emit(SettingsShellEvent::CodexAccountAction(
                            CodexAccountCommand::Rename {
                                id: id.clone(),
                                name,
                            },
                        ));
                    },
                    cx,
                );
                box_div = box_div
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight(650.))
                            .text_color(rgba(palette.workspace.text))
                            .child(locale.text("重命名 Codex 账号", "Rename Codex account")),
                    )
                    .children(input_box)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(6.))
                            .child(cancel_btn)
                            .child(save_btn),
                    );
            }
            CodexInlineFlow::ConfirmRemove { id, name } => {
                let is_current = state.current_id.as_deref() == Some(id.as_str());
                let has_fallback = is_current && state.accounts.len() > 1;
                let detail = if has_fallback {
                    locale.text(
                        "这是当前正在使用的号。移除后会自动切到另一个已保存账号，并无感重连空闲会话。",
                        "This is the active account. Removing it switches automatically to another saved account.",
                    )
                } else if is_current {
                    locale.text(
                        "移除后仅从码头快照列表删除，不会注销你本机 ~/.codex 中的登录态。",
                        "Removes the saved snapshot from Matou without signing out ~/.codex.",
                    )
                } else {
                    locale.text(
                        "移除后此账号的本地快照将被清理，随时可以通过「＋ 添加账号」重新登录。",
                        "Removes this saved snapshot. You can add it again later.",
                    )
                };
                let confirm_btn = self.inline_button(
                    "inline-codex-remove-confirm".into(),
                    locale.text("确认移除", "Remove"),
                    false,
                    true,
                    busy,
                    move |this, _, cx| {
                        this.inline_accounts.codex_flow = None;
                        cx.emit(SettingsShellEvent::CodexAccountAction(
                            CodexAccountCommand::Remove { id: id.clone() },
                        ));
                    },
                    cx,
                );
                box_div = box_div
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight(650.))
                            .text_color(rgba(palette.workspace.text))
                            .child(format!("{}「{name}」？", locale.text("移除", "Remove"))),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgba(palette.workspace.muted))
                            .child(detail),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(6.))
                            .child(cancel_btn)
                            .child(confirm_btn),
                    );
            }
        }
        box_div
    }

    fn render_agy_inline_tray(&mut self, cx: &mut Context<Self>) -> Div {
        let palette = self.skin.palette;
        let dark = self.skin.settings_is_dark();
        let colors = EditorColors::new(&self.skin);
        let locale = self.locale;
        let state = self.inline_accounts.agy_state.clone();
        let busy = self.inline_accounts.agy_busy;
        let logging_in = state.login_in_progress;

        let refresh_btn = self.inline_button(
            "inline-agy-refresh".into(),
            if state.quota_loading || (busy && !logging_in) {
                locale.text("刷新中…", "Refreshing…")
            } else {
                locale.text("刷新额度", "Refresh quota")
            },
            false,
            false,
            state.quota_loading || busy || logging_in || !state.cli_available,
            |this, _, cx| {
                this.inline_accounts.agy_notice = None;
                cx.emit(SettingsShellEvent::AgyAccountAction(
                    AgyAccountCommand::RefreshUsage,
                ));
            },
            cx,
        );
        let primary_btn = if logging_in {
            self.inline_button(
                "inline-agy-cancel-login".into(),
                locale.text("取消登录", "Cancel sign-in"),
                false,
                true,
                false,
                |this, _, cx| {
                    this.inline_accounts.agy_notice = None;
                    cx.emit(SettingsShellEvent::AgyAccountAction(
                        AgyAccountCommand::CancelLogin,
                    ));
                },
                cx,
            )
        } else {
            self.inline_button(
                "inline-agy-switch".into(),
                if state.signed_in {
                    locale.text("切换账号", "Switch account")
                } else {
                    locale.text("登录 Google", "Sign in with Google")
                },
                true,
                false,
                busy || !state.cli_available,
                |this, _, cx| {
                    this.inline_accounts.agy_notice = None;
                    cx.emit(SettingsShellEvent::AgyAccountAction(
                        AgyAccountCommand::SwitchAccount,
                    ));
                },
                cx,
            )
        };

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(8.))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgba(palette.workspace.muted))
                    .child(locale.text(
                        "Google 官方订阅（走官方 CLI 直连）· 切换后空闲会话无感切过去",
                        "Official Google subscription via agy CLI · Idle sessions reconnect seamlessly",
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(refresh_btn)
                    .child(primary_btn),
            );

        let mut tray = self.tray_shell()
            .debug_selector(|| "inline-tray-antigravity".into())
            .child(header);

        if let Some(error) = state.error.as_deref() {
            tray = tray.child(
                div()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(rgba(colors.error_line))
                    .bg(rgba(colors.error_bg))
                    .text_size(px(11.))
                    .text_color(rgba(colors.error_text))
                    .child(native_account_error_text(locale, error)),
            );
        }

        if let Some(notice) = self.inline_accounts.agy_notice.clone() {
            tray = tray.child(
                div()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(7.))
                    .bg(rgba(if self.skin.is_custom {
                        self.skin.settings_ext.badge_cool_bg
                    } else if dark {
                        0x35b87925
                    } else {
                        0x22965a1f
                    }))
                    .text_size(px(11.))
                    .text_color(rgba(if self.skin.is_custom {
                        self.skin.settings_ext.badge_cool_text
                    } else if dark {
                        0x8ce3b3ff
                    } else {
                        0x16794bff
                    }))
                    .child(notice),
            );
        }

        if logging_in {
            tray = tray.child(
                div()
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgba(palette.workspace.accent))
                    .bg(rgba(palette.workspace.panel))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight(650.))
                            .text_color(rgba(palette.workspace.text))
                            .child(locale.text(
                                "正在浏览器中完成 Google 官方授权…",
                                "Completing Google sign-in in your browser…",
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgba(palette.workspace.muted))
                            .child(locale.text(
                                "授权完成后会自动刷新账号与 4 项额度，并无感重连空闲的 Antigravity 会话。",
                                "Once completed, your account and 4 quota windows refresh and idle sessions reconnect.",
                            )),
                    ),
            );
        }

        if !state.cli_available {
            tray = tray.child(
                div()
                    .py(px(10.))
                    .text_size(px(11.5))
                    .text_color(rgba(palette.workspace.muted))
                    .child(locale.text(
                        "本机未检测到 Antigravity CLI（agy）。安装并登录后，此处会自动显示账号邮箱与 4 项实时额度。",
                        "Antigravity CLI (agy) not found. Install and sign in to see your account and live quotas.",
                    )),
            );
            return tray;
        }

        if !state.signed_in {
            tray = tray.child(
                div()
                    .py(px(10.))
                    .text_size(px(11.5))
                    .text_color(rgba(palette.workspace.muted))
                    .child(if busy {
                        locale.text("正在检测本机 Google 登录状态…", "Checking local Google sign-in…")
                    } else {
                        locale.text(
                            "当前尚未登录 Google 官方账号。点右上角「登录 Google」通过官方浏览器授权即可使用。",
                            "Not signed in to a Google account yet. Click \"Sign in with Google\" to authorize.",
                        )
                    }),
            );
            return tray;
        }

        let card_bg = if self.skin.is_custom {
            self.skin.popover_card_active_bg()
        } else if dark {
            0x293549ff
        } else {
            0xf4f8feff
        };
        let card_border = if self.skin.is_custom {
            self.skin.popover_card_active_border()
        } else {
            palette.workspace.accent
        };
        let email = state
            .email
            .clone()
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| locale.text("Google 官方账号", "Google account").to_owned());

        let title_row = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(6.))
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight(650.))
                    .text_color(rgba(palette.workspace.text))
                    .child(email),
            )
            .child(
                div()
                    .px(px(6.))
                    .py(px(2.))
                    .rounded_full()
                    .text_size(px(10.))
                    .line_height(px(12.))
                    .bg(rgba(if self.skin.is_custom {
                        self.skin.settings_ext.badge_cool_bg
                    } else if dark {
                        0x35b87925
                    } else {
                        0x22965a1f
                    }))
                    .text_color(rgba(if self.skin.is_custom {
                        self.skin.settings_ext.badge_cool_text
                    } else if dark {
                        0x8ce3b3ff
                    } else {
                        0x16794bff
                    }))
                    .child(locale.text("当前使用", "Active")),
            )
            .child(
                div()
                    .px(px(6.))
                    .py(px(2.))
                    .rounded_full()
                    .text_size(px(10.))
                    .line_height(px(12.))
                    .bg(rgba(if self.skin.is_custom {
                        self.skin.settings_ext.card_muted_bg
                    } else if dark {
                        0xffffff14
                    } else {
                        0x0000000a
                    }))
                    .text_color(rgba(palette.workspace.muted))
                    .child(locale.text("官方直连", "Official CLI")),
            );

        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .px(px(12.))
            .py(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgba(card_border))
            .bg(rgba(card_bg))
            .child(title_row);

        if !state.quota.is_empty() {
            let mut bars = div().flex().items_center().flex_wrap().gap(px(14.));
            for bucket in &state.quota {
                if !bucket.used_percent.is_finite() {
                    continue;
                }
                let label = agy_bucket_short_label(&bucket.id, &bucket.label, locale);
                bars = bars.child(render_quota_bar(
                    &label,
                    bucket.used_percent,
                    &self.skin,
                    dark,
                    locale,
                ));
            }
            card = card.child(bars);
        } else if state.quota_loading {
            card = card.child(
                div()
                    .text_size(px(10.5))
                    .text_color(rgba(palette.workspace.muted))
                    .child(locale.text(
                        "正在从官方 CLI 获取 Gemini / Claude 实时额度…",
                        "Fetching live Gemini / Claude quotas from official CLI…",
                    )),
            );
        } else {
            card = card.child(
                div()
                    .text_size(px(10.5))
                    .text_color(rgba(palette.workspace.muted))
                    .child(locale.text(
                        "点右上角「刷新额度」查看 Gemini 与 Claude 的 5 小时 / 每周额度。",
                        "Click \"Refresh quota\" to view 5h and weekly quotas.",
                    )),
            );
        }

        card = card.child(
            div()
                .text_size(px(10.))
                .text_color(rgba(palette.workspace.muted))
                .child(locale.text(
                    "Antigravity 官方 CLI 仅保留单号系统登录态；切换 Google 账号后，空闲会话会自动无感重连，但不同 Google 账号的云端历史由官方隔离。",
                    "Antigravity CLI stores one active Google sign-in. Idle sessions reconnect after switching; cloud history is isolated per Google account.",
                )),
        );

        tray.child(card)
    }

    fn render_dsh_inline_tray(&mut self, cx: &mut Context<Self>) -> Div {
        let palette = self.skin.palette;
        let dark = self.skin.settings_is_dark();
        let colors = EditorColors::new(&self.skin);
        let locale = self.locale;
        let busy = self.agents.dsh_busy;
        let profiles = self.agents.dsh_profiles.clone();
        let selected = self.agents.dsh_selected.clone();

        let refresh_btn = self.inline_button(
            "inline-dsh-refresh".into(),
            if busy {
                locale.text("刷新中…", "Refreshing…")
            } else {
                locale.text("刷新配置", "Refresh profiles")
            },
            false,
            false,
            busy,
            |this, _, cx| {
                this.dsh_profiles(None, cx);
            },
            cx,
        );

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(8.))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgba(palette.workspace.muted))
                    .child(locale.text(
                        "选择新会话使用的 DSH 原生配置 · 已有会话沿用原配置，不修改 DSH 原文件",
                        "Choose the DSH profile for new sessions · Existing sessions keep theirs and DSH files stay untouched",
                    )),
            )
            .child(refresh_btn);

        let mut tray = self.tray_shell()
            .debug_selector(|| "inline-tray-dsh".into())
            .child(header);

        if let Some(error) = self.agents.dsh_error {
            tray = tray.child(
                div()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(rgba(colors.error_line))
                    .bg(rgba(colors.error_bg))
                    .text_size(px(11.))
                    .text_color(rgba(colors.error_text))
                    .child(error),
            );
        }

        if busy && profiles.is_empty() {
            return tray.child(
                div()
                    .py(px(10.))
                    .text_size(px(11.5))
                    .text_color(rgba(palette.workspace.muted))
                    .child(locale.text("正在读取本机 DSH 配置…", "Reading local DSH profiles…")),
            );
        }

        if profiles.is_empty() {
            return tray.child(
                div()
                    .py(px(10.))
                    .text_size(px(11.5))
                    .text_color(rgba(palette.workspace.muted))
                    .child(locale.text(
                        "未找到本机 DSH 配置。请先在 DSH 终端中完成初始化配置后再刷新。",
                        "No local DSH profiles found. Initialize DSH first and refresh.",
                    )),
            );
        }

        if let Some(current_name) = selected.as_ref()
            && !profiles.contains(current_name)
        {
            tray = tray.child(
                div()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(rgba(colors.error_line))
                    .bg(rgba(colors.error_bg))
                    .text_size(px(11.))
                    .text_color(rgba(colors.error_text))
                    .child(format!(
                        "{} · {current_name}",
                        locale.text("当前选中的配置不可用", "Selected profile unavailable")
                    )),
            );
        }

        for (index, name) in profiles.into_iter().enumerate() {
            let active = selected.as_deref() == Some(name.as_str());
            let card_bg = if active {
                if self.skin.is_custom {
                    self.skin.popover_card_active_bg()
                } else if dark {
                    0x293549ff
                } else {
                    0xf4f8feff
                }
            } else {
                palette.workspace.panel
            };
            let card_border = if active {
                if self.skin.is_custom {
                    self.skin.popover_card_active_border()
                } else {
                    palette.workspace.accent
                }
            } else {
                palette.workspace.line
            };
            let mut title = div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight(650.))
                        .text_color(rgba(palette.workspace.text))
                        .child(name.clone()),
                );
            if active {
                title = title.child(
                    div()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded_full()
                        .text_size(px(10.))
                        .line_height(px(12.))
                        .bg(rgba(if self.skin.is_custom {
                            self.skin.settings_ext.badge_cool_bg
                        } else if dark {
                            0x35b87925
                        } else {
                            0x22965a1f
                        }))
                        .text_color(rgba(if self.skin.is_custom {
                            self.skin.settings_ext.badge_cool_text
                        } else if dark {
                            0x8ce3b3ff
                        } else {
                            0x16794bff
                        }))
                        .child(locale.text("当前使用", "Active")),
                );
            }
            let choose_name = name.clone();
            let action = (!active).then(|| {
                self.inline_button(
                    format!("inline-dsh-profile-{index}"),
                    locale.text("使用此配置", "Use profile"),
                    true,
                    false,
                    busy,
                    move |this, _, cx| {
                        this.dsh_profiles(Some(choose_name.clone()), cx);
                    },
                    cx,
                )
            });
            tray = tray.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgba(card_border))
                    .bg(rgba(card_bg))
                    .child(title)
                    .children(action),
            );
        }

        tray
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use matou_native_runtime::claude_accounts::{AccountUsage, UsageWindow};

    fn make_claude_account(
        id: &str,
        needs_login: bool,
        five_hour_used: Option<f64>,
    ) -> ClaudeAccount {
        ClaudeAccount {
            id: id.into(),
            name: id.into(),
            email: format!("{id}@example.com"),
            needs_login,
            usage: five_hour_used.map(|used| AccountUsage {
                checked_at: 0,
                stale: false,
                five_hour: Some(UsageWindow {
                    used,
                    resets_at: None,
                }),
                weekly: Some(UsageWindow {
                    used: 20.0,
                    resets_at: None,
                }),
            }),
        }
    }

    #[::core::prelude::v1::test]
    fn claude_alert_triggers_only_for_active_expired_or_exhausted_account() {
        let mut state = ClaudeAccountsState {
            current_id: Some("a".into()),
            accounts: vec![
                make_claude_account("a", false, Some(26.0)),
                make_claude_account("b", true, None),
            ],
            ..Default::default()
        };
        // Inactive expired account should NOT light up the red dot.
        assert!(!claude_state_has_alert(&state));

        // Active expired account MUST light up the red dot.
        state.current_id = Some("b".into());
        assert!(claude_state_has_alert(&state));

        // Active exhausted account (100% used) MUST light up the red dot.
        state.accounts[0] = make_claude_account("a", false, Some(100.0));
        state.current_id = Some("a".into());
        assert!(claude_state_has_alert(&state));
    }

    #[::core::prelude::v1::test]
    fn provider_settings_dispatches_multi_account_switch_remove_and_refresh() {
        let (commands, drain) = RuntimeCommands::recording_for_test();
        commands.set_test_connection(1, ConnectionPhase::Ready);
        let mut settings = ProviderSettings::new(commands);
        settings.open_subscription_settings();
        let _open = drain();

        settings.switch_subscription_account("sub-1", "acct-2", InterfaceLocale::Chinese);
        assert!(matches!(
            drain().pop(),
            Some(Command::SwitchSubscriptionAccount {
                provider_id,
                account_id,
                ..
            }) if provider_id == "sub-1" && account_id == "acct-2"
        ));

        // Clear busy by receiving a SubscriptionSettings reply.
        let mut settings2 = {
            let (commands, drain) = RuntimeCommands::recording_for_test();
            commands.set_test_connection(1, ConnectionPhase::Ready);
            let mut s = ProviderSettings::new(commands);
            s.open_subscription_settings();
            let _ = drain();
            s.remove_subscription_account("sub-1", "acct-2", InterfaceLocale::Chinese);
            assert!(matches!(
                drain().pop(),
                Some(Command::RemoveSubscriptionAccount {
                    provider_id,
                    account_id,
                    ..
                }) if provider_id == "sub-1" && account_id == "acct-2"
            ));
            s
        };
        assert!(settings2.subscription_account_busy("sub-1"));
        settings2.close_subscription_settings();
        assert!(!settings2.subscription_account_busy("sub-1"));
    }

    #[::core::prelude::v1::test]
    fn settings_shell_expands_inline_accounts_and_shows_nav_alert_dot() {
        let mut app = gpui::TestAppContext::single();
        let (commands, _) = RuntimeCommands::recording_for_test();
        commands.set_test_connection(1, ConnectionPhase::Ready);
        let handle = app.add_window(|window, cx| SettingsShell::new(commands, window, cx));
        let mut visual = gpui::VisualTestContext::from_window(handle.into(), &app);
        visual.simulate_resize(gpui::size(gpui::px(1100.), gpui::px(760.)));
        handle
            .update(&mut app, |shell, _, cx| {
                shell.providers = ProviderSettings::with_test_providers(
                    vec![
                        json!({
                            "id": "anthropic-official",
                            "cli": "claude-code",
                            "name": "Anthropic 官方",
                            "endpoint": "https://api.anthropic.com",
                            "model": "CLI 默认",
                            "builtIn": true
                        }),
                        json!({
                            "id": "sub-chatgpt",
                            "cli": "claude-code",
                            "kind": "subscription",
                            "name": "ChatGPT",
                            "endpoint": "",
                            "model": "gpt-6.1-sol",
                            "subscription": {
                                "provider": "codex",
                                "account": {
                                    "status": "ready",
                                    "email": "a@example.com",
                                    "plan": "Pro 500"
                                },
                                "accounts": [
                                    {
                                        "id": "acct-1",
                                        "active": true,
                                        "email": "a@example.com",
                                        "plan": "Pro 500",
                                        "status": "ready"
                                    },
                                    {
                                        "id": "acct-2",
                                        "active": false,
                                        "email": "b@example.com",
                                        "plan": "Plus",
                                        "status": "ready"
                                    }
                                ],
                                "modelMetadata": [
                                    { "id": "gpt-6.1-sol", "displayName": "GPT-6.1 Sol" }
                                ]
                            }
                        }),
                    ],
                    "anthropic-official",
                );
                shell.sync_claude_accounts_state(
                    ClaudeAccountsState {
                        current_id: Some("001".into()),
                        accounts: vec![
                            make_claude_account("001", true, None),
                            make_claude_account("002", false, Some(25.0)),
                        ],
                        ..Default::default()
                    },
                    false,
                    cx,
                );
                shell.inline_accounts.expanded = Some("anthropic-official".into());
                cx.notify();
            })
            .unwrap();
        visual.update(|w, cx| w.draw(cx).clear());
        assert!(
            visual.debug_bounds("settings-nav-agent-alert-dot").is_some(),
            "Settings nav Agent item must render alert dot when active Claude account needs sign-in"
        );
        assert!(
            visual
                .debug_bounds("provider-accounts-toggle-anthropic-official")
                .is_some(),
            "Anthropic official row must render inline account dropdown button"
        );
        assert!(
            visual
                .debug_bounds("provider-accounts-toggle-sub-chatgpt")
                .is_some(),
            "ChatGPT subscription row must render inline account dropdown button"
        );
    }

    #[::core::prelude::v1::test]
    fn codex_and_agy_alerts_and_summaries_reflect_native_account_state() {
        use matou_native_runtime::native_accounts::AgyQuotaBucket;

        let mut codex = CodexAccountsState {
            cli_available: true,
            signed_in: true,
            current_id: Some("c1".into()),
            accounts: vec![CodexAccount {
                id: "c1".into(),
                name: "icesword689".into(),
                email: "icesword689@gmail.com".into(),
                plan: Some("Pro 500".into()),
                account_id: Some("acct-1".into()),
                needs_login: false,
            }],
            ..Default::default()
        };
        assert!(!codex_state_has_alert(&codex));
        assert_eq!(
            format_codex_account_identity(&codex.accounts[0]),
            "icesword689@gmail.com · Pro 500"
        );
        codex.accounts[0].name = "工作号".into();
        assert_eq!(
            format_codex_account_identity(&codex.accounts[0]),
            "工作号 · icesword689@gmail.com · Pro 500"
        );
        codex.accounts[0].needs_login = true;
        assert!(codex_state_has_alert(&codex));

        let mut agy = AgyAccountState {
            cli_available: true,
            signed_in: true,
            email: Some("icesword986@gmail.com".into()),
            quota: vec![
                AgyQuotaBucket {
                    id: "gemini-5h".into(),
                    label: "Gemini 5h".into(),
                    used_percent: 20.0,
                    resets_at: None,
                },
                AgyQuotaBucket {
                    id: "3p-5h".into(),
                    label: "Claude 5h".into(),
                    used_percent: 100.0,
                    resets_at: None,
                },
            ],
            ..Default::default()
        };
        assert!(agy_state_has_alert(&agy));
        agy.quota[1].used_percent = 40.0;
        assert!(!agy_state_has_alert(&agy));
    }

    #[::core::prelude::v1::test]
    fn settings_shell_renders_inline_trays_for_codex_and_antigravity_official_rows() {
        use matou_native_runtime::native_accounts::AgyQuotaBucket;

        let mut app = gpui::TestAppContext::single();
        let (commands, _) = RuntimeCommands::recording_for_test();
        commands.set_test_connection(1, ConnectionPhase::Ready);
        let handle = app.add_window(|window, cx| SettingsShell::new(commands, window, cx));
        let mut visual = gpui::VisualTestContext::from_window(handle.into(), &app);
        visual.simulate_resize(gpui::size(gpui::px(1100.), gpui::px(820.)));

        handle
            .update(&mut app, |shell, _, cx| {
                shell.sync_codex_accounts_state(
                    CodexAccountsState {
                        cli_available: true,
                        signed_in: true,
                        current_id: Some("c1".into()),
                        accounts: vec![
                            CodexAccount {
                                id: "c1".into(),
                                name: "主号".into(),
                                email: "a@example.com".into(),
                                plan: Some("Pro 500".into()),
                                account_id: Some("acc-1".into()),
                                needs_login: false,
                            },
                            CodexAccount {
                                id: "c2".into(),
                                name: "备号".into(),
                                email: "b@example.com".into(),
                                plan: Some("Plus".into()),
                                account_id: Some("acc-2".into()),
                                needs_login: false,
                            },
                        ],
                        ..Default::default()
                    },
                    false,
                    cx,
                );
                shell.sync_agy_account_state(
                    AgyAccountState {
                        cli_available: true,
                        signed_in: true,
                        email: Some("google@example.com".into()),
                        quota: vec![
                            AgyQuotaBucket {
                                id: "gemini-5h".into(),
                                label: "Gemini 5h".into(),
                                used_percent: 10.0,
                                resets_at: None,
                            },
                            AgyQuotaBucket {
                                id: "gemini-weekly".into(),
                                label: "Gemini 每周".into(),
                                used_percent: 25.0,
                                resets_at: None,
                            },
                        ],
                        ..Default::default()
                    },
                    false,
                    cx,
                );
                // Switch to Antigravity tab and expand official tray.
                shell.agents.tab = 1;
                shell.inline_accounts.expanded = Some("antigravity".into());
                cx.notify();
            })
            .unwrap();
        visual.update(|w, cx| w.draw(cx).clear());
        assert!(
            visual
                .debug_bounds("provider-accounts-toggle-antigravity")
                .is_some()
        );
        assert!(visual.debug_bounds("inline-tray-antigravity").is_some());

        // Switch to Codex tab and expand official tray.
        handle
            .update(&mut app, |shell, _, cx| {
                shell.agents.tab = 2;
                shell.inline_accounts.expanded = Some("codex".into());
                cx.notify();
            })
            .unwrap();
        visual.update(|w, cx| w.draw(cx).clear());
        assert!(
            visual
                .debug_bounds("provider-accounts-toggle-codex")
                .is_some()
        );
        assert!(visual.debug_bounds("inline-tray-codex").is_some());
    }
}
