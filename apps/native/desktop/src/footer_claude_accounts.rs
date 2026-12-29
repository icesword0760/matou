use super::*;
use matou_native_runtime::claude_accounts::{
    ClaudeAccount, ClaudeAccountCommand as Action, ClaudeAccountsState, UsageWindow,
};

fn account_login_dot(skin: &ResolvedSkin) -> u32 {
    if skin.is_custom {
        skin.surface(matou_native_desktop::skin_engine::SurfaceRole::Bar)
            .danger
    } else {
        0xd79842ff
    }
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn custom_login_dot_is_visible_on_dark_and_light_footers() {
    use matou_native_core::skin_pack::contrast_ratio;
    use matou_native_desktop::skin_engine::SurfaceRole;

    for background in ["#333A28", "#162640", "#1C213D", "#2D1E24", "#FCDA5E"] {
        let skin = crate::quick_skin_popover::test_skin(serde_json::json!({
            "footer": {"background": background},
            "popover": {"background": "#FFF2E4", "danger_text": "#A02F23"}
        }));
        let dot = account_login_dot(&skin);
        assert!(
            contrast_ratio(dot, skin.surface(SurfaceRole::Bar).background) >= 3.,
            "{background}"
        );
        let [r, g, b, _] = dot.to_be_bytes();
        assert!(r > g && r > b, "{background}: {dot:08x}");
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Page {
    #[default]
    List,
    Manage,
    Edit,
    Remove,
    Scope,
    Add,
    Reauth,
    Login,
    Draft,
    Detected,
    Renewed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reply {
    List,
    Refresh,
    Switch,
    Rename,
    Remove,
    Login,
    Code,
    Save,
    Cancel,
}

#[derive(Default)]
pub(super) struct AccountUi {
    pub(super) requested: bool,
    pub(super) input: Option<Entity<RenameInput>>,
    request: Option<(u64, Reply)>,
    login: Option<u64>,
    state: ClaudeAccountsState,
    page: Page,
    selected: Option<String>,
    remember: bool,
    notice: bool,
    scroll: gpui::ScrollHandle,
}

impl AccountUi {
    pub(super) fn quota_state(&self) -> Option<&ClaudeAccountsState> {
        let loading = self.request.is_some_and(|(_, reply)| reply == Reply::List);
        (self.requested
            && (!loading || self.state.current_id.is_some() || self.state.detected.is_some()))
        .then_some(&self.state)
    }

    fn can_request(&self, reply: Reply) -> bool {
        match (self.request.map(|(_, pending)| pending), reply) {
            (Some(Reply::List), Reply::Login) => true,
            (Some(Reply::Login | Reply::Code), Reply::Cancel) => true,
            (Some(_), _) => false,
            (None, Reply::Code | Reply::Cancel) => true,
            (None, _) => self.login.is_none(),
        }
    }

    fn button_disabled(&self, id: &str) -> bool {
        match id {
            "footer-accounts-close" | "claude-account-refresh" => false,
            "claude-account-add" | "claude-start-login" => !self.can_request(Reply::Login),
            "claude-cancel-login" => !self.can_request(Reply::Cancel),
            "claude-submit-code" => {
                self.state.login_attempt_id.is_none() || !self.can_request(Reply::Code)
            }
            _ => self.request.is_some(),
        }
    }

    fn show_error(&mut self, reply: Reply) {
        if reply == Reply::Login
            && self.page == Page::Login
            && self.state.login_attempt_id.is_none()
        {
            self.page = if self.selected.is_some() {
                Page::Reauth
            } else {
                Page::Add
            };
            self.input = None;
        }
        self.scroll.set_offset(Point::default());
    }
}

#[cfg(test)]
mod tests {
    use super::{AccountUi, Page, Reply, account_error};
    use matou_native_core::sessions::InterfaceLocale;
    use matou_native_runtime::claude_accounts::ClaudeAccountsState;

    #[::core::prelude::v1::test]
    fn warm_account_popover_preserves_legibility_on_selected_cards() {
        use super::Colors;
        use gpui::rgba;
        use matou_native_core::skin_pack::contrast_ratio;

        let skin = crate::skin_engine::test_warm_popover_skin();
        let colors = Colors::for_skin(&skin, false);
        let (primary_bg, primary_text) = colors.primary.unwrap();
        assert_eq!(colors.active_border, rgba(skin.popover_accent()));
        assert_ne!(colors.active, rgba(skin.popover.selected_bg));
        for (text, background) in [
            (colors.text, colors.active),
            (colors.muted, colors.active),
            (colors.accent, colors.bg),
            (primary_text, primary_bg),
        ] {
            assert!(contrast_ratio(text.into(), background.into()) >= 4.5);
        }
    }

    #[test]
    fn roster_read_does_not_disable_login() {
        let ui = AccountUi {
            request: Some((1, Reply::List)),
            page: Page::Add,
            ..Default::default()
        };
        assert!(!ui.button_disabled("claude-account-add"));
        assert!(!ui.button_disabled("claude-start-login"));
        assert!(ui.button_disabled("footer-manage-accounts"));
    }

    #[test]
    fn pending_login_and_code_allow_cancel() {
        let mut ui = AccountUi {
            request: Some((1, Reply::Login)),
            page: Page::Login,
            ..Default::default()
        };
        assert!(!ui.button_disabled("claude-cancel-login"));
        assert!(ui.button_disabled("claude-submit-code"));
        ui.request = Some((2, Reply::Code));
        assert!(!ui.button_disabled("claude-cancel-login"));
    }

    #[test]
    fn login_failure_keeps_error_and_returns_to_the_correct_form() {
        for (selected, expected) in [(None, Page::Add), (Some("work".into()), Page::Reauth)] {
            let mut ui = AccountUi {
                page: Page::Login,
                selected,
                state: ClaudeAccountsState {
                    error: Some("browser-missing".into()),
                    ..Default::default()
                },
                ..Default::default()
            };
            ui.show_error(Reply::Login);
            assert!(ui.page == expected);
            assert_eq!(ui.state.error.as_deref(), Some("browser-missing"));
            let message = account_error(InterfaceLocale::Chinese, "browser-missing");
            assert!(message.contains("Chrome") && message.contains("Edge"));
            assert_eq!(message.contains("Brave"), !cfg!(target_os = "windows"));
        }
    }
}

const STOCK_ACCOUNT_SWITCH_BORDER: u32 = 0x70a6f0ff;
const STOCK_ACCOUNT_REAUTH_BORDER: u32 = 0xdda56bff;

#[derive(Clone, Copy)]
struct Colors {
    bg: Rgba,
    text: Rgba,
    muted: Rgba,
    border: Rgba,
    line: Rgba,
    field: Rgba,
    accent: Rgba,
    active: Rgba,
    active_border: Rgba,
    primary: Option<(Rgba, Rgba)>,
    danger: Option<(Rgba, Rgba)>,
}

impl Colors {
    fn for_skin(skin: &matou_native_desktop::skin_engine::ResolvedSkin, dark: bool) -> Self {
        if !skin.is_custom {
            return Self::new(dark);
        }
        let popover = skin.popover;
        Self {
            bg: rgba(popover.background),
            text: rgba(popover.text),
            muted: rgba(popover.muted),
            border: rgba(popover.border),
            line: rgba(popover.border),
            field: rgba(skin.palette.settings.input_background),
            accent: rgba(skin.popover_accent()),
            active: rgba(skin.popover_card_active_bg()),
            active_border: rgba(skin.popover_card_active_border()),
            primary: Some((
                rgba(skin.popover_primary_bg()),
                rgba(skin.popover_primary_text()),
            )),
            danger: Some((rgba(popover.danger_hover_bg), rgba(popover.danger_text))),
        }
    }

    fn new(dark: bool) -> Self {
        if dark {
            Self {
                bg: rgba(0x232a34ff),
                text: rgba(0xe1e6edff),
                muted: rgba(0xa4b3c8ff),
                border: rgba(0x3c4858ff),
                line: rgba(0x3c4858ff),
                field: rgba(0x1f2835ff),
                accent: rgba(0x83b7f4ff),
                active: rgba(0x293549ff),
                active_border: rgba(0x374c68ff),
                primary: None,
                danger: None,
            }
        } else {
            Self {
                bg: rgba(0xffffffff),
                text: rgba(0x34445bff),
                muted: rgba(0x7186a3ff),
                border: rgba(0xd9e3f1ff),
                line: rgba(0xe3ecf9ff),
                field: rgba(0xf7f9fcff),
                accent: rgba(0x287cddff),
                active: rgba(0xf4f8feff),
                active_border: rgba(0xd3e3f8ff),
                primary: None,
                danger: None,
            }
        }
    }
}

enum AccountButtonStyle {
    Plain(Rgba),
    Add,
    Primary,
    Destructive,
}

impl From<Rgba> for AccountButtonStyle {
    fn from(color: Rgba) -> Self {
        Self::Plain(color)
    }
}

impl Workspace {
    pub(in crate::workspace) fn recolor_account_input(&self, cx: &mut Context<Self>) {
        if let Some(input) = &self.wiring.accounts.input {
            let colors = Colors::for_skin(self.skin(), self.wiring_dark());
            input.update(cx, |input, cx| {
                input.text_color = Some(colors.text);
                input.placeholder_color = Some(colors.muted);
                cx.notify();
            });
        }
    }

    pub(in crate::workspace) fn claude_quota_state(&self) -> Option<&ClaudeAccountsState> {
        self.wiring.accounts.quota_state()
    }

    pub(in crate::workspace) fn settings_account_name(&self) -> Option<String> {
        let state = &self.wiring.accounts.state;
        let id = state.current_id.as_ref()?;
        state
            .accounts
            .iter()
            .find(|a| &a.id == id)
            .map(|a| a.name.clone())
    }

    pub(in crate::workspace) fn claude_accounts_state(&self) -> (&ClaudeAccountsState, bool) {
        (
            &self.wiring.accounts.state,
            self.wiring.accounts.request.is_some(),
        )
    }

    pub(in crate::workspace) fn ensure_claude_accounts_loaded(&mut self, cx: &mut Context<Self>) {
        if !self.wiring.accounts.requested {
            self.load_claude_accounts(cx);
        }
    }

    pub(in crate::workspace) fn dispatch_claude_account_action(
        &mut self,
        action: Action,
        cx: &mut Context<Self>,
    ) {
        self.request_claude_account(action, cx);
        if let Some((settings, _)) = &self.settings {
            let state = self.wiring.accounts.state.clone();
            let busy = self.wiring.accounts.request.is_some();
            settings.update(cx, |s, cx| s.sync_claude_accounts_state(state, busy, cx));
        }
    }

    pub(in crate::workspace) fn native_accounts_state(
        &self,
    ) -> (
        &matou_native_runtime::native_accounts::CodexAccountsState,
        bool,
        &matou_native_runtime::native_accounts::AgyAccountState,
        bool,
    ) {
        (
            &self.wiring.codex_accounts,
            self.wiring.codex_accounts_busy,
            &self.wiring.agy_account,
            self.wiring.agy_account_busy,
        )
    }

    pub(in crate::workspace) fn ensure_native_accounts_loaded(&mut self, cx: &mut Context<Self>) {
        if !self.wiring.codex_accounts_requested {
            self.wiring.codex_accounts_requested = true;
            self.dispatch_codex_account_action(
                matou_native_runtime::native_accounts::CodexAccountCommand::List,
                cx,
            );
        }
        if !self.wiring.agy_account_requested {
            self.wiring.agy_account_requested = true;
            self.dispatch_agy_account_action(
                matou_native_runtime::native_accounts::AgyAccountCommand::Status,
                cx,
            );
        }
    }

    pub(in crate::workspace) fn dispatch_codex_account_action(
        &mut self,
        action: matou_native_runtime::native_accounts::CodexAccountCommand,
        cx: &mut Context<Self>,
    ) {
        use matou_native_runtime::native_accounts::CodexAccountCommand;
        let request_id = self.next_wiring_request();
        let command = if matches!(action, CodexAccountCommand::List) {
            Command::GetCodexAccounts { request_id }
        } else {
            Command::CodexAccountCommand { request_id, action }
        };
        let sent = self
            .commands
            .send_at(self.runtime_generation, command)
            .is_ok();
        self.wiring.codex_accounts_requested = true;
        self.wiring.codex_accounts_busy = sent;
        if !sent {
            self.wiring.codex_accounts.error = Some("runtime".into());
        }
        if let Some((settings, _)) = &self.settings {
            let state = self.wiring.codex_accounts.clone();
            let busy = self.wiring.codex_accounts_busy;
            settings.update(cx, |s, cx| s.sync_codex_accounts_state(state, busy, cx));
        }
        cx.notify();
    }

    pub(in crate::workspace) fn dispatch_agy_account_action(
        &mut self,
        action: matou_native_runtime::native_accounts::AgyAccountCommand,
        cx: &mut Context<Self>,
    ) {
        use matou_native_runtime::native_accounts::AgyAccountCommand;
        let request_id = self.next_wiring_request();
        let command = if matches!(action, AgyAccountCommand::Status) {
            Command::GetAgyAccount { request_id }
        } else {
            Command::AgyAccountCommand { request_id, action }
        };
        let sent = self
            .commands
            .send_at(self.runtime_generation, command)
            .is_ok();
        self.wiring.agy_account_requested = true;
        self.wiring.agy_account_busy = sent;
        if !sent {
            self.wiring.agy_account.error = Some("runtime".into());
        }
        if let Some((settings, _)) = &self.settings {
            let state = self.wiring.agy_account.clone();
            let busy = self.wiring.agy_account_busy;
            settings.update(cx, |s, cx| s.sync_agy_account_state(state, busy, cx));
        }
        cx.notify();
    }

    pub(super) fn receive_codex_accounts(&mut self, reply: &Value, cx: &mut Context<Self>) {
        self.wiring.codex_accounts_busy = false;
        match serde_json::from_value::<matou_native_runtime::native_accounts::CodexAccountsState>(
            reply["result"].clone(),
        ) {
            Ok(state) => {
                self.wiring.codex_accounts = state;
            }
            Err(_) => {
                self.wiring.codex_accounts.error = Some("runtime".into());
            }
        }
        if let Some((settings, _)) = &self.settings {
            let state = self.wiring.codex_accounts.clone();
            let busy = self.wiring.codex_accounts_busy;
            settings.update(cx, |s, cx| s.sync_codex_accounts_state(state, busy, cx));
        }
        cx.notify();
    }

    pub(super) fn receive_agy_account(&mut self, reply: &Value, cx: &mut Context<Self>) {
        self.wiring.agy_account_busy = false;
        match serde_json::from_value::<matou_native_runtime::native_accounts::AgyAccountState>(
            reply["result"].clone(),
        ) {
            Ok(state) => {
                self.wiring.agy_account = state;
            }
            Err(_) => {
                self.wiring.agy_account.error = Some("runtime".into());
            }
        }
        if let Some((settings, _)) = &self.settings {
            let state = self.wiring.agy_account.clone();
            let busy = self.wiring.agy_account_busy;
            settings.update(cx, |s, cx| s.sync_agy_account_state(state, busy, cx));
        }
        cx.notify();
    }

    pub(in crate::workspace) fn account_footer_visible(&self, window: &Window) -> bool {
        if self
            .detached_session_for_window(window.window_handle())
            .is_none()
        {
            return true;
        }
        self.footer_session(window)
            .and_then(|id| self.hud_node(id))
            .and_then(|node| node["currentMode"].as_str())
            .is_some_and(footer_shows_account)
    }

    fn account_anchor(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> workspace_wiring::TriggerBounds {
        window
            .use_keyed_state("topbar-account-anchor", cx, |_, _| {
                workspace_wiring::TriggerBounds::default()
            })
            .read(cx)
            .clone()
    }

    pub(super) fn dismiss_ineligible_account_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.wiring.overlay == Some(Overlay::Accounts)
            && self.wiring.overlay_window == Some(window.window_handle())
            && !self.account_footer_visible(window)
        {
            self.dismiss_wiring_overlay(window, cx);
        }
    }

    pub(super) fn load_claude_accounts(&mut self, cx: &mut Context<Self>) {
        self.request_claude_account(Action::List, cx);
    }

    fn request_claude_account(&mut self, action: Action, cx: &mut Context<Self>) {
        let reply = match action {
            Action::List => Reply::List,
            Action::RefreshUsage => Reply::Refresh,
            Action::Switch { .. } | Action::Reauth { .. } => Reply::Switch,
            Action::Rename { .. } => Reply::Rename,
            Action::Remove { .. } => Reply::Remove,
            Action::Login { .. } => Reply::Login,
            Action::SubmitLoginCode { .. } => Reply::Code,
            Action::SaveDraft { .. } | Action::SaveDetected { .. } => Reply::Save,
            Action::CancelLogin => Reply::Cancel,
        };
        if !self.wiring.accounts.can_request(reply) {
            return;
        }
        let request_id = self.next_wiring_request();
        let command = if reply == Reply::List {
            Command::GetClaudeAccounts { request_id }
        } else {
            Command::ClaudeAccountCommand { request_id, action }
        };
        let sent = self
            .commands
            .send_at(self.runtime_generation, command)
            .is_ok();
        let ui = &mut self.wiring.accounts;
        ui.requested = true;
        ui.state.error = (!sent).then(|| "runtime".into());
        if sent {
            ui.request = Some((request_id, reply));
            if reply == Reply::Login {
                let selected = ui.selected.clone();
                self.account_page(Page::Login, selected, "", cx);
                return;
            } else if reply == Reply::Cancel {
                ui.login = None;
                ui.state.login_attempt_id = None;
                ui.state.draft = None;
                self.account_page(Page::List, None, "", cx);
                return;
            }
        } else {
            ui.show_error(reply);
        }
        cx.notify();
    }

    pub(super) fn receive_claude_accounts(
        &mut self,
        request_id: u64,
        reply: &Value,
        cx: &mut Context<Self>,
    ) {
        let input_colors = Colors::for_skin(self.skin(), self.wiring_dark());
        let ui = &mut self.wiring.accounts;
        let request = if ui.request.is_some_and(|(id, _)| id == request_id) {
            ui.request.take().map(|(_, reply)| reply)
        } else if ui.login == Some(request_id) {
            ui.login = None;
            if ui.request.is_some_and(|(_, reply)| reply == Reply::Code) {
                ui.request = None;
            }
            Some(Reply::Login)
        } else {
            None
        };
        let Some(request) = request else { return };
        let Ok(state) = serde_json::from_value::<ClaudeAccountsState>(reply["result"].clone())
        else {
            ui.state.error = Some("runtime".into());
            if request == Reply::Login {
                ui.state.login_attempt_id = None;
            }
            ui.show_error(request);
            cx.notify();
            return;
        };
        if request == Reply::Login && state.login_attempt_id.is_some() {
            ui.login = Some(request_id);
        }
        if state.error.is_none() {
            let page = match request {
                Reply::Switch | Reply::Cancel => Some(Page::List),
                Reply::Rename | Reply::Remove => Some(Page::Manage),
                Reply::Login if state.draft.is_some() => Some(Page::Draft),
                Reply::Login if state.login_attempt_id.is_some() && ui.page != Page::Login => {
                    Some(Page::Login)
                }
                Reply::Save if ui.page == Page::Draft => {
                    if let Some(id) = ui.state.reauth_id.as_ref() {
                        ui.selected = Some(id.clone());
                        Some(Page::Renewed)
                    } else {
                        Some(Page::List)
                    }
                }
                Reply::Save => Some(Page::List),
                _ => None,
            };
            if let Some(page) = page {
                let text = if page == Page::Draft {
                    state.draft.as_ref().map(|a| a.name.as_str())
                } else {
                    None
                };
                ui.page = page;
                ui.scroll.set_offset(Point::default());
                ui.input = match page {
                    Page::Draft => Some(account_input(
                        text.unwrap_or_default(),
                        "",
                        input_colors,
                        cx,
                    )),
                    Page::Login => Some(account_input(
                        "",
                        self.locale.text("粘贴授权码", "Paste authorization code"),
                        input_colors,
                        cx,
                    )),
                    _ => None,
                };
            }
            ui.notice |= state.switched;
        }
        let changed=state.switched || ui.state.current_id!=state.current_id ||
            ui.state.detected.as_ref().map(|a|&a.id)!=state.detected.as_ref().map(|a|&a.id);
        ui.state = state;
        if ui.state.error.is_some() {
            ui.show_error(request);
        }
        let _ = changed;
        if let Some((settings, _)) = &self.settings {
            let next_state = self.wiring.accounts.state.clone();
            let busy = self.wiring.accounts.request.is_some();
            settings.update(cx, |s, cx| s.sync_claude_accounts_state(next_state, busy, cx));
        }
        cx.notify();
    }

    pub(in crate::workspace) fn toggle_accounts(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.wiring.overlay == Some(Overlay::Accounts)
            && self.wiring.overlay_window == Some(window.window_handle())
        {
            self.dismiss_wiring_overlay(window, cx);
        } else if self.hud_wiring_available(window) && self.account_footer_visible(window) {
            self.open_wiring_overlay(Overlay::Accounts, window, cx);
            self.wiring.restore_focus = Some(self.control_focus["accounts"].clone());
            self.wiring.accounts.notice = false;
            if let Some(draft) = self.wiring.accounts.state.draft.as_ref() {
                let name = draft.name.clone();
                self.account_page(Page::Draft, None, &name, cx);
            } else if self.wiring.accounts.state.login_attempt_id.is_some()
                || self
                    .wiring
                    .accounts
                    .request
                    .is_some_and(|(_, reply)| reply == Reply::Login)
            {
                let selected = self.wiring.accounts.selected.clone();
                self.account_page(Page::Login, selected, "", cx);
            } else {
                self.account_page(Page::List, None, "", cx);
                self.load_claude_accounts(cx);
            }
        }
    }

    fn account_page(
        &mut self,
        page: Page,
        selected: Option<String>,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let colors = Colors::for_skin(self.skin(), self.wiring_dark());
        let input = match page {
            Page::Edit | Page::Draft | Page::Detected => Some(account_input(text, "", colors, cx)),
            Page::Login => Some(account_input(
                "",
                self.locale.text("粘贴授权码", "Paste authorization code"),
                colors,
                cx,
            )),
            _ => None,
        };
        let ui = &mut self.wiring.accounts;
        ui.page = page;
        ui.input = input;
        ui.selected = selected;
        ui.remember = ui.state.remember_scope;
        ui.state.error = None;
        ui.scroll.set_offset(Point::default());
        cx.notify();
    }

    pub(super) fn claude_accounts_key(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if key.key == "tab"
            && !key.modifiers.alt
            && !key.modifiers.platform
            && !key.modifiers.control
        {
            if key.modifiers.shift {
                window.focus_prev();
            } else {
                window.focus_next();
            }
            return true;
        }
        if self
            .wiring
            .accounts
            .input
            .as_ref()
            .is_some_and(|input| input.read(cx).focus.is_focused(window))
        {
            if key.key == "enter" && !key.modifiers.modified() {
                self.submit_account_input(cx);
                return true;
            }
            return false;
        }
        !matches!(key.key.as_str(), "enter" | "space")
    }

    fn submit_account_input(&mut self, cx: &mut Context<Self>) {
        let ui = &self.wiring.accounts;
        let Some(input) = &ui.input else { return };
        if input.read(cx).composing() {
            return;
        }
        let text = input.read(cx).text.clone();
        let action = match ui.page {
            Page::Login if !ui.state.login_code_submitted => {
                let Some(attempt_id) = ui.state.login_attempt_id.clone() else {
                    return;
                };
                input.update(cx, |input, cx| input.clear_sensitive(cx));
                Action::SubmitLoginCode {
                    attempt_id,
                    code: text,
                }
            }
            Page::Draft => Action::SaveDraft { name: text },
            Page::Detected => Action::SaveDetected { name: text },
            Page::Edit => {
                let Some(id) = ui.selected.clone() else {
                    return;
                };
                Action::Rename { id, name: text }
            }
            _ => return,
        };
        self.request_claude_account(action, cx);
    }

    pub(in crate::workspace) fn footer_account_trigger(
        &self,
        compact: bool,
        compact_spacing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let skin = self.skin();
        let topbar = self
            .detached_session_for_window(window.window_handle())
            .is_none();
        let palette = skin.palette.footer;
        let bounds = self.account_anchor(window, cx);
        let state = &self.wiring.accounts.state;
        let current = state
            .accounts
            .iter()
            .find(|account| Some(&account.id) == state.current_id.as_ref());
        let locale = self.locale;
        let label = current
            .map(|account| account.name.clone())
            .unwrap_or_else(|| locale.text(FOOTER_ACCOUNT_LABEL, "Claude accounts").into());
        let open = self.wiring.overlay == Some(Overlay::Accounts)
            && self.wiring.overlay_window == Some(window.window_handle());
        let (base_color, active_color, active_bg, hover_color, hover_bg) = if topbar {
            if skin.is_custom {
                (
                    skin.topbar_ext.icon,
                    skin.topbar_ext.icon,
                    skin.topbar_ext.tab_hover_bg,
                    skin.topbar_ext.icon,
                    skin.topbar_ext.tab_hover_bg,
                )
            } else if skin.topbar_is_dark() {
                (0x8b949eff, 0x58a6ffff, 0x518ef024, 0xe6edf3ff, 0xffffff14)
            } else {
                (0x505a68ff, 0x2563ebff, 0x518ef020, 0x1f2937ff, 0x0000000f)
            }
        } else if skin.is_custom {
            (
                palette.account,
                skin.popover.selected_text,
                skin.popover.selected_bg,
                palette.breadcrumb_hover_text,
                palette.breadcrumb_hover,
            )
        } else {
            (
                palette.account,
                0x317bdbff,
                0x518ef020,
                0x317bdbff,
                0x518ef019,
            )
        };
        let login_dot = account_login_dot(skin);
        let color = rgba(if open { active_color } else { base_color });
        self.button(
            div()
                .id("footer-account")
                .relative()
                .flex_none()
                .h(px(if topbar { 26. } else { 22. }))
                .flex()
                .items_center()
                .gap(px(5.))
                .px(px(if topbar { 7. } else { 4. }))
                .py(px(if topbar { 2. } else { 5. }))
                .rounded(px(6.))
                .text_size(px(if topbar { 11.5 } else { 10.5 }))
                .text_color(color)
                .whitespace_nowrap()
                .cursor_pointer()
                .when(topbar, |trigger| {
                    trigger.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                })
                .when(compact || compact_spacing, |trigger| {
                    trigger.gap(px(3.)).px(px(4.))
                })
                .when(open, |trigger| trigger.bg(rgba(active_bg)))
                .hover(move |style| style.bg(rgba(hover_bg)).text_color(rgba(hover_color)))
                .when(!open, |trigger| {
                    trigger.tooltip(move |_, cx| {
                        cx.new(|_| {
                            CardTooltip(
                                locale
                                    .text(
                                        "切换本机默认 Claude 账户",
                                        "Switch the device-default Claude account",
                                    )
                                    .into(),
                            )
                        })
                        .into()
                    })
                })
                .child(footer_user_icon(14., color))
                .children((!compact).then(|| {
                    div()
                        .max_w(px(108.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(footer_text("account", label))
                }))
                .children(current.filter(|a| a.needs_login).map(|_| {
                    div()
                        .flex_none()
                        .size(px(5.))
                        .rounded_full()
                        .bg(rgba(login_dot))
                }))
                .child(workspace_wiring::measure_trigger(bounds))
                .children(footer_bounds_probe("account"))
                .children(wiring_probe_bounds("footer-account".into())),
            &self.control_focus["accounts"],
            Self::toggle_accounts,
            cx,
        )
    }

    pub(super) fn render_account_panel(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = self.locale;
        let dark = self.wiring_dark();
        let colors = Colors::for_skin(self.skin(), dark);
        let ui = &self.wiring.accounts;
        let viewport = window.viewport_size();
        let title = match ui.page {
            Page::Manage => locale.text("管理账户", "Manage accounts"),
            Page::Edit => locale.text("编辑账户", "Edit account"),
            Page::Scope => locale.text("切换本机默认账户", "Switch device default"),
            _ => locale.text(FOOTER_ACCOUNT_LABEL, "Claude accounts"),
        };
        let close = self
            .ca_button(
                "footer-accounts-close",
                "×",
                colors.muted,
                window,
                cx,
                Self::dismiss_wiring_overlay,
            )
            .text_size(px(21.))
            .size(px(26.))
            .justify_center()
            .p_0();
        let mut header = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(18.))
            .py(px(15.));
        if ui.page != Page::List && ui.page != Page::Login {
            header = header.child(self.ca_button(
                "claude-account-back",
                "‹",
                colors.muted,
                window,
                cx,
                |this, _, cx| this.account_page(Page::List, None, "", cx),
            ));
        }
        header = header.child(
            div()
                .flex_1()
                .text_size(px(14.))
                .font_weight(FontWeight(650.))
                .child(ui_text(title)),
        );
        if ui.page == Page::List {
            let refreshing = ui.request.is_some_and(|(_, reply)| reply == Reply::Refresh);
            let label = if refreshing {
                locale.text("刷新中", "Refreshing")
            } else {
                locale.text("刷新", "Refresh")
            };
            header = header.child(
                self.ca_button(
                    "claude-account-refresh",
                    label,
                    colors.accent,
                    window,
                    cx,
                    |this, _, cx| this.request_claude_account(Action::RefreshUsage, cx),
                )
                .px(px(4.)),
            );
        }
        let mut body = div()
            .id("footer-account-list")
            .flex()
            .flex_col()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&ui.scroll)
            .px(px(12.))
            .pb(px(8.));
        if let Some(error) = ui.state.error.as_deref() {
            body = body.child(
                ca_notice(
                    colors,
                    locale.text("操作尚未完成", "Action not completed"),
                    account_error(locale, error),
                )
                .relative()
                .children(wiring_probe_bounds("claude-account-error".into())),
            );
        }
        if ui.page == Page::List {
            body = body.child(self.account_list(colors, dark, window, cx));
        } else {
            body = body.child(self.account_form(colors, window, cx));
        }
        let panel = div()
            .id("footer-account-panel")
            .track_focus(&self.wiring.overlay_focus)
            .relative()
            .w((viewport.width - px(24.)).max(px(0.)).min(px(410.)))
            .max_h((viewport.height - px(70.)).max(px(0.)))
            .flex()
            .flex_col()
            .rounded(px(12.))
            .overflow_hidden()
            .border_1()
            .border_color(colors.border)
            .bg(colors.bg)
            .text_color(colors.text)
            .text_size(px(12.))
            .line_height(px(18.6))
            .shadow(if self.skin().is_custom {
                vec![super::skin_popover_colors(self.skin()).menu_shadow()]
            } else if dark {
                vec![shadow(0, 0.33, 16., 42.)]
            } else {
                vec![
                    shadow(0x263d61, 0.15, 16., 42.),
                    shadow(0x263d61, 0.047, 3., 10.),
                ]
            })
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .child(header.child(close))
            .child(body)
            .when(
                ui.page == Page::List && !ui.state.accounts.is_empty(),
                |panel| {
                    panel.child(
                        div()
                            .flex_none()
                            .mx(px(12.))
                            .px(px(4.))
                            .py(px(14.))
                            .border_t_1()
                            .border_color(colors.line)
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(16.))
                            .child(
                                self.ca_button(
                                    "claude-account-add",
                                    locale.text("＋ 添加账户", "＋ Add account"),
                                    AccountButtonStyle::Add,
                                    window,
                                    cx,
                                    |this, _, cx| this.account_page(Page::Add, None, "", cx),
                                )
                                .min_w(px(142.))
                                .h(px(35.))
                                .py_0()
                                .justify_center()
                                .font_weight(FontWeight(550.)),
                            )
                            .child(
                                self.ca_button(
                                    "footer-manage-accounts",
                                    locale.text("管理账户", "Manage accounts"),
                                    colors.accent,
                                    window,
                                    cx,
                                    |this, _, cx| this.account_page(Page::Manage, None, "", cx),
                                )
                                .font_weight(FontWeight(550.)),
                            ),
                    )
                },
            );
        let bounds = self.account_anchor(window, cx).get();
        let position = bounds.map_or(
            point(viewport.width - px(12.), px(54.)),
            |bounds| bounds.bottom_right() + point(px(0.), px(6.)),
        );
        div()
            .absolute()
            .inset_0()
            .occlude()
            .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                this.dismiss_wiring_overlay(window, cx);
                cx.stop_propagation();
            }))
            .child(
                anchored()
                    .anchor(Corner::TopRight)
                    .position(position)
                    .snap_to_window()
                    .child(
                        div()
                            .relative()
                            .children(wiring_probe_bounds("footer-account-panel".into()))
                            .child(panel),
                    ),
            )
            .into_any_element()
    }

    fn ca_button(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        appearance: impl Into<AccountButtonStyle>,
        window: &mut Window,
        cx: &mut Context<Self>,
        activate: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let id = id.into();
        let focus = window
            .use_keyed_state(id.clone(), cx, |_, cx| cx.focus_handle().tab_stop(true))
            .read(cx)
            .clone();
        let disabled = self.wiring.accounts.button_disabled(id.as_ref());
        let style = appearance.into();
        let (color, fill, hover) = if self.skin().is_custom {
            let colors = self.skin().popover;
            match style {
                AccountButtonStyle::Plain(color) => (color, None, rgba(colors.hover_bg)),
                AccountButtonStyle::Primary | AccountButtonStyle::Add => (
                    rgba(self.skin().popover_primary_text()),
                    Some(rgba(self.skin().popover_primary_bg())),
                    rgba(colors.hover_bg),
                ),
                AccountButtonStyle::Destructive => (
                    rgba(colors.danger_text),
                    Some(rgba(colors.danger_hover_bg)),
                    rgba(colors.hover_bg),
                ),
            }
        } else {
            match style {
                AccountButtonStyle::Plain(color) => (color, None, rgba(0x518ef01a)),
                AccountButtonStyle::Primary => {
                    (rgba(0xffffffff), Some(rgba(0x2b72d0ff)), rgba(0x245facff))
                }
                AccountButtonStyle::Add => {
                    (rgba(0xffffffff), Some(rgba(0x3284edff)), rgba(0x518ef01a))
                }
                AccountButtonStyle::Destructive => {
                    (rgba(0xffffffff), Some(rgba(0xb85452ff)), rgba(0xa94b4aff))
                }
            }
        };
        let button = div()
            .id(id.clone())
            .relative()
            .flex_none()
            .flex()
            .items_center()
            .px(px(12.))
            .py(px(6.))
            .rounded(px(7.))
            .text_color(color)
            .when_some(fill, |button, fill| {
                button.justify_center().bg(fill).when(self.skin().is_custom, |button| {
                    button.border_1().border_color(fill)
                })
            })
            .children(wiring_probe_bounds(id.to_string()))
            .when(id.as_ref() == "claude-account-refresh", |button| {
                button.gap(px(6.)).child(account_refresh_icon(color))
            })
            .child(ui_text(label.into()));
        if disabled {
            button.opacity(0.55)
        } else {
            let hover_border = rgba(self.skin().popover.border);
            self.button(
                button.cursor_pointer().when_else(
                    self.skin().is_custom && fill.is_some(),
                    |button| button.hover(move |style| style.border_color(hover_border)),
                    |button| button.hover(move |style| style.bg(hover)),
                ),
                &focus,
                activate,
                cx,
            )
        }
    }

    fn account_list(
        &self,
        colors: Colors,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.locale;
        let ui = &self.wiring.accounts;
        let state = &ui.state;
        let mut list = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .when(!state.accounts.is_empty(), |list| list.pb(px(10.)));
        if ui.notice {
            list = list.child(div().text_color(colors.text).px(px(4.)).child(ui_text(locale.text(
                "✓ 已切换账户，现有会话通常会在约 30 秒内使用新登录。", "✓ Account switched. Existing sessions usually pick it up within about 30 seconds."))));
        }
        if let Some(account) = &state.detected {
            let name = account.name.clone();
            list = list.child(
                ca_notice(
                    colors,
                    locale.text("发现本机已有 Claude 登录", "Existing Claude sign-in found"),
                    account.email.clone(),
                )
                .child(self.ca_button(
                    "claude-account-detected",
                    locale.text("保存当前账户", "Save current account"),
                    colors.accent,
                    window,
                    cx,
                    move |this, _, cx| this.account_page(Page::Detected, None, &name, cx),
                )),
            );
        } else if state.accounts.is_empty() {
            if ui.request.is_some() {
                list = list.child(
                    div()
                        .p(px(18.))
                        .text_center()
                        .text_color(colors.muted)
                        .child(ui_text(
                            locale.text("正在读取本机账户…", "Reading device accounts…"),
                        )),
                );
            } else {
                list =
                    list.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .p(px(18.))
                            .text_center()
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(ui_text(locale.text(
                                        "多个账户，随手切换",
                                        "Your accounts, one click away",
                                    ))),
                            )
                            .child(div().text_color(colors.muted).child(ui_text(locale.text(
                                "每个账户只需登录一次。以后在这里查看用量、选择账户。",
                                "Sign in once per account. Check usage and choose an account here.",
                            ))))
                            .child(self.ca_button(
                                "claude-account-first",
                                locale.text("添加第一个账户", "Add your first account"),
                                AccountButtonStyle::Add,
                                window,
                                cx,
                                |this, _, cx| this.account_page(Page::Add, None, "", cx),
                            )),
                    );
            }
        }
        list.children(state.accounts.iter().enumerate().map(|(index, account)| {
            let current = state.current_id.as_deref() == Some(&account.id);
            self.account_card(account, index, current, colors, dark, window, cx)
        }))
        .children(state.renewed_ids.iter().filter_map(|id| {
            let account = state.accounts.iter().find(|account| account.id == *id)?;
            let id = id.clone();
            let current = state.current_id.as_ref() == Some(&id);
            Some(
                ca_notice(
                    colors,
                    locale.text("新登录已保存", "Renewed sign-in saved"),
                    format!(
                        "{} · {}",
                        account.name,
                        if current {
                            locale.text(
                                "还需应用到本机默认登录。",
                                "Apply it to the device default next.",
                            )
                        } else {
                            locale.text("需要时再切换。", "Switch when needed.")
                        }
                    ),
                )
                .child(self.ca_button(
                    format!("claude-renewed-{id}"),
                    locale.text("继续处理", "Continue"),
                    colors.accent,
                    window,
                    cx,
                    move |this, _, cx| {
                        this.account_page(Page::Renewed, Some(id.clone()), "", cx);
                    },
                )),
            )
        }))
    }

    fn account_card(
        &self,
        account: &ClaudeAccount,
        index: usize,
        current: bool,
        colors: Colors,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.locale;
        let a = account;
        let id = a.id.clone();
        let (default_bg, default_text) = colors.primary.unwrap_or((
            rgba(if dark { 0x344c6aff } else { 0xe5efffff }),
            colors.accent,
        ));
        let default = div()
            .px(px(9.))
            .py(px(3.))
            .rounded(px(7.))
            .text_size(px(10.))
            .bg(default_bg)
            .text_color(default_text)
            .child(ui_text(locale.text("本机默认", "Default")));
        let renewed = self.wiring.accounts.state.renewed_ids.contains(&a.id);
        let identity = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(account_avatar(index, format!("{:02}", index + 1), colors))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(ui_text(a.name.clone())),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(colors.muted)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(ui_text(a.email.clone())),
                    ),
            )
            .children(current.then_some(default))
            .children((!current && !a.needs_login).then(|| {
                let id = id.clone();
                self.ca_button(
                    format!("claude-account-switch-{id}"),
                    locale.text("切换", "Switch"),
                    colors.accent,
                    window,
                    cx,
                    move |this, _, cx| {
                        if renewed {
                            this.account_page(Page::Renewed, Some(id.clone()), "", cx);
                        } else if this.wiring.accounts.state.remember_scope {
                            this.request_claude_account(
                                Action::Switch {
                                    id: id.clone(),
                                    remember_scope: true,
                                },
                                cx,
                            );
                        } else {
                            this.account_page(Page::Scope, Some(id.clone()), "", cx);
                        }
                    },
                )
                .border_1()
                .border_color(if self.skin().has_authored_accent() {
                    colors.border
                } else {
                    colors
                        .primary
                        .map_or(rgba(STOCK_ACCOUNT_SWITCH_BORDER), |_| colors.active_border)
                })
                .bg(colors.bg)
            }));
        let quota = if a.needs_login {
            let (bg, text) = if let Some(danger) = colors.danger {
                danger
            } else if dark {
                (rgba(0x382c22ff), rgba(0xf0b779ff))
            } else {
                (rgba(0xfff6e9ff), rgba(0x9c581eff))
            };
            div()
                .flex()
                .items_center()
                .p(px(11.))
                .gap(px(10.))
                .rounded(px(8.))
                .bg(bg)
                .text_color(text)
                .child(
                    div()
                        .size(px(17.))
                        .flex_none()
                        .rounded_full()
                        .bg(colors.primary.map_or(rgba(0xec902fff), |(bg, _)| bg))
                        .text_color(colors.primary.map_or(rgba(0xffffffff), |(_, text)| text))
                        .font_weight(FontWeight::BOLD)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(ui_text("!")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(ui_text(locale.text("登录已失效", "Sign-in expired"))),
                        )
                        .child(div().text_size(px(10.)).child(ui_text(
                            locale.text("重新登录后可刷新用量", "Sign in again to refresh usage"),
                        ))),
                )
                .child(
                    self.ca_button(
                        format!("claude-account-reauth-{id}"),
                        if renewed {
                            locale.text("继续处理", "Continue")
                        } else {
                            locale.text("重新登录", "Sign in again")
                        },
                        text,
                        window,
                        cx,
                        move |this, _, cx| {
                            this.account_page(
                                if renewed { Page::Renewed } else { Page::Reauth },
                                Some(id.clone()),
                                "",
                                cx,
                            )
                        },
                    )
                    .px(px(10.))
                    .border_1()
                    .border_color(if self.skin().has_authored_accent() {
                        colors.border
                    } else {
                        rgba(STOCK_ACCOUNT_REAUTH_BORDER)
                    })
                    .bg(colors.bg),
                )
        } else {
            let usage = a.usage.as_ref();
            let status = usage.map_or_else(
                || {
                    locale
                        .text(
                            "使用此账户后自动记录用量",
                            "Usage is recorded after using this account",
                        )
                        .to_owned()
                },
                |usage| {
                    format!(
                        "{} {}",
                        if current && !usage.stale {
                            locale.text("更新于", "Updated")
                        } else {
                            locale.text("上次数据", "Last known")
                        },
                        account_date(usage.checked_at)
                    )
                },
            );
            div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .gap(px(16.))
                        .child(account_quota(
                            locale.text("5 小时剩余", "5-hour remaining"),
                            usage.and_then(|u| u.five_hour.as_ref()),
                            locale,
                            colors,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .pl(px(16.))
                                .border_l_1()
                                .border_color(colors.line)
                                .child(account_quota(
                                    locale.text("每周剩余", "Weekly remaining"),
                                    usage.and_then(|u| u.weekly.as_ref()),
                                    locale,
                                    colors,
                                )),
                        ),
                )
                .child(
                    div()
                        .text_size(px(9.))
                        .line_height(px(14.))
                        .text_color(colors.muted)
                        .child(ui_text(status)),
                )
        };
        div()
            .relative()
            .flex()
            .flex_col()
            .gap(px(18.))
            .p(px(16.))
            .rounded(px(11.))
            .border_1()
            .border_color(if current {
                colors.active_border
            } else {
                colors.line
            })
            .bg(if current { colors.active } else { colors.bg })
            .children(wiring_probe_bounds(
                format!("claude-account-card-{}", a.id).into(),
            ))
            .child(identity)
            .child(quota)
    }

    fn account_form(&self, colors: Colors, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let locale = self.locale;
        let t = |zh, en| locale.text(zh, en);
        let ui = &self.wiring.accounts;
        let state = &ui.state;
        let selected = state
            .accounts
            .iter()
            .find(|a| Some(&a.id) == ui.selected.as_ref());
        let id = ui.selected.clone().unwrap_or_default();
        let mut form = div().flex().flex_col().gap(px(10.)).p(px(6.));
        let heading = |label: String| {
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(ui_text(label))
        };
        let paragraph = |label: &'static str| div().text_color(colors.muted).child(ui_text(label));
        let back = |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.account_page(Page::List, None, "", cx)
        };
        let input = ui.input.as_ref().map(|input| {
            div()
                .rounded(px(8.))
                .border_1()
                .border_color(if self.skin().is_custom {
                    rgba(self.skin().settings_ext.input_border)
                } else {
                    colors.line
                })
                .bg(colors.field)
                .px(px(10.))
                .child(input.clone())
        });
        match ui.page {
            Page::Manage => {
                form = form
                    .child(paragraph(t(
                        "这里的名称只影响 Matou 显示。",
                        "Names here only affect Matou.",
                    )))
                    .children(state.accounts.iter().enumerate().map(|(index, account)| {
                        let id = account.id.clone();
                        let name = account.name.clone();
                        let email = if state.current_id.as_ref() == Some(&id) {
                            format!("{} · {}", account.email, t("本机默认", "Default"))
                        } else {
                            account.email.clone()
                        };
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .py(px(13.))
                            .border_b_1()
                            .border_color(colors.line)
                            .child(account_avatar(
                                index,
                                account.name.chars().take(1).collect(),
                                colors,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(ui_text(account.name.clone())),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(colors.muted)
                                            .child(ui_text(email)),
                                    ),
                            )
                            .child(self.ca_button(
                                format!("claude-account-edit-{id}"),
                                t("编辑", "Edit"),
                                colors.accent,
                                window,
                                cx,
                                move |this, _, cx| {
                                    this.account_page(Page::Edit, Some(id.clone()), &name, cx)
                                },
                            ))
                    }))
                    .child(paragraph(t(
                        "移除会删除已保存的账户副本。",
                        "Removing deletes the saved sign-in copy.",
                    )))
                    .child(self.ca_button(
                        "claude-manage-add",
                        t("＋ 添加账户", "＋ Add account"),
                        colors.accent,
                        window,
                        cx,
                        |this, _, cx| this.account_page(Page::Add, None, "", cx),
                    ));
            }
            Page::Add | Page::Reauth => {
                let reauth = ui.page == Page::Reauth;
                form = form
                    .child(heading(if let Some(account) = selected {
                        format!("{}「{}」", t("重新登录", "Sign in again "), account.name)
                    } else {
                        t("添加 Claude 账户", "Add a Claude account").into()
                    }))
                    .child(paragraph(if reauth {
                        t("请使用原账户重新授权。", "Authorize the original account.")
                    } else {
                        t(
                            "请在独立隐私窗口的 Claude 官方页面登录。",
                            "Sign in to the account you want to add on the official Claude page in a separate private window.",
                        )
                    }))
                    .child(self.ca_button(
                        "claude-start-login",
                        if reauth {
                            t("打开隐私窗口重新登录", "Open private window to sign in again")
                        } else {
                            t("打开独立隐私窗口", "Open private sign-in window")
                        },
                        AccountButtonStyle::Primary,
                        window,
                        cx,
                        move |this, _, cx| {
                            this.request_claude_account(
                                Action::Login { replace_id: reauth.then(|| id.clone()) },
                                cx,
                            );
                        },
                    ));
            }
            Page::Login => {
                form = form
                    .child(heading(
                        t("在独立窗口登录另一个账户", "Sign in in the separate window").into(),
                    ))
                    .child(paragraph(t(
                        "请在浏览器中完成授权，然后在这里粘贴完整授权码。",
                        "Authorize in your browser, then paste the complete code here.",
                    )))
                    .children((!state.login_code_submitted).then_some(input).flatten());
                if state.login_code_submitted {
                    form = form.child(paragraph(t(
                        "授权码已提交，正在核对账户…",
                        "Code submitted. Checking the account…",
                    )));
                } else {
                    form = form.child(self.ca_button(
                        "claude-submit-code",
                        t("提交授权码", "Submit code"),
                        AccountButtonStyle::Primary,
                        window,
                        cx,
                        |this, _, cx| this.submit_account_input(cx),
                    ));
                }
                form = form.child(self.ca_button(
                    "claude-cancel-login",
                    t("取消本次登录", "Cancel sign-in"),
                    colors.accent,
                    window,
                    cx,
                    |this, _, cx| this.request_claude_account(Action::CancelLogin, cx),
                ));
            }
            Page::Edit | Page::Draft | Page::Detected => {
                let account = match ui.page {
                    Page::Draft => state.draft.as_ref(),
                    Page::Detected => state.detected.as_ref(),
                    _ => selected,
                };
                let repairing = ui.page == Page::Draft && state.reauth_id.is_some();
                form = form
                    .child(heading(t("账户名称", "Account name").into()))
                    .children(account.map(|a| {
                        div()
                            .text_color(colors.muted)
                            .child(ui_text(a.email.clone()))
                    }))
                    .children((!repairing).then_some(input).flatten())
                    .child(self.ca_button(
                        "claude-save-name",
                        if repairing {
                            t("保存新登录", "Save renewed sign-in")
                        } else {
                            t("保存账户", "Save account")
                        },
                        AccountButtonStyle::Primary,
                        window,
                        cx,
                        |this, _, cx| this.submit_account_input(cx),
                    ));
                if ui.page == Page::Draft {
                    form = form.child(self.ca_button(
                        "claude-discard-login",
                        t("放弃本次登录", "Discard sign-in"),
                        colors.accent,
                        window,
                        cx,
                        |this, _, cx| this.request_claude_account(Action::CancelLogin, cx),
                    ));
                }
                if ui.page == Page::Edit {
                    let id = id.clone();
                    form = form.child(
                        div()
                            .flex()
                            .justify_between()
                            .child(self.ca_button(
                                "claude-edit-reauth",
                                t("重新登录", "Sign in again"),
                                colors.accent,
                                window,
                                cx,
                                move |this, _, cx| {
                                    this.account_page(Page::Reauth, Some(id.clone()), "", cx)
                                },
                            ))
                            .child(self.ca_button(
                                "claude-remove-account",
                                t("移除账户…", "Remove account…"),
                                rgba(0xc05a58ff),
                                window,
                                cx,
                                |this, _, cx| {
                                    this.account_page(
                                        Page::Remove,
                                        this.wiring.accounts.selected.clone(),
                                        "",
                                        cx,
                                    )
                                },
                            )),
                    );
                }
            }
            Page::Remove | Page::Scope | Page::Renewed => {
                let name = selected.map_or("", |a| a.name.as_str());
                let is_remove = ui.page == Page::Remove;
                let apply =
                    ui.page == Page::Renewed && state.current_id.as_deref() == Some(id.as_str());
                form = form.child(heading(if is_remove { format!("{}「{name}」？", t("移除", "Remove ")) }
                    else if apply { t("新登录已保存", "Renewed sign-in saved").into() }
                    else { format!("{}「{name}」", t("切换到", "Switch to ")) }))
                    .child(paragraph(if is_remove {
                        t("将删除保存的账户登录。下次添加需要重新登录。", "This deletes the saved sign-in. You will need to sign in to add it again.")
                    } else { t("共享默认登录的 Claude 实例都会受影响，包括应用外的终端和编辑器。现有任务继续运行。",
                        "Claude instances sharing the device default are affected, including external terminals and editors. Existing tasks keep running.") }));
                if !is_remove && !apply {
                    let check = if ui.remember { "☑" } else { "☐" };
                    form = form.child(self.ca_button(
                        "claude-remember-scope",
                        format!(
                            "{check} {}",
                            t(
                                "已了解范围，下次直接切换",
                                "Remember this scope and switch directly next time"
                            )
                        ),
                        colors.text,
                        window,
                        cx,
                        |this, _, cx| {
                            this.wiring.accounts.remember = !this.wiring.accounts.remember;
                            cx.notify();
                        },
                    ));
                }
                form = form.child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(7.))
                        .child(self.ca_button(
                            "claude-action-back",
                            t("暂不处理", "Not now"),
                            colors.accent,
                            window,
                            cx,
                            back,
                        ))
                        .child(self.ca_button(
                            "claude-confirm-action",
                            if is_remove {
                                t("确认移除", "Remove account")
                            } else if apply {
                                t("应用到本机默认登录", "Apply to device default")
                            } else {
                                t("立即切换", "Switch now")
                            },
                            if is_remove {
                                AccountButtonStyle::Destructive
                            } else {
                                AccountButtonStyle::Primary
                            },
                            window,
                            cx,
                            move |this, _, cx| {
                                let id = id.clone();
                                let action = if is_remove {
                                    Action::Remove { id }
                                } else if apply {
                                    Action::Reauth { id }
                                } else {
                                    Action::Switch {
                                        id,
                                        remember_scope: this.wiring.accounts.remember,
                                    }
                                };
                                this.request_claude_account(action, cx);
                            },
                        )),
                );
            }
            Page::List => {}
        }
        form
    }
}

