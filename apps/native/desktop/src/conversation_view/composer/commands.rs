//! The provider owns its slash list. This view joins it with this card's
//! live actions without copying a command list or granting execution by name.
use super::*;
use crate::conversation_style::ConversationStyle;
use crate::conversation_view::AgentCardAction;
use matou_native_runtime::protocol::{CommandItem, CommandMenu, PanelInput, PanelKey, PanelState};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Commands {
    panel: Option<(u64, PanelState)>,
    pending: bool,
    sequence: u64,
    latest: u64,
    pub(super) reading: bool,
    pub(super) failed: bool,
    rows: Vec<CommandItem>,
    // Position and first continuous appearance of this exact command.
    by_name: HashMap<String, (usize, u64)>,
}

impl Commands {
    pub(super) fn accept(&mut self, sequence: u64, menu: CommandMenu) -> bool {
        if sequence < self.latest {
            return false;
        }
        self.latest = sequence;
        self.reading = matches!(menu, CommandMenu::Reading | CommandMenu::Partial(_));
        self.failed = matches!(menu, CommandMenu::Unavailable);
        if matches!(menu, CommandMenu::Reading) {
            return false;
        }
        self.sequence = sequence;
        let rows = match menu {
            CommandMenu::Ready(rows) | CommandMenu::Partial(rows) => rows,
            _ => vec![],
        };
        // A background refresh must not invalidate an already-open panel.
        // Removed, replaced or reintroduced items still require a new choice.
        self.by_name = rows
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let since = self
                    .by_name
                    .get(&item.name)
                    .filter(|(index, _)| self.rows.get(*index) == Some(item))
                    .map_or(sequence, |(_, since)| *since);
                (item.name.clone(), (i, since))
            })
            .collect();
        self.rows = rows;
        true
    }

    pub(super) fn needs_load(&self) -> bool {
        !self.reading && !self.failed && self.sequence == 0
    }
    pub(super) fn ready(&self) -> bool {
        !self.rows.is_empty()
    }
    pub(super) fn rank(&self, name: &str) -> usize {
        self.by_name.get(name).map_or(usize::MAX, |(i, _)| *i)
    }
    pub(super) fn can_open_panel(&self, name: &str) -> bool {
        self.rows.get(self.rank(name)).is_some_and(|row| row.panel)
    }
    pub(super) fn has_session_action(
        &self,
        provider: ProviderId,
        name: &str,
        locale: InterfaceLocale,
    ) -> bool {
        self.by_name.contains_key(name)
            && (self.rows[self.rank(name)].panel
                || name=="reload-skills" && provider==ProviderId::Claude
                || matches!(name,"open"|"ide"|"projects"|"workspace"|"artifact")
                || matches!(name,"clear"|"side"|"btw"|"rewind"|"restart"|"reload")
                || card_action(name, locale).is_some()
                || matches!(
                    name,
                    "status" | "usage-limits" | "credits" | "statusline" | "session" | "stats" | "limits"
                        | "config" | "settings" | "provider" | "providers" | "setup"
                        | "login" | "logout" | "auth" | "account"
                        | "diagnostics" | "doctor" | "warnings"
                        | "help"
                        | "context"
                        | "usage"
                        | "skills"
                        | "cost"
                        | "tokens"
                        | "pwd"
                        | "copy"
                        | "effort"
                        | "model"
                        | "mention"
                        | "tasks"
                        | "jobs"
                        | "ps"
                        | "trace"
                        | "subagents"
                        | "list-agents"
                        | "raw"
                )
                || name == "vim" && matches!(provider, ProviderId::Codex | ProviderId::Dsh)
                || name == "fast" && provider == ProviderId::Codex
                || name == "agents" && matches!(provider, ProviderId::Codex | ProviderId::Dsh))
    }
    pub(super) fn includes(&self, e: &Entry) -> bool {
        self.by_name.contains_key(&e.native)
            || !e.exact_only
                && matches!(
                    e.id.as_str(),
                    "acp-usage"
                        | "acp-plan"
                        | "acp-compact"
                        | "claude-plugins"
                        | "native-goal"
                        | "dsh-goal"
                        | "dsh-feedback"
                        | "local-terminal"
                )
    }
}

impl Composer {
    pub(super) fn close_panel(&mut self) {
        self.commands.pending = false;
        if let Some((request_id, _)) = self.commands.panel.take()
            && let Some(c) = &self.catalog
            && let Some(send) = &self.request
        {
            send(ComposerRequest::CommandPanel {
                scope: c.scope,
                request_id,
                input: PanelInput::Close,
            });
        }
    }

