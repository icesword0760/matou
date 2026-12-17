use super::*;
use matou_native_runtime::protocol::{CommandSource, Discovery};

impl Entry {
    pub(super) fn plan(active: bool, source: String, locale: InterfaceLocale) -> Self {
        let (label, detail) = if active {
            (locale.text("退出计划模式", "Leave plan mode"),
             locale.text("输入 /plan off 或选中后确认", "Type /plan off or select and confirm"))
        } else {
            (locale.text("进入计划模式", "Enter plan mode"),
             locale.text("保留当前权限", "Keep current permissions"))
        };
        Self {
            id: "session-plan".into(), native: "plan".into(), label: label.into(), source,
            version: if active { "plan-off" } else { "plan-on" }.into(),
            aliases: vec![], detail: detail.into(), kind: Kind::Command(Args::None),
            disabled: None, exact_only: false,
        }
    }
}

impl Composer {
    pub(super) fn skill_status(&self) -> Status {
        match self.discovery.as_ref().map(|(_, s)| s) {
            Some(Discovery::Failed) => Status::Failed,
            Some(Discovery::Loading) => Status::Loading,
            _ => Status::Ready,
        }
    }

    // No row (including Browse's trailing All skills action) may inherit this highlight.
    pub(super) const RESELECT: usize = usize::MAX;

    pub(super) fn refresh_discovery(&mut self, locale: InterfaceLocale, text: &str, cx: &App) {
        let affected = match &self.menu {
            Some(Menu::Browse | Menu::Skills(_)) => true,
            Some(Menu::Token(r)) => matches!(text.as_bytes().get(r.start), Some(b'/' | b'$')),
            _ => false,
        };
        if !affected || self.active == Self::RESELECT {
            self.project_discovery(locale);
            return;
        }
        let rows = self.rows(text, cx);
        let previous = rows.get(self.active).map(|&i| self.entry(i).clone());
        let all = self.active == rows.len() && self.all_skills();
        self.project_discovery(locale);
        // The discovery sequence is part of the version, even for the same name and source.
        let next = if let Some(previous) = previous {
            self.rows(text, cx).iter().position(|&i| {
                let current = self.entry(i);
                current == &previous
            })
        } else if all {
            self.all_skills().then(|| self.rows(text, cx).len())
        } else {
            return;
        };
        match next {
            Some(i) if i != self.active => self.activate(i),
            Some(_) => {}
            None => {
                self.active = Self::RESELECT;
                self.navigated = false;
                self.reveal_active.set(false);
            }
        }
    }

    // Keep discovery revisions separate from settings tickets and material approvals.
    pub(super) fn project_discovery(&mut self, locale: InterfaceLocale) {
        self.project_announcement(locale);
        self.project_commands(locale);
    }