fn account_input(
    text: &str,
    placeholder: &str,
    colors: Colors,
    cx: &mut Context<Workspace>,
) -> Entity<RenameInput> {
    cx.new(|cx| {
        let mut input = RenameInput::new(text.into(), cx);
        input.search_style = true;
        input.focus = input.focus.clone().tab_stop(true);
        input.placeholder = placeholder.into();
        input.placeholder_color = Some(colors.muted);
        input.text_color = Some(colors.text);
        input
    })
}

fn account_refresh_icon(color: Rgba) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let at = |x: f32, y: f32| bounds.origin + point(px(x * 0.6), px(y * 0.6));
            let mut path = PathBuilder::stroke(px(1.2));
            path.move_to(at(20., 7.));
            path.line_to(at(20., 12.));
            path.line_to(at(15., 12.));
            path.move_to(at(4., 17.));
            path.line_to(at(4., 12.));
            path.line_to(at(9., 12.));
            path.move_to(at(6.1, 6.1));
            path.arc_to(point(px(4.8), px(4.8)), px(0.), false, true, at(20., 12.));
            path.move_to(at(4., 12.));
            path.arc_to(
                point(px(4.8), px(4.8)),
                px(0.),
                false,
                false,
                at(17.9, 17.9),
            );
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(14.4))
    .flex_none()
}