    fn panel_action(&mut self, locale: InterfaceLocale, key: PanelKey) {
        let Some((request_id, PanelState::Ready(page))) = &self.commands.panel else {
            return;
        };
        if self.commands.pending {
            return;
        }
        let Some(c) = &self.catalog else { return };
        let req = ComposerRequest::CommandPanel {
            scope: c.scope,
            request_id: *request_id,
            input: PanelInput::Press {
                revision: page.revision,
                key,
            },
        };
        self.commands.pending = self.dispatch(locale, req);
        if !self.commands.pending {
            self.close();
        }
    }

    pub(super) fn receive_panel(&mut self, scope: u64, id: u64, state: PanelState) -> bool {
        if !matches!(&self.menu,Some(Menu::CommandPanel(k)) if k.scope==scope)
            || !self
                .commands
                .panel
                .as_ref()
                .is_some_and(|(expected, _)| *expected == id)
        {
            return false;
        }
        self.commands.pending = false;
        if state == PanelState::Closed {
            self.commands.panel = None;
            self.close();
        } else {
            self.commands.panel = Some((id, state));
            self.reveal_active.set(true);
        }
        true
    }

    pub(super) fn request_commands(&mut self) {
        // Without a mounted card there is no project-owned CLI to query.
        if self.card.is_none() {
            return;
        }
        let Some(c) = self
            .catalog
            .as_ref()
            .filter(|c| c.scope != 0 && c.status == Status::Ready)
        else {
            return;
        };
        if !self.commands.reading
            && self
                .request
                .as_ref()
                .is_some_and(|send| send(ComposerRequest::RefreshCommands { scope: c.scope }))
        {
            self.commands.reading = true;
            self.commands.failed = false;
        }
    }