    fn project_announcement(&mut self, locale: InterfaceLocale) {
        let Some(c) = self.catalog.as_mut() else {
            return;
        };
        c.entries.retain(|e| !matches!(e.id.as_str(), "agent-panel" | "discovered" | "codex-skill" | "dsh-skill" | "claude-skill" | "acp-skill" | "native-goal" | "dsh-goal" | "dsh-feedback" | "codex-feedback" | "dsh-archive")
            && !e.source.starts_with("acp-compact:") && !matches!(e.id.as_str(), "acp-plan" | "acp-usage" | "claude-plugins")
            && !(e.id == "session-plan" && c.provider == ProviderId::Dsh));
        let Some((seq, Discovery::Ready(items))) = &self.discovery else {
            return;
        };
        let mut counts = std::collections::HashMap::new();
        for item in items {
            *counts.entry(item.name.as_str()).or_insert(0) += 1;
        }
        for item in items {
            let name = &item.name;
            if !c.dollar
                && item.source == CommandSource::Session
                && counts[name.as_str()] == 1
                && self.commands.has_session_action(c.provider, name, locale)
            {
                continue;
            }
            if c.provider == ProviderId::Claude && name == "compact"
                && item.source == CommandSource::Session && counts["compact"] == 1
                && c.entries.iter().any(|e| e.id == "compact")
            {
                continue;
            }
            if !c.dollar
                && name == "model"
                && c.control.model.is_some()
                && counts[name.as_str()] == 1
            {
                continue;
            }
            let source = match item.source {
                CommandSource::ClaudeRename { .. } => continue,
                CommandSource::ClaudePlugins { ref ticket } => {
                    if c.provider == ProviderId::Claude && name == "reload-plugins" && counts["reload-plugins"] == 1
                        && !ticket.is_empty() && c.control.permission.is_some()
                    {
                        c.entries.push(Entry {
                            id: "claude-plugins".into(), native: name.clone(),
                            source: format!("claude-plugins:{seq}"), version: ticket.clone(),
                            aliases: vec![], kind: Kind::Command(Args::None),
                            label: locale.text("重新加载插件", "Reload plugins").into(),
                            detail: locale.text("更新本会话的技能、工具和钩子", "Update session skills, tools and hooks").into(),
                            disabled: None, exact_only: false,
                        });
                        continue;
                    }
                    locale.text("当前会话", "Session")
                }
                CommandSource::AntigravityUsage { revision } => {
                    if c.provider == ProviderId::Antigravity && name == "usage" && counts["usage"] == 1
                        && revision != 0 && c.control.permission.is_some()
                    {
                        c.entries.push(Entry {
                            id: "acp-usage".into(), native: name.clone(),
                            source: format!("acp-usage:{seq}"), version: revision.to_string(),
                            aliases: vec![], kind: Kind::Command(Args::None),
                            label: locale.text("查看会话用量", "Session usage").into(),
                            detail: locale.text("上下文与累计用量", "Context and total tokens").into(),
                            disabled: None, exact_only: false,
                        });
                    }
                    continue;
                }
                CommandSource::AntigravityPlan { revision } => {
                    if c.provider == ProviderId::Antigravity && name == "plan" && counts["plan"] == 1
                        && revision != 0 && c.control.permission.is_some()
                    {
                        c.entries.push(Entry {
                            id: "acp-plan".into(), native: name.clone(),
                            source: format!("acp-plan:{seq}"), version: revision.to_string(),
                            aliases: vec![], kind: Kind::Command(Args::Required),
                            label: locale.text("先规划再执行", "Plan before acting").into(),
                            detail: locale.text("仅本次任务，权限不变", "This task only, same permissions").into(),
                            disabled: None, exact_only: false,
                        });
                    }
                    continue;
                }
                CommandSource::AntigravityCompact { revision } => {
                    if c.provider == ProviderId::Antigravity && name == "compact" && counts["compact"] == 1
                        && revision != 0 && c.control.permission.is_some()
                    {
                        let entry = Entry {
                            id: "compact".into(), native: name.clone(),
                            source: format!("acp-compact:{seq}"), version: revision.to_string(),
                            aliases: vec![], kind: Kind::Command(Args::FollowUp),
                            label: locale.text("压缩上下文", "Compact context").into(),
                            detail: locale.text("后接任务时先确认", "Confirm any follow-up").into(),
                            disabled: None, exact_only: false,
                        };
                        c.entries.push(entry.clone());
                        c.entries.push(Entry {
                            id: "compact-task".into(), native: String::new(),
                            label: locale.text("压缩后继续任务", "Compact and continue").into(),
                            detail: locale.text("确认后发送草稿", "Confirm to send draft").into(),
                            ..entry
                        });
                    }
                    continue;
                }
                CommandSource::DshArchive { offset } => {
                    if c.provider == ProviderId::Dsh && name == "export" && counts["export"] == 1
                        && item.skill_ticket.is_none() && c.control.confirmed_model.is_some()
                    {
                        c.entries.push(Entry {
                            id: "dsh-archive".into(), native: "export".into(),
                            label: locale.text("下载会话日志", "Save session logs").into(),
                            source: format!("dsh-archive:{seq}"), version: offset.to_string(),
                            aliases: vec![], detail: "ZIP".into(),
                            kind: Kind::Archive, disabled: None, exact_only: false,
                        });
                    }
                    continue;
                }
                CommandSource::DshFeedback(preview) => {
                    if c.provider == ProviderId::Dsh && name == "feedback" && counts["feedback"] == 1
                        && c.control.permission.is_some() && item.skill_ticket.is_none()
                    {
                        let detail = if preview.include_history {
                            locale.text("查看随附的会话范围", "Review included history")
                        } else {
                            locale.text("仅在本地记录", "Record locally")
                        };
                        c.entries.push(Entry {
                            id: "dsh-feedback".into(), native: "feedback".into(),
                            label: locale.text("反馈", "Feedback").into(), source: format!("dsh-feedback:{seq}"),
                            version: preview.version(), aliases: vec![], detail: detail.into(),
                            kind: Kind::Command(Args::Optional), disabled: None, exact_only: false,
                        });
                    }
                    continue;
                }
                CommandSource::NativeGoal(ref view) => {
                    if matches!(c.provider, ProviderId::Claude | ProviderId::Antigravity)
                        && name == "goal"
                        && counts["goal"] == 1
                        && c.control.permission.is_some()
                    {
                        c.entries.push(Entry {
                            id: "native-goal".into(),
                            native: "goal".into(),
                            label: locale.text("目标", "Goal").into(),
                            source: format!("native-goal:{seq}"),
                            version: view.ticket.clone(),
                            aliases: vec![],
                            detail: goal::summary(view, locale),
                            kind: Kind::Command(Args::Optional),
                            disabled: None,
                            exact_only: false,
                        });
                    }
                    continue;
                }
                CommandSource::DshGoal(ref view) => {
                    if c.provider == ProviderId::Dsh && name == "goal" && counts["goal"] == 1
                        && c.control.permission.is_some() {
                        // Never carry a confirmation onto a different goal.
                        // Only Pause can follow the same goal into its next round.
                        if let Some(Menu::Confirm(op)) = &mut self.menu
                            && op.pauses_goal() && op.binding.key.version == view.ticket
                            && op.binding.key.scope == c.scope && op.binding.key.connection == c.connection
                        {
                            op.binding.key.revision = c.revision;
                            op.binding.key.source = format!("dsh-goal:{seq}");
                        }
                        c.entries.push(Entry {
                            id: "dsh-goal".into(), native: "goal".into(),
                            label: locale.text("目标", "Goal").into(), source: format!("dsh-goal:{seq}"),
                            version: view.ticket.clone(), aliases: vec![],
                            detail: goal::summary(view, locale), kind: Kind::Command(Args::Optional),
                            disabled: None, exact_only: false,
                        });
                    }
                    continue;
                }
                CommandSource::DshPlan { active } => {
                    if c.provider == ProviderId::Dsh && name == "plan" && counts["plan"] == 1
                        && c.control.permission.is_some() {
                        c.entries.push(Entry::plan(active, format!("dsh-plan:{seq}"), locale));
                    }
                    continue;
                }
                CommandSource::Session => locale.text("当前会话", "Session"),
                CommandSource::Project => locale.text("当前项目", "Project"),
                CommandSource::Personal => locale.text("个人", "Personal"),
                CommandSource::Admin => locale.text("管理员", "Admin"),
                CommandSource::Plugin => locale.text("插件", "Plugin"),
                CommandSource::McpPrompt => locale.text("MCP 提示词", "MCP prompt"),
                CommandSource::System => locale.text("系统", "System"),
                CommandSource::Skill | CommandSource::AmbiguousSkill => locale.text("技能", "Skill"),
            };
            let verified = match (c.provider, c.dollar, &item.source, &item.skill_ticket) {
                (ProviderId::Codex, true, CommandSource::Project, Some(t)) if !t.is_empty() => Some(("repo", t)),
                (ProviderId::Codex, true, CommandSource::Personal, Some(t)) if !t.is_empty() => Some(("user", t)),
                (ProviderId::Dsh | ProviderId::Claude | ProviderId::Antigravity, false, source, Some(t)) if !t.is_empty()
                    && (c.provider != ProviderId::Antigravity || c.control.permission.is_some())
                    && counts[name.as_str()] == 1 && !c.entries.iter().any(|e| e.matches(name)) => {
                    match source {
                        CommandSource::Project => Some(("repo", t)),
                        CommandSource::Personal => Some(("user", t)),
                        CommandSource::Skill if c.provider == ProviderId::Dsh => Some(("extension", t)),
                        CommandSource::Plugin if c.provider == ProviderId::Claude => Some(("plugin", t)),
                        CommandSource::McpPrompt if c.provider == ProviderId::Claude
                            && c.control.permission.is_some()
                            && matou_native_runtime::protocol::claude_mcp_prompt(name).is_some() => Some(("mcp", t)),
                        CommandSource::System if matches!(c.provider, ProviderId::Dsh | ProviderId::Antigravity) =>
                            Some(("system", t)),
                        _ => None,
                    }
                }
                _ => None,
            };
            let reason = if counts[name.as_str()] > 1 || item.source == CommandSource::AmbiguousSkill {
                locale.text("同名来源不明确", "Ambiguous source")
            } else if item.source == CommandSource::Plugin {
                locale.text("插件技能未确认，请从加号重新加载插件", "Plugin skill unverified. Reload plugins from +.")
            } else if item.source == CommandSource::McpPrompt {
                locale.text("尚未确认 MCP 服务", "MCP server not verified")
            } else {
                locale.text("当前版本未接入", "Unavailable in this version")
            };
            c.entries.push(Entry {
                id: match (verified.is_some(), c.provider) {
                    (true, ProviderId::Dsh) => "dsh-skill",
                    (true, ProviderId::Claude) => "claude-skill",
                    (true, ProviderId::Antigravity) => "acp-skill",
                    (true, _) => "codex-skill",
                    _ => "discovered",
                }.into(),
                native: name.clone(),
                label: if c.dollar {
                    format!("${name}")
                } else {
                    name.clone()
                },
                source: verified.map_or(source, |(scope, _)| scope).into(),
                version: verified.map_or_else(|| seq.to_string(), |(_, ticket)| format!("{seq}:{ticket}")),
                aliases: vec![],
                detail: String::new(),
                kind: if c.dollar || verified.is_some() {
                    Kind::Skill
                } else {
                    Kind::Command(Args::None)
                },
                disabled: verified.is_none().then(|| reason.into()),
                exact_only: verified.is_none(),
            });
        }
        self.refresh_prompt_choice();
    }