fn account_avatar(index: usize, text: String, colors: Colors) -> Div {
    let (bg, fg) = colors.primary.unwrap_or(
        [
            (rgba(0xe9f1fcff), rgba(0x658fbeff)),
            (rgba(0xedf4edff), rgba(0x75917aff)),
            (rgba(0xf4eee6ff), rgba(0xa48660ff)),
        ][index % 3],
    );
    div()
        .size(px(30.))
        .flex_none()
        .rounded(px(8.))
        .bg(bg)
        .text_color(fg)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(ui_text(text))
}

fn account_quota(
    label: &'static str,
    window: Option<&UsageWindow>,
    locale: InterfaceLocale,
    colors: Colors,
) -> Div {
    let percent = window.map(|usage| 100. - usage.used.clamp(0., 100.));
    let tone = if let Some((_, danger)) = colors.danger {
        if percent.is_some_and(|value| value <= 10.) {
            danger
        } else {
            colors.accent
        }
    } else {
        match percent {
            Some(value) if value <= 0. => rgba(0xcf5856ff),
            Some(value) if value <= 10. => rgba(0xbe822aff),
            _ => rgba(0x526d91ff),
        }
    };
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .text_color(colors.muted)
        .text_size(px(11.))
        .line_height(px(17.))
        .child(
            div()
                .flex()
                .justify_between()
                .gap(px(5.))
                .child(ui_text(label))
                .child(
                    div()
                        .text_color(tone)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(ui_text(
                            percent.map_or_else(|| "—".into(), crate::ui_text::remaining_percent),
                        )),
                ),
        )
        .children(percent.map(|value| {
            let reset = window.and_then(UsageWindow::reset_timestamp);
            let reset_label = if reset.is_some_and(|reset| reset <= notification_now()) {
                locale.text("已到重置时间，待更新", "reset time passed; awaiting update")
            } else {
                locale.text("重置", "reset")
            };
            div()
                .flex()
                .flex_col()
                .gap(px(7.))
                .pt(px(7.))
                .child(
                    div()
                        .h(px(5.))
                        .rounded(px(4.))
                        .bg(colors.line)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(relative(value as f32 / 100.))
                                .rounded(px(4.))
                                .bg(if colors.primary.is_some() || value <= 10. {
                                    tone
                                } else {
                                    rgba(0x3284edff)
                                }),
                        ),
                )
                .child(
                    div()
                        .text_size(px(9.))
                        .line_height(px(14.))
                        .child(ui_text(format!(
                            "{} {reset_label}",
                            reset.map_or_else(|| "—".into(), account_date)
                        ))),
                )
        }))
}