    pub(super) fn project_commands(&mut self, locale: InterfaceLocale) {
        let Some(c) = self.catalog.as_mut() else {
            return;
        };
        if !self.commands.ready() {
            return;
        }
        c.entries.retain(|e| e.id != "codex-feedback");
        // A typed provider action (including an explicitly disabled one)
        // takes precedence over its display metadata. Never turn an
        // ambiguous skill into a generic command.
        let mut occupied = std::collections::HashSet::new();
        // An asynchronous announcement can outlive the project entry in
        // the original CLI. Drop stale non-dollar skills at the projection
        // boundary. The runtime still rechecks the file before each send.
        if !c.dollar {
            c.entries
                .retain(|e| e.kind != Kind::Skill || self.commands.by_name.contains_key(&e.native));
        }
        // Some clients expose /permission, others /permissions. Follow
        // the spelling on this connection and keep the shield's real action.
        for e in c.entries.iter_mut().filter(|e| e.id == "permission") {
            let alternative = if e.native == "permission" {
                "permissions"
            } else {
                "permission"
            };
            if !self.commands.by_name.contains_key(&e.native)
                && self.commands.by_name.contains_key(alternative)
            {
                e.aliases = vec![std::mem::replace(&mut e.native, alternative.to_owned())];
            }
        }
        let typed = c
            .entries
            .iter()
            .filter(|e| e.id != "card-action" && e.id != "discovered" && e.id != "local-copy" && e.kind != Kind::Skill)
            .map(|e| e.native.clone())
            .collect::<std::collections::HashSet<_>>();
        if !c.dollar {
            c.entries
                .retain(|e| e.id != "discovered" || !typed.contains(&e.native));
        }
        let native_copy = self.commands.by_name.contains_key("copy")
            && !c
                .entries
                .iter()
                .any(|e| e.native == "copy" && e.id != "local-copy");
        for row in &mut c.entries {
            // Local card actions live in the plus menu only. They never
            // reserve a provider name or conceal a skill with the same name.
            if row.id == "card-action" {continue;}
            if row.id == "local-copy" {
                row.native = if native_copy {
                    "copy".into()
                } else {
                    row.label.clone()
                };
            }
            if matches!(
                row.id.as_str(),
                "model-value" | "effort-value" | "speed-value" | "permission-value"
            ) {
                continue;
            }
            if c.dollar && row.kind == Kind::Skill {
                continue;
            }
            if let Some(item) = self.commands.rows.get(self.commands.rank(&row.native)) {
                occupied.insert(row.native.clone());
                if row.detail.is_empty() {
                    row.detail = item.description.clone();
                }
                if row.id == "discovered" {
                    row.exact_only = false;
                }
            }
        }
        let effort = c.entries.iter().any(|e| e.id == "effort-value");
        for item in &self.commands.rows {
            if occupied.contains(&item.name) {
                continue;
            }
            if c.provider == ProviderId::Codex
                && item.name == "feedback"
                && !self.commands.reading
                && let Some(scope) = &c.control.codex_feedback
            {
                c.entries.push(Entry {
                    id: "codex-feedback".into(),
                    native: item.name.clone(),
                    version: scope.clone(),
                    source: "feedback/upload".into(),
                    label: locale
                        .text("向 Codex 反馈问题", "Report a Codex issue")
                        .into(),
                    detail: locale
                        .text("先核对内容和日志范围", "Review before sending")
                        .into(),
                    aliases: vec![],
                    kind: Kind::Command(Args::Optional),
                    disabled: None,
                    exact_only: false,
                });
                continue;
            }
            let label = match item.name.as_str() {
                "help" => locale.text("指令帮助", "Help"),
                "skills" => locale.text("技能与插件", "Skills"),
                "context" => locale.text("上下文", "Context"),
                "status" | "session" | "stats" => locale.text("会话状态", "Status"),
                "statusline" => locale.text("底栏显示","Status bar"),
                "usage-limits" | "credits" | "limits" => locale.text("账号额度","Account limits"),
                "provider" | "providers" | "setup" => locale.text("服务商与模型","Providers and models"),
                "diagnostics" | "warnings" | "doctor" => locale.text("连接诊断","Diagnostics"),
                "login" | "auth" | "account"=>locale.text("账号与登录范围","Account and sign-in scope"),
                "logout"=>locale.text("退出账号的影响","Sign-out scope"),
                "usage" | "cost" => locale.text("用量", "Usage"),
                "theme" => locale.text("终端主题", "Terminal theme"),
                "changelog" => locale.text("更新日志", "Changelog"),
                "memories" => locale.text("记忆设置", "Memory settings"),
                "keybindings" | "keymap" => locale.text("快捷键", "Keyboard shortcuts"),
                "copy" => locale.text("复制上条回复", "Copy last reply"),
                "effort" => locale.text("推理等级", "Effort"),
                "config" | "settings" => locale.text("设置", "Settings"),
                "hooks" => locale.text("钩子", "Hooks"),
                "plugins" | "plugin" => locale.text("插件", "Plugins"),
                "new" => locale.text("新建会话", "New session"),
                "clear" => locale.text("清空上下文", "Start fresh"),
                "model" => locale.text("模型", "Model"),
                "permissions" | "permission" => locale.text("权限", "Permissions"),
                "mention" => locale.text("引用文件", "Mention a file"),
                "trace" => locale.text("会话时间线", "Session timeline"),
                "raw" => locale.text("点击复制消息原文", "Copy a raw message"),
                "tasks" | "jobs" | "ps" => locale.text("后台任务", "Background jobs"),
                "fast" => locale.text("快速模式", "Fast mode"),
                "vim" => locale.text("切换 Vim 键位", "Toggle Vim editing"),
                "rename" => locale.text("重命名", "Rename"),
                "side" | "btw" => locale.text("临时旁聊", "Side chat"),
                "reload-skills" => locale.text("重新加载技能","Reload skills"),
                "restart" | "reload" => locale.text("重新连接会话","Reconnect"),
                "rewind" => locale.text("从历史消息编辑", "Edit earlier message"),
                "fork" | "branch" => locale.text("创建分支", "Fork"),
                "open" | "artifact" => locale.text("预览项目文件","View project files"),
                "ide" => locale.text("在编辑器中打开","Open in editor"),
                "workspace" | "projects" => locale.text("项目目录","Project folders"),
                "worktree" => locale.text("新工作树", "New worktree"),
                "pwd" => locale.text("工作目录", "Directory"),
                "archive" => locale.text("归档会话", "Archive session"),
                "exit" | "quit" | "q" => locale.text("结束会话", "Close session"),
                "resume" => locale.text("恢复会话", "Resume session"),
                _ => &item.name,
            };
            let available = self
                .commands
                .has_session_action(c.provider, &item.name, locale)
                && match item.name.as_str() {
                    "mention" => c.references,
                    "effort" => effort,
                    "fast" => {
                        c.control.confirmed_speed.is_some() && c.control.expected_turn.is_none()
                    }
                    // Only the typed reply action may copy from the live card.
                    "copy" => false,
                    _ => true,
                };
            let disabled = (!available).then(|| {
                match item.name.as_str() {
                    "feedback" if c.provider == ProviderId::Codex => locale.text(
                        "仅支持已开始对话且空闲的标准 Codex 连接",
                        "Requires an idle thread on a direct Codex connection",
                    ),
                    "update" | "migrate" => {
                        locale.text("运行中无法更新或重启", "Unavailable during the session")
                    }
                    "permission" | "permissions" => {
                        locale.text("尚未确认当前权限", "Current permissions unverified")
                    }
                    "effort" => locale.text("当前模型未提供等级", "No levels for this model"),
                    "fast" if c.control.expected_turn.is_some() => {
                        locale.text("请先完成当前任务", "Finish the turn first")
                    }
                    "fast" => {
                        locale.text("当前模型未提供速度选项", "No speed options for this model")
                    }
                    _ => locale.text("会话界面暂未接入", "Not available in conversation view"),
                }
                .to_string()
            });
            c.entries.push(Entry {
                id: "agent-panel".into(),
                source: format!("menu:{}", item.name),
                version: self.commands.by_name[&item.name].1.to_string(),
                native: item.name.clone(),
                label: label.into(),
                detail: item.description.clone(),
                aliases: vec![],
                kind: Kind::Command(Args::None),
                disabled,
                exact_only: false,
            });
        }
        if let Some(Menu::CommandPanel(k)) = &self.menu
            && self.commands.panel.is_none()
            && k.scope == c.scope
            && k.connection == c.connection
            && k.source == "menu:model"
            && c.entries.iter().any(|e| e.id == "model-value")
        {
            self.menu = Some(Menu::Models);
            self.active = 0;
        }
    }
}