    // Native init re-announces the entire menu even after a missing argument.
    // Keep only the editable choice for the exact same verified endpoint.
    // Pending confirmations and approvals still refer to the old snapshot.
    pub(super) fn refresh_prompt_choice(&mut self) {
        if self.pending.is_some() || self.submitted.is_some() || !self.unconfirmed.is_empty()
            || matches!(self.menu, Some(Menu::Confirm(_))) { return; }
        let Some(choice) = self.selected.as_mut().filter(|ch| ch.key.source == "mcp") else { return };
        let Some(c) = &self.catalog else { return };
        if c.provider != ProviderId::Claude || c.connection != choice.key.connection
            || c.scope != choice.key.scope || choice.key.id != "claude-skill" { return; }
        let Some((_, ticket)) = choice.key.version.split_once(':') else { return };
        let mut hits = c.entries.iter().filter(|e| e.kind == Kind::Skill && e.native == choice.native
            && e.id == choice.key.id && e.source == "mcp" && e.disabled.is_none() && !e.exact_only
            && e.version.split_once(':').is_some_and(|(_, current)| !current.is_empty() && current == ticket));
        if let Some(entry) = hits.next() && hits.next().is_none() {
            choice.key.revision = c.revision;
            choice.key.version = entry.version.clone();
        }
    }