fn account_date(timestamp: u64) -> String {
    let (date, time) = local_date_time(timestamp);
    format!("{date} {time}")
}

fn ca_notice(colors: Colors, title: &'static str, detail: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .p(px(10.))
        .rounded(px(8.))
        .bg(colors.active)
        .border_1()
        .border_color(colors.active_border)
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(ui_text(title)),
        )
        .child(div().text_color(colors.muted).child(ui_text(detail.into())))
}

fn account_error(locale: InterfaceLocale, error: &str) -> &'static str {
    let (zh, en) = match error {
        "engine-missing" => (
            "账户切换组件尚未就绪。开发版请运行 pnpm accounts:setup；正式版请重新安装完整应用。",
            "The account component is missing. In development, run pnpm accounts:setup; otherwise reinstall the full app.",
        ),
        "engine-version" => (
            "账户组件版本不匹配，请更新完整应用。",
            "The account engine version does not match. Update the full app.",
        ),
        "network" => (
            "网络暂时没有响应，请稍后重试。",
            "The network did not respond. Try again shortly.",
        ),
        "login-required" => (
            "登录已失效，请重新登录这个账户。",
            "Sign in to this account again.",
        ),
        "login-timeout" => (
            "登录等待已结束。你可以重新打开登录流程。",
            "Sign-in timed out. Start again when ready.",
        ),
        "login-code-invalid" => (
            "请粘贴浏览器提供的完整授权码（包含 # 后面的部分）。",
            "Paste the complete authorization code, including the part after #.",
        ),
        "login-ended" => (
            "这次登录已结束，请重新打开登录流程并获取新的授权码。",
            "This sign-in has ended. Start again to get a new authorization code.",
        ),
        "login-failed" => (
            "登录尚未完成，请重试并在浏览器中完成授权。",
            "Sign-in did not finish. Try again and complete it in your browser.",
        ),
        "browser-closed" => (
            "登录窗口已关闭。可以重新开始本次登录。",
            "The sign-in window was closed. Try signing in again.",
        ),
        "browser-missing" if cfg!(target_os = "windows") => (
            "账户登录需要 Chrome 或 Edge。安装其中一个后重试。",
            "Install Chrome or Edge to add an account in an isolated window.",
        ),
        "browser-missing" => (
            "账户登录需要 Chrome、Edge 或 Brave。安装其中一个后重试。",
            "Install Chrome, Edge or Brave to add an account in an isolated window.",
        ),
        "cli-missing" => (
            "请先安装 Claude Code，再登录账户。",
            "Install Claude Code before adding an account.",
        ),
        "storage" => (
            "账户偏好保存失败，请检查磁盘空间后重试。",
            "Preferences were not saved. Check disk space and retry.",
        ),
        "keychain" => (
            "请解锁系统钥匙串，并允许账户组件访问后重试。",
            "Unlock the system keychain and allow access, then retry.",
        ),
        "busy" => (
            "登录或会话配置正在更新，请稍后重试。",
            "Sign-in or session configuration is being updated. Retry shortly.",
        ),
        "identity" => (
            "登录的账户与选择的账户不一致，请核对后重新登录。",
            "The signed-in identity differs from the selected account. Check it and sign in again.",
        ),
        "conflict" => (
            "账户状态已在别处更新，请刷新后重新选择。",
            "Accounts changed elsewhere. Refresh and select again.",
        ),
        "invalid" => (
            "请检查名称和所选账户。",
            "Check the name and selected account.",
        ),
        "unsupported" => (
            "当前使用自定义 Claude 配置。请使用默认配置启动 Matou 后切换本机账户。",
            "Launch Matou with the default Claude profile to switch the device account.",
        ),
        "switch-failed" => (
            "默认账户尚未确认切换成功，请刷新后重试。",
            "The default-account change is not confirmed. Refresh and retry.",
        ),
        "recovery-required" => (
            "上次操作需要检查。请刷新账户状态后继续。",
            "The previous operation needs checking. Refresh before continuing.",
        ),
        "runtime" => (
            "正在连接会话服务，请稍后重试。",
            "Connecting to the session service. Retry shortly.",
        ),
        _ => (
            "账户组件未完成本次操作。请刷新状态；若仍提示登录失效，请重新登录。",
            "Refresh the account status and try again. Sign in again if the account requires it.",
        ),
    };
    locale.text(zh, en)
}