fn card_action(name: &str, locale: InterfaceLocale) -> Option<(AgentCardAction, &'static str)> {
    use AgentCardAction::*;
    Some(match name {
        "rename" => (Rename, locale.text("重命名当前会话", "Rename session")),
        "resume" => (Resume, locale.text("选择历史会话", "Browse sessions")),
        "fork" | "branch" => (Fork, locale.text("从这里创建分支", "Fork this session")),
        "worktree" => (
            Worktree,
            locale.text("在新工作树创建分支", "Fork to a new worktree"),
        ),
        "new" => (
            New,
            locale.text("用同一个 Agent 新建会话", "New session with this agent"),
        ),
        "exit" | "quit" | "q" => (Close, locale.text("关闭当前会话", "Close session")),
        _ => return None,
    })
}

impl ConversationView {
    fn apply_card_action(&mut self, key: &Key, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.locked() {
            return false;
        }
        let Some(action) = self
            .composer
            .lookup(key)
            .and_then(|e| card_action(&e.native, self.strip_locale))
        else {
            return false;
        };
        let Some(callback) = self.agent_card_action.clone() else {
            return false;
        };
        self.composer.close();
        callback(action.0, w, cx);
        cx.notify();
        true
    }

    pub(super) fn open_agent_panel(&mut self, key: Key, cx: &mut Context<Self>) {
        self.composer.activity_filter = Default::default();
        let Some(entry) = self.composer.lookup(&key) else {
            return;
        };
        let name = entry.native.clone();
        let live = self
            .composer
            .commands
            .rows
            .get(self.composer.commands.rank(&name))
            .is_some_and(|cmd| cmd.panel);
        let draft = self.input.draft.read(cx);
        let token = match &self.composer.menu {
            Some(Menu::Token(range)) if range.start == 0 && range.end == draft.text.len() => {
                Some(range.clone())
            }
            _ if draft.text == format!("/{name}") => Some(0..draft.text.len()),
            _ => None,
        };
        let has_efforts = self
            .composer
            .catalog
            .as_ref()
            .is_some_and(|c| c.entries.iter().any(|e| e.id == "effort-value"));
        let mention =
            name == "mention" && self.composer.catalog.as_ref().is_some_and(|c| c.references);
        self.composer.close();
        if let Some(range) = token {
            self.composer.selected = None;
            self.composer.restored = None;
            self.input.draft.update(cx, |e, cx| {
                e.complete_word(range, if mention { "@" } else { "" }, cx)
            });
            if mention {
                self.composer.menu = Some(Menu::Token(0..1));
                self.sync_composer_draft(cx);
                cx.notify();
                return;
            }
        }
        if !live && self.direct_history_command(&name,cx) {
            return;
        }
        self.composer.feedback = None;
        if live {
            let request_id = super::events::sequence();
            let input = PanelInput::Open {
                name,
                sequence: self.composer.commands.sequence,
            };
            if self.composer.dispatch(
                self.strip_locale,
                ComposerRequest::CommandPanel {
                    scope: key.scope,
                    request_id,
                    input,
                },
            ) {
                self.composer.commands.panel = Some((request_id, PanelState::Loading));
                self.composer.menu = Some(Menu::CommandPanel(key));
            }
        } else if name == "model" {
            self.composer.menu = Some(Menu::CommandPanel(key.clone()));
            self.composer
                .dispatch(self.strip_locale, ComposerRequest::Refresh(key.scope));
        } else if name == "vim" {
            self.composer.vim.toggle();
        } else if name == "fast"
            && self
                .composer
                .catalog
                .as_ref()
                .is_some_and(|c| c.control.confirmed_speed.is_some())
        {
            self.composer.menu = Some(Menu::Speeds);
            let selected = self
                .composer
                .rows("", cx)
                .iter()
                .position(|&i| self.composer.entry(i).disabled.is_some())
                .unwrap_or(0);
            self.composer.activate(selected);
        } else if name == "effort" && has_efforts {
            self.composer.menu = Some(Menu::Efforts);
        } else {
            self.composer.menu = Some(Menu::CommandPanel(key));
        }
        cx.notify();
    }