    pub(super) fn check_discovery(
        &self,
        locale: InterfaceLocale,
        name: &str,
        dollar: bool,
    ) -> Result<(), &str> {
        let Some(c) = &self.catalog else {
            return Ok(());
        };
        if dollar {
            match self.skill_status() {
                Status::Loading => return Err(locale.text("正在获取…", "Loading…")),
                Status::Failed => return Err(locale.text("获取失败 · 重试", "Failed · Retry")),
                _ => {}
            }
        }
        let mut hits = c.entries.iter().filter(|e| {
            !matches!(e.id.as_str(), "local-copy" | "model-value" | "effort-value" | "speed-value" | "permission-value")
                && (!c.dollar || (e.kind == Kind::Skill) == dollar)
                && e.matches(name)
        });
        if let Some(first) = hits.next() {
            if hits.next().is_some() {
                return Err(locale.text("同名来源不明确", "Ambiguous source"));
            }
            if first.kind == Kind::Export && first.disabled.is_some() {
                return Err(locale.text("暂无可导出消息", "No messages yet."));
            }
            if first.exact_only && let Some(reason) = first.disabled.as_deref() {
                return Err(reason);
            }
            if first.exact_only || first.disabled.is_some() {
                return Err(locale.text("当前版本未接入", "Unavailable in this version"));
            }
        } else if dollar {
            return Err(locale.text("没有找到这项技能", "Skill not found"));
        }
        Ok(())
    }
}

impl Entry {
    pub(super) fn source_label(&self, locale: InterfaceLocale) -> &str {
        match (self.id.as_str(), self.source.as_str()) {
            ("compact" | "compact-task" | "session-plan" | "acp-plan" | "acp-usage" | "claude-plugins" | "dsh-goal" | "native-goal" | "codex-goal" | "codex-review", _) => locale.text("当前会话", "This session"),
            ("codex-skill" | "dsh-skill" | "claude-skill" | "acp-skill", "repo") => locale.text("当前项目", "Project"),
            ("codex-skill" | "dsh-skill" | "claude-skill" | "acp-skill", "user") => locale.text("个人", "Personal"),
            ("dsh-skill", "extension") => locale.text("自定义", "Custom"),
            ("dsh-skill", "system") => locale.text("系统", "System"),
            ("acp-skill", "system") => locale.text("内置", "Built-in"),
            ("claude-skill", "plugin") => locale.text("插件", "Plugin"),
            ("claude-skill", "mcp") => locale.text("MCP 提示词", "MCP prompt"),
            (_, "path") if self.kind == Kind::Reference => locale.text("路径", "Path"),
            _ => &self.source,
        }
    }
}

impl ConversationView{
    pub(crate) fn title_ticket(&self)->Option<(u64,String)> {
        let c=self.composer.catalog.as_ref()?;
        if c.provider!=ProviderId::Claude || self.locked() || !self.permission_idle(){return None;}
        let (_,Discovery::Ready(entries))=self.composer.discovery.as_ref()? else{return None};
        let mut rows=entries.iter().filter(|e|e.name=="rename");
        let CommandSource::ClaudeRename{ticket}=&rows.next()?.source else{return None};
        rows.next().is_none().then(||(c.scope,ticket.clone()))
    }
}