    fn panel_shortcut(e: &KeyDownEvent) -> Option<PanelKey> {
        use matou_native_runtime::protocol::ShortcutKey::*;
        let modifiers = e.keystroke.modifiers;
        if modifiers.platform || e.is_held {
            return None;
        }
        let key = match e.keystroke.key.as_str() {
            "space" => Space,
            "tab" => Tab,
            "up" => Up,
            "down" => Down,
            "left" => Left,
            "right" => Right,
            "home" => Home,
            "end" => End,
            "delete" => Delete,
            s if s.len() == 1 && s.is_ascii() => Character(s.chars().next()?),
            s => Function(
                s.strip_prefix('f')?
                    .parse()
                    .ok()
                    .filter(|n| (1..=12).contains(n))?,
            ),
        };
        Some(PanelKey::Shortcut {
            key,
            control: modifiers.control,
            alt: modifiers.alt,
            shift: modifiers.shift,
        })
    }

    pub(super) fn agent_panel_key(
        &mut self,
        e: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = e.keystroke.key.as_str();
        if let Some((_, PanelState::Ready(page))) = &self.composer.commands.panel
            && page.capture
        {
            if key == "escape" {
                self.composer
                    .panel_action(self.strip_locale, PanelKey::Back);
            } else if let Some(input) = Self::panel_shortcut(e) {
                self.composer.panel_action(self.strip_locale, input);
            }
        } else if key == "escape" {
            self.composer.close();
            w.focus(&self.input.focus);
        } else if key == "enter"
            && matches!(
                self.composer.commands.panel,
                Some((
                    _,
                    PanelState::Changed | PanelState::Expired | PanelState::Unavailable
                ))
            )
        {
            if let Some(Menu::CommandPanel(k)) = self.composer.menu.clone() {
                self.open_agent_panel(k, cx);
            }
        } else if self.composer.commands.panel.is_some() {
            let action = match key {
                "enter" => Some(PanelKey::Choose),
                "up" => Some(PanelKey::Up),
                "down" => Some(PanelKey::Down),
                "left" => Some(PanelKey::Left),
                "right" => Some(PanelKey::Right),
                "tab" => Some(PanelKey::Tab),
                "space" => Some(PanelKey::Space),
                "backspace" => Some(PanelKey::Back),
                _ => None,
            };
            if let Some(action) = action {
                self.composer.panel_action(self.strip_locale, action);
            } else if !e.keystroke.modifiers.platform && !e.keystroke.modifiers.control {
                self.composer.close();
                return false;
            }
        } else if key == "enter" {
            if let Some(Menu::CommandPanel(k)) = self.composer.menu.clone() {
                self.apply_card_action(&k, w, cx);
            }
        } else if !matches!(key, "enter" | "tab" | "up" | "down" | "left" | "right") {
            self.composer.close();
            return false;
        }
        w.prevent_default();
        cx.stop_propagation();
        cx.notify();
        true
    }

    pub(super) fn agent_panel(
        &self,
        key: &Key,
        position: Placement,
        frame: Div,
        border: Div,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = self.strip_locale;
        let st = ConversationStyle::resolve(&self.skin);
        let height = match position {
            Placement::Popup(h) => h,
            _ => (f32::from(self.list.viewport_bounds().size.height) + 92.).max(96.),
        };
        let entry = self.composer.lookup(key);
        let panel = self.composer.commands.panel.as_ref().map(|(_, s)| s);
        let title = entry
            .map(|e| format!("/{}", e.native))
            .unwrap_or_else(|| locale.text("指令已变化", "Command changed").into());
        let title = match panel {
            Some(PanelState::Ready(page)) => format!("{title}  ·  {}", page.title),
            _ => title,
        };
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .h(px(36.))
            .px(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(
                div()
                    .id("close-command-panel")
                    .rounded(px(8.))
                    .px(px(7.))
                    .py(px(3.))
                    .text_color(rgba(st.secondary))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(st.hover)))
                    .child(locale.text("返回", "Back"))
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.composer.close();
                        w.focus(&v.input.focus);
                        cx.notify();
                    })),
            );
        let mut rows = div()
            .id("command-panel-rows")
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.composer.scroll)
            .flex()
            .flex_col()
            .gap(px(6.))
            .px(px(12.))
            .pb(px(12.));
        if let Some(state) = panel {
            let mut body = border.max_h(px(height)).child(bar);
            match state {
                PanelState::Ready(page) => {
                    let note=match entry.map(|e|e.native.as_str()){
                        Some("theme"|"keymap"|"keybindings"|"tui"|"statusline")=>Some(locale.text(
                            "原客户端的终端偏好，不改变码头外观和快捷键。","CLI settings. Matou appearance and shortcuts stay unchanged.")),
                        Some("plugin"|"plugins"|"mcp"|"hooks")=>Some(locale.text(
                            "由当前 Agent 管理。变更后请核对本卡连接，必要时重连。","Managed by this agent. Verify connections after changes and reconnect if needed.")),
                        Some("autocompact"|"output-style"|"settings"|"config")=>Some(locale.text(
                            "当前 Agent 的配置，可能同时影响使用相同配置的会话。","Agent settings may affect other sessions sharing this configuration.")),
                        _=>None,
                    };
                    if let Some(label) = note {
                        rows = rows.child(
                            div()
                                .flex_none()
                                .text_size(px(12.))
                                .line_height(px(17.))
                                .text_color(rgba(st.secondary))
                                .child(label),
                        );
                    }
                    if page.capture {
                        rows = rows.child(
                            div()
                                .flex_none()
                                .px(px(8.))
                                .py(px(8.))
                                .rounded(px(8.))
                                .bg(rgba(st.hover))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(locale.text(
                                    "请按新的快捷键，Esc 取消",
                                    "Press the new shortcut. Esc to cancel.",
                                )),
                        );
                    }
                    for (i, row) in page.rows.iter().enumerate() {
                        let focused = page.focus == Some(i);
                        let active = focused && row.choice;
                        let target = if active {
                            PanelKey::Choose
                        } else {
                            PanelKey::Focus(i)
                        };
                        let highlight = if active { st.text } else { st.secondary };
                        rows = rows.child(
                            div()
                                .id(("command-option", i))
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .rounded(px(8.))
                                .px(px(8.))
                                .py(px(5.))
                                .when(active, |row| {
                                    row.bg(rgba(st.hover)).font_weight(FontWeight::SEMIBOLD)
                                })
                                .when(row.choice, |row| {
                                    row.cursor_pointer()
                                        .hover(|s| s.bg(rgba(st.hover)))
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            v.composer.panel_action(v.strip_locale, target);
                                            cx.notify();
                                        }))
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_color(rgba(highlight))
                                        .child(row.label.clone()),
                                )
                                .when(row.current, |el| el.child(div().flex_none().child("✓"))),
                        );
                    }
                    if self.composer.reveal_active.take()
                        && let Some(i) = page.focus
                    {
                        self.composer.scroll.scroll_to_item(i);
                    }
                    body = body.child(rows);
                    let mut footer = div()
                        .flex()
                        .items_center()
                        .flex_none()
                        .gap(px(5.))
                        .h(px(34.))
                        .px(px(12.))
                        .text_size(px(12.))
                        .text_color(rgba(st.secondary));
                    let hint = if self.composer.commands.pending {
                        locale.text("更新中…", "Updating…")
                    } else if page.capture && key.source == "menu:keymap" {
                        locale.text("录入后保存到 Codex", "Saved directly to Codex")
                    } else if page.capture && page.hint.is_empty() {
                        locale.text("正在录入…", "Recording…")
                    } else if page.focus.is_none() && page.hint.is_empty() {
                        locale.text("Esc 返回", "Esc to close")
                    } else if key.source == "menu:output-style" {
                        locale.text("保存到此项目", "Save to project")
                    } else if page.hint.is_empty() {
                        locale.text("↑↓ 选择 · Enter 确认", "↑↓ Select · Enter Apply")
                    } else {
                        page.hint.as_str()
                    };
                    footer =
                        footer.child(div().flex_1().min_w_0().truncate().child(hint.to_owned()));
                    for (i, (label, action)) in [
                        (locale.text("上一级", "Back"), PanelKey::Back),
                        (locale.text("确认", "Select"), PanelKey::Choose),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        if page.focus.is_none() && action == PanelKey::Choose {
                            continue;
                        }
                        footer = footer.child(
                            div()
                                .id(("command-panel-action", i))
                                .px(px(7.))
                                .py(px(3.))
                                .rounded(px(7.))
                                .flex_none()
                                .cursor_pointer()
                                .hover(|s| s.bg(rgba(st.hover)))
                                .text_color(rgba(st.text))
                                .child(label)
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.composer.panel_action(v.strip_locale, action);
                                    cx.notify();
                                })),
                        );
                    }
                    body = body.child(footer);
                }
                _ => {
                    let text = match state {
                        PanelState::Loading => {
                            locale.text("正在读取当前 Agent 的设置…", "Reading agent settings…")
                        }
                        PanelState::Changed => locale.text(
                            "选项已变化，本次操作未执行。",
                            "Options changed. No action was taken.",
                        ),
                        PanelState::Expired => locale.text(
                            "面板闲置超过两分钟，已断开连接。",
                            "Panel disconnected after two minutes of inactivity.",
                        ),
                        _ => locale.text("暂时无法读取这个面板。", "Could not read this panel."),
                    };
                    rows = rows.child(div().text_color(rgba(st.secondary)).child(text));
                    if entry.is_some() && !matches!(state, PanelState::Loading) {
                        let command = key.clone();
                        rows = rows.child(
                            div()
                                .id("reopen-command-panel")
                                .cursor_pointer()
                                .px(px(8.))
                                .py(px(6.))
                                .rounded(px(8.))
                                .hover(|s| s.bg(rgba(st.hover)))
                                .child(locale.text("重新打开 · Enter", "Reopen · Enter"))
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.open_agent_panel(command.clone(), cx)
                                })),
                        );
                    }
                    body = body.child(rows);
                }
            }
            return frame.child(body).into_any_element();
        }
        if let Some(e) = entry {
            let catalog = self.composer.catalog.as_ref().unwrap();
            let controls = &catalog.control;
            let detail = |s: String| {
                div()
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(rgba(st.secondary))
                    .child(s)
            };
            if !e.detail.is_empty() {
                rows = rows.child(detail(e.detail.clone()));
            }
            match e.native.as_str() {
                "tasks" | "jobs" | "ps" | "trace" | "subagents" | "list-agents" => {
                    rows = self.session_activity(rows, &e.native, cx);
                }
                "agents" if matches!(catalog.provider, ProviderId::Codex | ProviderId::Dsh) => {
                    rows = self.session_activity(rows, "agents", cx);
                }
                "raw" => {
                    let mut count = 0;
                    for (i, (_, text)) in self.loaded_chat_text().enumerate() {
                        count += 1;
                        let raw = text.into_owned();
                        rows = rows.child(
                            div()
                                .id(("raw-message", i))
                                .flex_none()
                                .rounded(px(8.))
                                .px(px(9.))
                                .py(px(6.))
                                .hover(|s| s.bg(rgba(st.hover)))
                                .cursor_pointer()
                                .child(raw.clone())
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(raw.clone()));
                                    v.composer.close();
                                    v.composer.feedback = Some(
                                        v.strip_locale
                                            .text("已复制消息原文", "Copied the original message")
                                            .into(),
                                    );
                                    cx.notify();
                                })),
                        );
                    }
                    if count == 0 {
                        rows =
                            rows.child(detail(locale.text("还没有消息", "No messages yet").into()));
                    }
                }
                "status" | "context" | "usage" | "cost" | "tokens" | "pwd" => {
                    let status = e.native == "status";
                    if (status || e.native == "pwd")
                        && let Some(path) = &self.agent_directory
                    {
                        rows = rows.child(div().flex_none().child(path.clone()));
                    }
                    if e.native != "pwd"
                        && let Some(usage) = self.usage
                    {
                        let value = match usage {
                            crate::conversation_input::Usage::Tokens(input, output) => format!(
                                "{} {input}  ·  {} {output} tok",
                                locale.text("输入", "Input"),
                                locale.text("输出", "Output")
                            ),
                            crate::conversation_input::Usage::Context(used, total) => {
                                format!("{} {used} / {total} tok", locale.text("上下文", "Context"))
                            }
                        };
                        rows = rows.child(div().flex_none().child(value));
                    }
                    if !status && e.native != "pwd" && self.usage.is_none() {
                        rows = rows.child(detail(
                            locale
                                .text("当前会话还没有用量回执", "No usage reported yet")
                                .into(),
                        ));
                    }
                    if e.native == "cost" {
                        rows = rows.child(detail(
                            locale
                                .text("当前会话未返回费用金额", "No cost amount reported")
                                .into(),
                        ));
                    }
                    if status && let Some(model) = &controls.model {
                        rows = rows.child(div().flex_none().child(model.clone()));
                    }
                    if status && let Some(policy) = &controls.permission {
                        rows = rows.child(div().flex_none().child(policy.clone()));
                    }
                    if status && let Some(policy) = &controls.permission_detail {
                        rows = rows.child(detail(policy.clone()));
                    }
                }
                name if card_action(name, locale).is_some() && self.agent_card_action.is_some() => {
                    let (action, label) = card_action(name, locale).unwrap();
                    if action == AgentCardAction::New {
                        rows = rows.child(detail(
                            locale
                                .text(
                                    "保留当前会话，在同一工作目录打开新卡片。",
                                    "Keep this session and open a new card in the same directory.",
                                )
                                .into(),
                        ));
                    }
                    let key = key.clone();
                    rows = rows.child(
                        div()
                            .id("agent-card-action")
                            .flex_none()
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(8.))
                            .bg(rgba(st.hover))
                            .cursor_pointer()
                            .child(label)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.apply_card_action(&key, w, cx);
                            })),
                    );
                }
                "model" => {
                    if let Some(model) = controls.model.as_deref().filter(|s| !s.is_empty()) {
                        rows = rows.child(div().flex_none().child(model.to_owned()));
                    }
                    rows = rows.child(detail(
                        locale
                            .text(
                                "正在核对当前会话可用的模型。没有返回列表时，可以重新读取。",
                                "Checking this session’s models. Retry if no list arrives.",
                            )
                            .into(),
                    ));
                    let scope = key.scope;
                    rows = rows.child(
                        div()
                            .id("refresh-session-models")
                            .flex_none()
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(8.))
                            .bg(rgba(st.hover))
                            .cursor_pointer()
                            .child(locale.text("重新读取模型", "Refresh models"))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.composer
                                    .dispatch(v.strip_locale, ComposerRequest::Refresh(scope));
                                cx.notify();
                            })),
                    );
                }
                "help" | "skills" => {
                    for (i, row) in catalog.entries.iter().enumerate() {
                        if e.native == "skills" && row.kind != Kind::Skill {
                            continue;
                        }
                        if matches!(
                            row.id.as_str(),
                            "model-value" | "permission-value" | "effort-value" | "speed-value"
                        ) {
                            continue;
                        }
                        if e.native == "help"
                            && !self.composer.commands.by_name.contains_key(&row.native)
                        {
                            continue;
                        }
                        let name = format!(
                            "{}{}",
                            if catalog.dollar && row.kind == Kind::Skill {
                                "$"
                            } else {
                                "/"
                            },
                            row.native
                        );
                        let description = row.disabled.as_ref().unwrap_or(&row.detail).clone();
                        let key = self.composer.key(i);
                        rows = rows.child(
                            div()
                                .id(("help-command", i))
                                .flex_none()
                                .rounded(px(7.))
                                .px(px(7.))
                                .py(px(5.))
                                .when(!row.exact_only && row.disabled.is_none(), |el| {
                                    el.cursor_pointer()
                                        .hover(|s| s.bg(rgba(st.hover)))
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            let Some(current) = v.composer.lookup(&key) else {
                                                return;
                                            };
                                            let mut value = if current.kind == Kind::Skill
                                                && v.composer
                                                    .catalog
                                                    .as_ref()
                                                    .is_some_and(|c| c.dollar)
                                            {
                                                "$"
                                            } else {
                                                "/"
                                            }
                                            .to_owned();
                                            value.push_str(&current.native);
                                            v.composer.close();
                                            v.input.draft.update(cx, |d, cx| {
                                                if d.text.is_empty() {
                                                    d.complete_word(0..0, &value, cx);
                                                }
                                            });
                                            w.focus(&v.input.focus);
                                            cx.notify();
                                        }))
                                })
                                .child(name)
                                .child(detail(description)),
                        );
                    }
                }
                _ => {
                    rows = rows.child(detail(
                        locale
                            .text(
                                "当前会话未提供这项操作，未发送任何内容。",
                                "No action available in this session. Nothing was sent.",
                            )
                            .into(),
                    ));
                }
            }
        } else {
            rows = rows.child(locale.text(
                "请从最新指令列表重选。",
                "Select again from the updated list.",
            ));
        }
        frame
            .child(border.max_h(px(height)).child(bar).child(rows))
            .into_any_element()
    }
}
