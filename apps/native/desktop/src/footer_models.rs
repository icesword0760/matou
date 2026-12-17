//! Card-local model menu. The host owns capability checks and the active binding.
use super::*;
use serde_json::json;

pub(crate) struct ModelFeedback {
    request: u64,
    compact_models: Option<(String, String)>,
    state: String,
    error: Option<String>,
}

impl ModelFeedback {
    fn pending(&self) -> bool {
        matches!(
            self.state.as_str(),
            "switching" | "restoring-original" | "compacting"
        )
    }
    fn accept(&mut self, result: &Value) {
        if !self.pending() || result["requestId"] != self.request {
            return;
        }
        let state = result["state"].as_str().unwrap_or("unconfirmed");
        if matches!(state, "switching" | "switched") && self.state == "restoring-original" {
            return;
        }
        self.state = if self.state == "compacting" && state == "blocked" {
            "compact-blocked"
        } else {
            state
        }
        .into();
        self.error = result["error"].as_str().map(str::to_owned);
    }
    fn display_label(&self, l: InterfaceLocale) -> String {
        if self.request == 0 && self.state == "compacting" {
            return l
                .text(
                    "自动压缩中，暂时只读…",
                    "Auto-compacting · temporarily read-only…",
                )
                .into();
        }
        if let Some((summary, main)) = &self.compact_models {
            match self.state.as_str() {
                "compacting" => {
                    return if l == InterfaceLocale::Chinese {
                        format!("正在用 {summary} 压缩…")
                    } else {
                        format!("Compacting with {summary}…")
                    };
                }
                "compacted" => {
                    return if l == InterfaceLocale::Chinese {
                        format!("已用 {summary} 生成压缩检查点，已切回 {main}。")
                    } else {
                        format!("Checkpoint created with {summary}. Resumed {main}.")
                    };
                }
                _ => {}
            }
        }
        self.label(l).into()
    }
    fn label(&self, l: InterfaceLocale) -> &'static str {
        match self.state.as_str() {
            "compacting" => l.text("正在压缩并恢复原模型…", "Compacting and resuming…"),
            "compacted" => l.text(
                "已生成压缩检查点，已恢复原模型。",
                "Checkpoint created. Original model restored.",
            ),
            "compact-unconfirmed" => l.text(
                "压缩未确认，已恢复原模型。请检查历史。",
                "Compaction unconfirmed. Original model restored. Check history.",
            ),
            "compact-restore-failed" => l.text(
                "原会话恢复失败，请检查历史后重试恢复。",
                "Recovery failed. Check history before resuming.",
            ),
            "compact-blocked" => l.text(
                "压缩未开始，请核对会话状态、来源与容量。",
                "Compaction blocked. Check session, provider and capacity.",
            ),
            "switching" => l.text("切换中…", "Switching…"),
            "restoring-original" => l.text("正在恢复原模型…", "Restoring previous model…"),
            "switched" => l.text(
                "已恢复原会话，尚未验证请求送达。",
                "Session resumed. Delivery has not been verified.",
            ),
            "restored" => l.text(
                "切换失败，已恢复原模型。中断的工作不会自动继续。",
                "Switch failed. Previous model restored. Work will not resume automatically.",
            ),
            "blocked" => l.text(
                "未切换，请重新检查当前会话。",
                "Switch blocked. Check the current session.",
            ),
            _ => l.text(
                "无法确认恢复结果，请检查原卡。",
                "Recovery unconfirmed. Check this card.",
            ),
        }
    }
}

fn target(group: &Value, model: &Value) -> Value {
    json!({"source":group["source"],"providerId":group["providerId"],"model":model["id"]})
}

#[derive(Debug, PartialEq)]
enum Action {
    Current,
    Restart,
    TooSmall,
    Unavailable,
}
fn action(menu: &Value, group: &Value, model: &Value) -> Action {
    if menu["agent"] == "codex"
        && group["source"] == "codex-native"
        && menu["current"] == target(group, model)
    {
        return Action::Current;
    }
    if group["native"] == true || group["unverified"] == true {
        return Action::Unavailable;
    }
    if menu["current"] == target(group, model)
        && (menu["agent"] != "claude-code" || menu["currentRole"] == model["role"])
    {
        return Action::Current;
    }
    if menu["agent"] == "antigravity"
        && (menu["current"]["source"] == "agy-google-oauth"
            || group["source"] == "agy-google-oauth")
    {
        let pair = matches!(
            (menu["current"]["source"].as_str(), group["source"].as_str()),
            (Some("agy-google-oauth"), Some("codex" | "claude-code"))
                | (Some("codex" | "claude-code"), Some("agy-google-oauth"))
        );
        if !pair
            || !model["id"].as_str().is_some_and(|v| !v.is_empty())
            || !menu["current"]["model"]
                .as_str()
                .is_some_and(|v| !v.is_empty())
        {
            return Action::Unavailable;
        }
    }
    if menu["agent"] == "codex" {
        if !menu["currentEndpoint"].is_string()
            || (menu["stableProvider"] != true
                && (menu["currentEndpoint"] != group["endpoint"]
                    || menu["current"]["source"] != group["source"]
                    || menu["current"]["providerId"] != group["providerId"]))
            || !model["fits"].is_boolean()
            || !menu["reason"].is_null()
        {
            return Action::Unavailable;
        }
        if model["fits"] != true {
            return Action::TooSmall;
        }
    }
    if matches!(menu["agent"].as_str(), Some("dsh" | "claude-code")) {
        if model["fits"].is_null() {
            return Action::Unavailable;
        }
        if !menu["currentEndpoint"].is_string()
            || (menu["agent"] == "dsh"
                && (menu["dshManagedSwitch"] != true || model["id"] == menu["current"]["model"])
                && (group["endpoint"] == menu["currentEndpoint"]
                    || (group["source"] == menu["current"]["source"]
                        && group["providerId"] == menu["current"]["providerId"])))
            || (menu["agent"] == "claude-code" && !model["role"].is_string())
        {
            return Action::Unavailable;
        }
        if model["fits"] != true {
            return Action::TooSmall;
        }
    }
    if !matches!(
        menu["agent"].as_str(),
        Some("antigravity" | "dsh" | "claude-code" | "codex")
    ) || !menu["reason"].is_null()
        || !menu["current"].is_object()
        || !group["endpoint"].is_string()
        || !menu["revision"].is_u64()
    {
        return Action::Unavailable;
    }
    match (menu["used"].as_u64(), model["contextWindow"].as_u64()) {
        (Some(used), Some(cap)) if used >= cap => Action::TooSmall,
        (Some(_), Some(_)) => Action::Restart,
        _ => Action::Unavailable,
    }
}

fn confirm_label(busy: bool, l: InterfaceLocale) -> &'static str {
    if busy {
        l.text("中断并切换", "Interrupt and switch")
    } else {
        l.text("重启并切换", "Restart and switch")
    }
}

fn confirmation(menu: &Value, choice: &Value, request_id: u64) -> Option<Command> {
    // Only the explicit confirmation button calls this. Draft safety is
    // unknown, so the warning is unconditional on every visit.
    if choice["manual"] == true {
        if menu["compact"] != *choice
            || menu["workStatus"] != "idle"
            || menu["agent"] != "antigravity"
            || !menu["reason"].is_null()
        {
            return None;
        }
        return Some(Command::CompactAgentSession {
            request_id,
            session_id: menu["sessionId"].as_str()?.into(),
            run_id: menu["runId"].as_str()?.into(),
            binding_id: menu["bindingId"].as_str()?.into(),
            revision: menu["revision"].as_u64()?,
            target: serde_json::from_value(choice["target"].clone()).ok()?,
        });
    }
    let authorized = menu["groups"].as_array()?.iter().any(|group| {
        group["name"] == choice["name"]
            && group["endpoint"] == choice["endpoint"]
            && group["models"].as_array().is_some_and(|models| {
                models.iter().any(|model| {
                    target(group, model) == choice["target"]
                        && model["role"] == choice["role"]
                        && action(menu, group, model) == Action::Restart
                })
            })
    });
    if !authorized {
        return None;
    }
    let mut selected = choice["target"].clone();
    if menu["agent"] == "claude-code" {
        let role = choice["role"].as_str()?;
        selected["source"] = json!(format!(
            "claude-role/{role}/{}",
            selected["source"].as_str()?
        ));
    }
    Some(Command::ConfirmAgentModelSwitch {
        request_id,
        session_id: menu["sessionId"].as_str()?.into(),
        run_id: menu["runId"].as_str()?.into(),
        binding_id: menu["bindingId"].as_str()?.into(),
        revision: menu["revision"].as_u64()?,
        target: serde_json::from_value(selected).ok()?,
    })
}

impl Workspace {
    pub(crate) fn model_pending(&self, id: &str) -> bool {
        self.model_feedback
            .get(id)
            .is_some_and(ModelFeedback::pending)
    }
    pub(crate) fn model_pending_label(&self, id: &str) -> Option<String> {
        self.model_feedback
            .get(id)
            .filter(|s| s.pending())
            .map(|s| s.display_label(self.locale))
    }
    pub(crate) fn interrupt_model_feedback(&mut self) {
        for state in self.model_feedback.values_mut().filter(|s| s.pending()) {
            state.state = "unconfirmed".into();
        }
        self.footer_popovers
            .retain(|_, p| p.menu != FooterMenu::Model);
    }
    pub(crate) fn open_compaction(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_footer_popover(FooterMenu::Model, window, cx);
        if let Some(p) = self
            .footer_popovers
            .get_mut(&window.window_handle())
            .filter(|p| p.menu == FooterMenu::Model && p.request.is_some())
        {
            p.model_choice = Some(json!({"manual":true}));
        }
    }
    pub(super) fn request_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let request_id = self.next_wiring_request();
        let Some(p) = self.footer_popovers.get_mut(&window.window_handle()) else {
            return;
        };
        let command = Command::InspectAgentModels {
            request_id,
            session_id: p.session.clone(),
        };
        match self.commands.send_at(self.runtime_generation, command) {
            Ok(()) => p.request = Some(request_id),
            Err(e) => p.error = Some(e.to_string()),
        }
        cx.notify();
    }

    fn acknowledge_auto_compaction(
        &mut self,
        id: &str,
        offer: &Value,
        graph: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<()> {
        let node = session_levels::node(session_levels::nodes(graph), id)?;
        if node["currentMode"] != "antigravity"
            || node["workStatus"] != "idle"
            || !node["archivedAt"].is_null()
            || self.focused.as_deref() != Some(id)
            || self.level_focus() != Some(id)
            || !self.domain_ready
            || self.model_pending(id)
            || self.read_only.is_some()
            || self.settings.is_some()
            || self.dialog.is_some()
            || self.permission_changes.contains_key(id)
            || self.footer_popovers.values().any(|p| p.session == id)
            || !self.terminals.get(id)?.read(cx).can_pause_for_compaction()
        {
            return None;
        }
        let command = Command::AutoCompactAgentSession {
            session_id: id.into(),
            run_id: offer["runId"].as_str()?.into(),
            binding_id: offer["bindingId"].as_str()?.into(),
            revision: offer["revision"].as_u64()?,
            target: serde_json::from_value(offer["target"].clone()).ok()?,
            turn_id: offer["turnId"].as_u64()?,
        };
        // Lock before acknowledging: already submitted bytes precede the ACK
        // on the runtime FIFO and invalidate the offer there.
        self.model_feedback.insert(
            id.into(),
            ModelFeedback {
                request: 0,
                compact_models: Some((
                    offer["target"]["model"].as_str()?.into(),
                    node["model"].as_str()?.into(),
                )),
                state: "compacting".into(),
                error: None,
            },
        );
        self.sync_terminal_input(window, cx);
        if self
            .commands
            .send_at(self.runtime_generation, command)
            .is_err()
        {
            self.model_feedback.remove(id);
            self.sync_terminal_input(window, cx);
            return None;
        }
        Some(())
    }

    pub(crate) fn receive_model_results(
        &mut self,
        graph: &mut Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Value::Array(rows)) = graph
            .as_object_mut()
            .and_then(|g| g.remove("agentModelResults"))
        else {
            return;
        };
        for row in rows {
            let (Some(id), Some(request)) = (row["sessionId"].as_str(), row["requestId"].as_u64())
            else {
                continue;
            };
            if row["state"] == "auto-compact-ready" {
                if request == 0 {
                    self.acknowledge_auto_compaction(id, &row, graph, window, cx);
                }
                continue;
            }
            if row["state"] == "menu" {
                for p in self.footer_popovers.values_mut().filter(|p| {
                    p.menu == FooterMenu::Model && p.session == id && p.request == Some(request)
                }) {
                    p.request = None;
                    if p.model_choice.as_ref().is_some_and(|v| v["manual"] == true) {
                        p.model_choice = row.get("compact").cloned();
                        if p.model_choice.is_some() {
                            window.focus(&self.control_focus["model-cancel"]);
                        }
                    }
                    p.result = Some(row.clone());
                }
            } else if let Some(feedback) = self.model_feedback.get_mut(id) {
                let was_pending = feedback.pending();
                feedback.accept(&row);
                if was_pending && !feedback.pending() {
                    let message = feedback.display_label(self.locale);
                    if self.level_focus() == Some(id) {
                        self.show_card_notice(message.into(), cx);
                    }
                }
            }
        }
        self.sync_terminal_input(window, cx);
        cx.notify();
    }

    fn confirm_card_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let request = self.next_wiring_request();
        let handle = window.window_handle();
        let Some(p) = self
            .footer_popovers
            .get(&handle)
            .filter(|p| p.menu == FooterMenu::Model && self.footer_popover_current(p, window))
        else {
            return;
        };
        let id = p.session.clone();
        if self.model_pending(&id)
            || self.permission_changes.contains_key(&id)
            || self.read_only.is_some()
        {
            return;
        }
        let (Some(menu), Some(choice)) = (&p.result, &p.model_choice) else {
            return;
        };
        if menu["sessionId"] != id {
            return;
        }
        let Some(cmd) = confirmation(menu, choice, request) else {
            return;
        };
        if let Err(e) = self.commands.send_at(self.runtime_generation, cmd) {
            self.footer_popovers.get_mut(&handle).unwrap().error = Some(e.to_string());
        } else {
            self.model_feedback.insert(
                id.clone(),
                ModelFeedback {
                    request,
                    compact_models: (choice["manual"] == true).then(|| {
                        (
                            choice["target"]["model"].as_str().unwrap_or("—").into(),
                            menu["current"]["model"].as_str().unwrap_or("—").into(),
                        )
                    }),
                    state: if choice["manual"] == true {
                        "compacting"
                    } else {
                        "switching"
                    }
                    .into(),
                    error: None,
                },
            );
            self.dismiss_footer_popover(window, cx);
            self.footer_popovers
                .retain(|_, p| p.session != id || p.menu != FooterMenu::Model);
            self.sync_terminal_input(window, cx);
        }
        cx.notify();
    }

    fn model_button(
        &self,
        key: String,
        label: String,
        primary: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let colors = self.popover_workspace_palette();
        let focus = if key == "model-cancel" {
            self.control_focus["model-cancel"].clone()
        } else {
            window
                .use_keyed_state(SharedString::from(key.clone()), cx, |_, cx| {
                    cx.focus_handle().tab_stop(true)
                })
                .read(cx)
                .clone()
        };
        let b = div()
            .debug_selector(|| key.clone())
            .id(SharedString::from(key))
            .px(px(9.))
            .py(px(7.))
            .rounded(px(6.))
            .border_1()
            .border_color(rgba(if primary { colors.accent } else { colors.line }))
            .text_color(rgba(if primary { colors.accent } else { colors.text }))
            .cursor_pointer()
            .hover(move |s| s.border_color(rgba(colors.accent)))
            .child(
                div()
                    .debug_selector(|| format!("model-button-{label}"))
                    .child(label),
            );
        self.button(b, &focus, click, cx)
    }

    pub(super) fn model_panel(
        &self,
        p: &FooterPopover,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let l = self.locale;
        let c = self.popover_workspace_palette();
        let viewport = window.viewport_size();
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(7.))
            .whitespace_normal()
            .text_size(px(12.))
            .w(px(380.).min((viewport.width - px(24.)).max(px(1.))))
            .p(px(12.))
            .rounded(px(10.))
            .border_1()
            .border_color(rgba(c.line))
            .bg(rgba(c.panel))
            .text_color(rgba(c.text))
            .shadow(vec![shadow(0x000000, 0.24, 8., 24.)]);
        let note = |text: String| {
            div()
                .text_size(px(11.))
                .text_color(rgba(c.muted))
                .child(text)
        };
        let title = |text: String| div().font_weight(FontWeight::SEMIBOLD).child(text);
        if let Some(err) = &p.error {
            return body.child(err.clone());
        }
        if let Some(f) = self.model_feedback.get(&p.session) {
            body = body.child(note(f.display_label(l)));
            if let Some(error) = &f.error {
                body = body.child(note(error.clone()));
            }
            if f.pending() {
                return body;
            }
        }
        let Some(menu) = &p.result else {
            return body.child(l.text("正在读取模型…", "Loading models…"));
        };
        let current = if menu["current"]["source"] == "codex-native" {
            l.text("本机原生", "Native")
        } else if menu["current"]["source"] == "agy-google-oauth" {
            l.text("官方订阅", "Official subscription")
        } else {
            menu["currentName"]
                .as_str()
                .unwrap_or(l.text("来源未确认", "Unconfirmed source"))
        };
        let model = menu["resolvedRoleModel"]
            .as_str()
            .or_else(|| self.hud_node(&p.session).and_then(|n| n["model"].as_str()))
            .filter(|s| !s.is_empty())
            .or_else(|| menu["model"].as_str())
            .unwrap_or("—");
        if let Some(choice) = &p.model_choice {
            let failed = menu["agent"] == "codex" && menu["workStatus"] == "error";
            let busy = !failed
                && (menu["workStatus"] != "idle"
                    || self
                        .graph_node(&p.session)
                        .is_none_or(|n| n["workStatus"] != "idle"));
            let name = if choice["target"]["source"] == "agy-google-oauth" {
                l.text("官方订阅", "Official subscription")
            } else {
                choice["name"].as_str().unwrap_or("—")
            };
            let next = choice["target"]["model"].as_str().unwrap_or("—");
            let next = choice["role"]
                .as_str()
                .map_or_else(|| next.to_owned(), |role| format!("{next} · {role}"));
            let manual = choice["manual"] == true;
            let label = if manual {
                l.text("开始压缩", "Start compaction")
            } else {
                confirm_label(busy, l)
            };
            let impact = if manual {
                l.text("将暂停当前会话，执行一次原生压缩，再切回当前模型。可能产生费用。","Pause this session, compact once and return to the current model. Charges may apply.")
            } else if failed {
                l.text(
                    "上一轮请求失败。将恢复原会话，不会自动重发。",
                    "The last request failed. Resume the thread without automatically resending.",
                )
            } else if busy {
                l.text(
                    "将立即中断当前主任务，已完成的修改不会撤销。",
                    "The main task stops immediately. Completed changes remain.",
                )
            } else {
                l.text("当前空闲，将立即重启主会话并在原卡恢复历史。已完成的修改不会撤销。","Idle. The main session will restart immediately on this card with its history. Completed changes remain.")
            };
            body = body
                .child(title(if manual {l.text("用指定模型压缩当前会话？","Compact this session with the selected model?")} else {l.text("重启主会话并切换模型？","Restart the main session and switch models?")}.into()))
                .child(format!("{current} · {model} → {name} · {next}"))
                .child(impact)
                .child(l.text("待审批请求会中止，不会自动同意。已派出的独立任务继续运行。","Pending approvals stop without approval. Independent tasks continue."))
                .child(format!("{} {name} · {}",l.text("历史接收方","History recipient"),if choice["target"]["source"]=="codex-subscription" {l.text("ChatGPT 官方订阅","ChatGPT subscription")}else{choice["endpoint"].as_str().unwrap_or("—")}))
                .child(note(l.text("已发送但失败或中断的文字也可能随历史发送。不会代发或重放草稿。","History may include text from failed or interrupted turns. Drafts will not be submitted or replayed.").into()))
                .child(title(l.text("未发送的输入可能丢失，请提前复制保留。","Unsent input may be lost. Copy it before switching.").into())
                    .debug_selector(||"model-draft-warning".into()));
            if !manual && menu["agent"] == "antigravity" && menu["boundSearch"] == true {
                if choice["target"]["source"] == "agy-google-oauth" {
                    body=body.child(note(l.text("切到官方后使用原生搜索，切回受管模型时恢复本卡的搜索设置。","Official models use native search. Returning to a managed model restores this card’s search settings.").into()));
                } else if menu["current"]["source"] == "agy-google-oauth" {
                    body = body.child(note(
                        l.text(
                            "切回受管模型后恢复本卡的搜索设置。",
                            "This restores the card’s managed search settings.",
                        )
                        .into(),
                    ));
                }
            }
            let buttons = div()
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .justify_end()
                .child(self.model_button(
                    "model-cancel".into(),
                    l.text("取消", "Cancel").into(),
                    false,
                    window,
                    cx,
                    Self::dismiss_footer_popover,
                ))
                .child(self.model_button(
                    "model-confirm".into(),
                    label.into(),
                    true,
                    window,
                    cx,
                    Self::confirm_card_model,
                ));
            return div().child(
                body.id("model-confirmation")
                    .max_h((viewport.height - px(65.)).max(px(48.)))
                    .overflow_y_scroll()
                    .child(buttons),
            );
        }
        let default = menu["defaultName"]
            .as_str()
            .map(|name| {
                format!(
                    "{name} · {}",
                    menu["default"]["model"].as_str().unwrap_or("—")
                )
            })
            .unwrap_or_else(|| {
                if menu["default"]["source"] == "agy-native" {
                    l.text("官方订阅", "Official subscription").into()
                } else if menu["default"]["source"] == "codex-native" {
                    l.text("沿用本机配置", "Local configuration").into()
                } else if menu["default"].is_object() || menu["agent"].is_null() {
                    l.text("配置未确认", "Settings unconfirmed").into()
                } else if menu["agent"] == "claude-code" {
                    l.text("按档位分配", "Role assignments").into()
                } else {
                    l.text("沿用原启动配置", "Native launch settings").into()
                }
            });
        let claude = menu["agent"] == "claude-code";
        let count: usize = menu["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|group| group["models"].as_array())
            .map(Vec::len)
            .sum();
        body = if claude {
            body.child(title(
                l.text("切换当前会话档位", "Switch session tier").into(),
            ))
            .child(note(
                l.text(
                    "只切换当前会话，不修改四档分配。",
                    "This session only. Tier assignments stay unchanged.",
                )
                .into(),
            ))
        } else {
            body.child(title(format!(
                "{}  ·  {count}",
                l.text("切换当前会话模型", "Switch session model")
            )))
            .child(note(format!(
                "{} · {default}",
                l.text("新会话默认", "New session default")
            )))
        };
        if count == 0 {
            body = body.child(note(format!(
                "{} · {current} · {model}",
                l.text("当前", "Current")
            )));
        }
        let reason = match menu["reason"].as_str() {
            Some("unsupported") if menu["agent"] == "claude-code" => l.text(
                "无法确认当前角色、网关、容量或原会话。请使用 Claude Code 的模型选择。",
                "Role, gateway, capacity or session unverified. Use Claude Code’s model picker.",
            ),
            Some("unsupported") if menu["autoRecapUnverified"] == true => l.text(
                "DSH 恢复时可能自动发出回顾请求。仅已确认关闭自动回顾的受支持配置可换商，码头不会更改 DSH 设置。",
                "DSH may request a recap on resume. Switching requires a verified configuration with auto recap off. Matou leaves DSH settings unchanged.",
            ),
            Some("unsupported") if menu["agent"] == "dsh" => l.text(
                "请核对原模型、历史与压缩配置，窗口至少 128K 且须有足够余量。",
                "Check model, history, compaction settings and available space in a 128K+ window.",
            ),
            Some("codex-native") if menu["agent"] == "codex" => l.text(
                "Codex 不支持把本机会话切到受管供应商。可在 Codex 内用 /model 切换同一来源的型号。",
                "Codex cannot move a native thread to a managed provider. Use /model within the same provider.",
            ),
            Some("unsupported") if menu["agent"] == "codex" => l.text(
                "暂时无法确认原线程、型号或可用容量。也可在 Codex 中手动选模型。",
                "Requires a verified thread, model and capacity. You can also choose a model in Codex.",
            ),
            None if menu["agent"] == "codex" && menu["stableProvider"] == true => "",
            None if menu["agent"] == "codex" => l.text(
                "仅限当前供应商。通过码头切换需重启会话，也可在 Codex 中手动选择。",
                "Same provider only. Switching here restarts the session. You can also select a model in Codex.",
            ),
            Some("unsupported") => l.text(
                "当前客户端没有已验证的原位切换接口。请在 Agent 设置中分配新会话模型。",
                "No verified in-place switch. Configure new sessions in Agent settings.",
            ),
            Some("catalog-conflict") => l.text("共享型号配置冲突或无法安全读取，请核对同名型号的容量和原有配置。","Shared model conflict. Check windows for duplicate model IDs and existing settings."),
            Some("unavailable") => l.text(
                "无法确认会话身份、历史或容量，已阻止切换。",
                "Identity, history or capacity unavailable. Switching blocked.",
            ),
            _ if menu["officialWindowUnknown"]==true => l.text(
                "本卡尚无官方型号和窗口记录，无法预检容量，暂不能切回订阅。",
                "No verified official model and window for this card. Cannot check capacity for subscription recovery.",
            ),
            _ if menu["agent"]=="antigravity" => l.text(
                "仅 agy 1.5.30 支持官方订阅与受管 Gemini 网关往返。需核实登录、历史和窗口。原生 /model 不切换供应商，跨商请用底栏。",
                "Subscription ↔ managed Gemini gateway requires agy 1.5.30. Verify login, history and capacity. Native /model keeps the same gateway.",
            ),
            None => "",
            _ => l.text(
                "官方订阅 · 尚未验证跨来源恢复，无法切换。",
                "Official subscription · Cross-source recovery has not been verified.",
            ),
        };
        if !reason.is_empty() {
            body = body.child(note(reason.into()));
        }
        if menu["agent"] == "antigravity" {
            body = body.child(note(
                l.text(
                    "官方订阅内换模型，请在终端手动使用 /model。",
                    "Within the official subscription, use /model in the terminal.",
                )
                .into(),
            ));
        }
        if let Some(summary) = menu.get("compact") {
            let choice = summary.clone();
            let name = choice["target"]["model"].as_str().unwrap_or("—");
            let label = if l == InterfaceLocale::Chinese {
                format!("用 {name} 压缩")
            } else {
                format!("Compact with {name}")
            };
            body = body.child(self.model_button(
                "manual-compact".into(),
                label,
                false,
                window,
                cx,
                move |this, window, cx| {
                    if let Some(p) = this.footer_popovers.get_mut(&window.window_handle()) {
                        p.model_choice = Some(choice.clone());
                        window.focus(&this.control_focus["model-cancel"]);
                        cx.notify();
                    }
                },
            ));
        } else if menu["compactBlocked"] == true {
            body = body.child(note(
                l.text(
                    "暂不能压缩，请确认会话空闲、来源和容量。",
                    "Compaction requires an idle session, verified source and sufficient capacity.",
                )
                .into(),
            ));
        }
        let mut list = div()
            .id("agent-model-options")
            .max_h((viewport.height - px(245.)).clamp(px(60.), px(330.)))
            .overflow_y_scroll();
        for (i, group) in menu["groups"].as_array().into_iter().flatten().enumerate() {
            let heading = if group["native"] == true {
                l.text("本机原生", "Native").to_owned()
            } else if group["unverified"] == true {
                group["name"]
                    .as_str()
                    .unwrap_or_else(|| l.text("未分配或无法核实来源", "Unassigned or unverified"))
                    .to_owned()
            } else {
                format!(
                    "{} · {}",
                    if group["source"] == "agy-google-oauth"
                        || group["source"] == "codex-subscription"
                    {
                        l.text("官方订阅", "Official subscription")
                    } else {
                        l.text("第三方", "Third party")
                    },
                    group["name"].as_str().unwrap_or("—")
                )
            };
            if !claude {
                list = list.child(
                    div()
                        .mt(px(9.))
                        .mb(px(4.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(heading.clone()),
                );
            }
            for (j, m) in group["models"].as_array().into_iter().flatten().enumerate() {
                let name = m["id"]
                    .as_str()
                    .unwrap_or(l.text("CLI 默认", "CLI default"));
                let effort = m["effort"]
                    .as_str()
                    .unwrap_or(l.text("模型默认", "Default"));
                let capacity = match m["contextWindow"].as_u64() {
                    Some(n) if n % 1_000_000 == 0 => format!("{}M", n / 1_000_000),
                    Some(n) if n % 1_000 == 0 => format!("{}K", n / 1_000),
                    Some(n) => n.to_string(),
                    None => l.text("窗口未核实", "Unknown window").into(),
                };
                let role = match m["role"].as_str() {
                    Some("opus") => "Opus",
                    Some("fable") => "Fable",
                    Some("sonnet") => "Sonnet",
                    Some("haiku") => "Haiku",
                    _ => "",
                };
                let (model, detail) = if claude {
                    (
                        format!("{role}　{name}"),
                        format!("{} · {effort}", group["name"].as_str().unwrap_or(&heading)),
                    )
                } else if group["native"] == true {
                    (
                        l.text("沿用本机配置", "Local configuration").to_owned(),
                        String::new(),
                    )
                } else {
                    let default_mark = if menu["default"] == target(group, m) {
                        l.text("　默认", " · Default")
                    } else {
                        ""
                    };
                    (
                        format!("{name}{default_mark}"),
                        format!("{effort} · {capacity}"),
                    )
                };
                let action = action(menu, group, m);
                let suffix = match action {
                    Action::Current => l.text("当前", "Current"),
                    Action::TooSmall => l.text("容量不足", "Insufficient capacity"),
                    Action::Unavailable if m["inherited"] == true => {
                        l.text("沿用设置，未单独分配", "Inherited, not explicitly assigned")
                    }
                    Action::Unavailable if menu["agent"] == "codex" && group["native"] == true => l
                        .text(
                            "原会话不能切到本机配置",
                            "Cannot switch this thread to native settings",
                        ),
                    Action::Unavailable if group["native"] == true => {
                        l.text("未验证原生恢复", "Native resume unverified")
                    }
                    Action::Unavailable if menu["agent"] == "codex" => l.text(
                        "不支持此供应商或型号组合",
                        "Unsupported provider or model pair",
                    ),
                    Action::Unavailable
                        if menu["agent"] == "dsh"
                            && group["endpoint"] == menu["currentEndpoint"] =>
                    {
                        l.text("同一来源请在 DSH 中切换", "Use DSH for the same provider")
                    }
                    Action::Unavailable => l.text("暂不可用", "Unavailable"),
                    Action::Restart => l.text("需重启会话", "Restart required"),
                };
                let label = format!(
                    "{}{model}  ·  {suffix}\n    {detail}",
                    if action == Action::Current {
                        "✓  "
                    } else {
                        "    "
                    }
                );
                if action == Action::Restart {
                    let choice = json!({"role":m["role"],"name":group["name"],"endpoint":group["endpoint"],"target":target(group,m)});
                    list = list.child(self.model_button(
                        format!("model-{i}-{j}"),
                        label,
                        false,
                        window,
                        cx,
                        move |this, window, cx| {
                            if let Some(p) = this
                                .footer_popovers
                                .get_mut(&window.window_handle())
                                .filter(|p| p.menu == FooterMenu::Model)
                            {
                                p.model_choice = Some(choice.clone());
                                window.focus(&this.control_focus["model-cancel"]);
                                cx.notify();
                            }
                        },
                    ));
                } else {
                    list = list.child(
                        div()
                            .px(px(9.))
                            .py(px(7.))
                            .text_color(rgba(if action == Action::Current {
                                c.accent
                            } else {
                                c.muted
                            }))
                            .child(label),
                    );
                }
            }
        }
        body = body.child(list);
        if !self.wiring.is_detached(&p.session) && self.settings.is_none() {
            let agent = menu["agent"].as_str().unwrap_or_default().to_owned();
            let label = if claude {
                l.text("管理四档分配", "Manage tiers")
            } else {
                l.text("管理可切换模型", "Manage models")
            };
            body = body.child(self.model_button(
                "model-manage".into(),
                label.into(),
                false,
                window,
                cx,
                move |this, window, cx| {
                    this.dismiss_footer_popover(window, cx);
                    if this.settings.is_none() {
                        this.toggle_settings(window, cx);
                        if let Some((settings, _)) = &this.settings {
                            settings.update(cx, |s, cx| s.select_agent_tab(&agent, window, cx));
                        }
                    }
                },
            ));
        }
        div().child(
            body.id("model-groups")
                .max_h((viewport.height - px(65.)).max(px(48.)))
                .overflow_y_scroll(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Action, Command, InterfaceLocale, ModelFeedback, Value, action, confirm_label,
        confirmation, json, target,
    };
    pub(super) fn menu() -> Value {
        json!({"sessionId":"card","bindingId":"history","runId":"process","revision":3,
"agent":"antigravity","draftSafe":false,"used":100,
"current":{"source":"codex","providerId":"a","model":"first"},
"groups":[{"source":"codex","providerId":"a","name":"A","endpoint":"http://localhost",
"models":[{"id":"first","contextWindow":200},{"id":"next","contextWindow":500},{"id":"small","contextWindow":100}]}]})
    }
    #[test]
    fn role_confirmation_disambiguates_the_same_model() {
        let mut menu = menu();
        menu["agent"] = json!("claude-code");
        menu["currentRole"] = json!("opus");
        menu["currentEndpoint"] = json!("http://localhost");
        menu["groups"][0]["models"] = json!([{"id":"first","role":"opus","fits":true,"contextWindow":200},{"id":"first","role":"sonnet","fits":true,"contextWindow":200}]);
        let g = &menu["groups"][0];
        assert_eq!(action(&menu, g, &g["models"][0]), Action::Current);
        assert_eq!(action(&menu, g, &g["models"][1]), Action::Restart);
        let choice =
            json!({"name":"A","endpoint":g["endpoint"],"target":menu["current"],"role":"sonnet"});
        let Some(Command::ConfirmAgentModelSwitch { target, .. }) = confirmation(&menu, &choice, 9)
        else {
            panic!("missing confirmation")
        };
        assert_eq!(target.source, "claude-role/sonnet/codex");
        assert_eq!(target.model, "first");
    }
    #[test]
    fn codex_native_is_not_a_managed_restart_target() {
        let mut m = menu();
        m["agent"] = json!("codex");
        m["stableProvider"] = json!(true);
        m["currentEndpoint"] = json!("http://localhost");
        let native =
            json!({"source":"codex-native","providerId":"","native":true,"models":[{"id":""}]});
        let model = &native["models"][0];
        assert_eq!(action(&m, &native, model), Action::Unavailable);
        m["current"] = target(&native, model);
        m["reason"] = json!("codex-native");
        assert_eq!(action(&m, &native, model), Action::Current);
        let managed = &m["groups"][0];
        assert_eq!(
            action(&m, managed, &managed["models"][1]),
            Action::Unavailable
        );
    }

    #[test]
    fn current_capacity_and_source_are_distinct() {
        let mut m = menu();
        let g = m["groups"][0].clone();
        let models = &g["models"];
        assert_eq!(action(&m, &g, &models[0]), Action::Current);
        assert_eq!(action(&m, &g, &models[1]), Action::Restart);
        assert_eq!(action(&m, &g, &models[2]), Action::TooSmall);
        m["reason"] = json!("unverified");
        assert_eq!(action(&m, &g, &models[1]), Action::Unavailable);
        m["reason"] = Value::Null;
        m["agent"] = json!("codex");
        assert_eq!(action(&m, &g, &models[1]), Action::Unavailable);
    }
    #[test]
    fn confirmation_allows_draft_risk_but_rejects_changed_recipient() {
        let mut m = menu();
        let g = &m["groups"][0];
        let choice =
            json!({"name":"A","endpoint":g["endpoint"],"target":target(g,&g["models"][1])});
        assert_eq!(m["draftSafe"], false);
        assert!(confirmation(&m, &Value::Null, 7).is_none());
        let Some(Command::ConfirmAgentModelSwitch {
            request_id,
            session_id,
            run_id,
            binding_id,
            revision,
            target,
        }) = confirmation(&m, &choice, 7)
        else {
            panic!()
        };
        assert_eq!((request_id, revision), (7, 3));
        assert_eq!(
            (session_id.as_str(), run_id.as_str(), binding_id.as_str()),
            ("card", "process", "history")
        );
        assert_eq!(target.model, "next");
        m["groups"][0]["endpoint"] = json!("changed");
        assert!(confirmation(&m, &choice, 7).is_none());
        assert_eq!(confirm_label(true, InterfaceLocale::Chinese), "中断并切换");
        assert_eq!(confirm_label(false, InterfaceLocale::Chinese), "重启并切换");
    }
    #[test]
    fn late_switch_does_not_replace_recovery() {
        let mut f = ModelFeedback {
            request: 2,
            compact_models: None,
            state: "switching".into(),
            error: None,
        };
        for (id, state) in [
            (1, "switched"),
            (2, "restoring-original"),
            (2, "switching"),
            (2, "switched"),
        ] {
            f.accept(&json!({"requestId":id,"state":state}));
        }
        assert_eq!(f.state, "restoring-original");
        f.accept(&json!({"requestId":2,"state":"restored"}));
        f.accept(&json!({"requestId":2,"state":"switched"}));
        assert_eq!(f.state, "restored");
        assert!(!f.pending());
    }
}

#[cfg(all(test, debug_assertions))]
mod interaction {
    use super::{Command, RuntimeCommands, Workspace, json, tests};
    use gpui::{
        AppContext, Context, Entity, IntoElement, Modifiers, Render, TestAppContext, Window, div,
        prelude::*, px, size,
    };
    struct Card(Entity<Workspace>);
    impl Render for Card {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.0.update(cx, |w, cx| {
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .justify_end()
                    .child(w.terminal_hud(w.order.first().map(String::as_str), false, window, cx))
            })
        }
    }
    #[test]
    fn auto_compaction_locks_only_current_terminal_until_final_result() {
        let paired = std::env::var("MATOU_TEST_FOOTER_MENU").ok();
        let payload = paired.as_ref().map(|raw| serde_json::from_str::<super::Value>(raw).unwrap())
            .unwrap_or_else(|| json!({"model":"A","offer":{"sessionId":"card","requestId":0,"state":"auto-compact-ready",
            "runId":"run","bindingId":"binding","revision":7,"turnId":5,
            "target":{"source":"codex","providerId":"test","model":"B"}}}));
        let offer = payload["offer"].clone();
        let id = payload["offer"]["sessionId"].as_str().unwrap();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (_tx, rx) = async_channel::unbounded();
        let mut app = TestAppContext::single();
        let (view, cx) = app.add_window_view(|window, cx| {
            Card(cx.new(|cx| {
                let mut w = Workspace::with_launch_options(commands, rx, window, cx, None);
                w.domain_ready = true;
                w.transport_connected = true;
                w.session_frames.insert(id.into());
                w.recovery.insert(id.into(), super::RecoveryState::Ready);
                w.order.push(id.into());
                w.focused = Some(id.into());
                w.graph = json!({"nodes":[{"sessionId":id,"currentMode":"antigravity","model":payload["model"],"workStatus":"idle"}]});
                w.terminals.insert(id.into(), cx.new(crate::terminal_surface::TerminalSurface::new));
                w
            }))
        });
        drain();
        cx.update(|window, app| {
            view.read(app).0.clone().update(app, |w, cx| {
                let receive = |w: &mut Workspace, row, window: &mut Window, cx: &mut Context<Workspace>| {
                    let mut graph = w.graph.clone();
                    graph["agentModelResults"] = json!([row]);
                    w.receive_model_results(&mut graph, window, cx);
                };
                w.graph["nodes"][0]["workStatus"] = json!("needs-input");
                receive(w, offer.clone(), window, cx);
                assert!(drain().is_empty() && !w.model_pending(id));
                w.graph["nodes"][0]["workStatus"] = json!("idle");
                receive(w, offer.clone(), window, cx);
                receive(w, offer, window, cx);
                let commands = drain();
                assert!(matches!(commands.as_slice(), [Command::AutoCompactAgentSession { .. }]));
                if paired.is_some() {
                    println!("MATOU_CONFIRMED={}", serde_json::to_string(&commands[0]).unwrap());
                } else {
                    assert!(matches!(commands.as_slice(), [Command::AutoCompactAgentSession { turn_id: 5, revision: 7, target, .. }] if target.model == "B"));
                }
                assert!(w.model_pending(id));
                assert!(!w.terminals[id].read(cx).can_pause_for_compaction());
                receive(w, json!({"sessionId":id,"requestId":0,"state":"compacted"}), window, cx);
                assert!(!w.model_pending(id));
                assert!(w.terminals[id].read(cx).can_pause_for_compaction());
            });
        });
    }

    #[test]
    fn model_footer_manage_does_not_send_or_switch() {
        let mut menu = tests::menu();
        menu["workStatus"] = json!("idle");
        exercise_review(menu, "model-manage", "", false);
    }

    #[test]
    fn model_footer_opens_above_card_and_cancel_sends_nothing() {
        let mut menu = tests::menu();
        menu["workStatus"] = json!("needs-input");
        exercise_review(menu, "model-0-1", "next", false);
    }

    // Optional companion for the runtime PTY tests. Only a redacted menu enters
    // the view. The only output passed back is the actual recorded command.
    #[test]
    fn model_footer_host_menu() {
        let mut menu = tests::menu();
        menu["workStatus"] = json!("idle");
        if let Ok(raw) = std::env::var("MATOU_TEST_FOOTER_MENU") {
            let row: super::Value = serde_json::from_str(&raw).unwrap();
            if row["compact"].is_object() {
                let model = row["compact"]["target"]["model"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                exercise_review(row, "manual-compact", &model, true);
            } else if row["agent"] == "codex" {
                let (option, expected) = if row["groups"].as_array().unwrap().len() == 1 {
                    ("model-0-1", "gpt-5.3-codex".to_owned())
                } else {
                    let i = row["groups"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .position(|g| {
                            g["models"][0]["fits"] == true
                                && g["providerId"] != row["current"]["providerId"]
                        })
                        .unwrap();
                    (
                        ["model-0-0", "model-1-0"][i],
                        row["groups"][i]["models"][0]["id"]
                            .as_str()
                            .unwrap()
                            .to_owned(),
                    )
                };
                exercise_review(row, option, &expected, true);
            } else if row["agent"] == "claude-code" {
                let i = row["groups"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .position(|g| {
                        g["models"][0]["role"] == "sonnet" && g["models"][0]["fits"] == true
                    })
                    .unwrap();
                exercise_review(
                    row,
                    ["model-0-0", "model-1-0", "model-2-0", "model-3-0"][i],
                    "shared-model",
                    true,
                );
            } else if row["agent"] == "dsh" {
                let groups = row["groups"].as_array().unwrap();
                if groups.len() == 1 {
                    exercise_review(row, "model-0-1", "dsh-next", true);
                } else {
                    let i = groups
                        .iter()
                        .position(|g| g["models"][0]["id"] == "summary-b")
                        .unwrap();
                    exercise_review(row, ["model-0-0", "model-1-0"][i], "summary-b", true);
                }
            } else if row["current"]["source"] == "agy-google-oauth" {
                let expected = row["groups"][0]["models"][0]["id"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                exercise_review(row, "model-0-0", &expected, true);
            } else if row["groups"][1]["source"] == "agy-google-oauth" {
                let expected = row["groups"][1]["models"][0]["id"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                exercise_review(row, "model-1-0", &expected, true);
            } else if row["current"]["model"] == "two" {
                exercise_review(row, "model-0-0", "one", true);
            } else {
                exercise_review(row, "model-1-0", "two", true);
            }
        } else {
            exercise_review(menu, "model-0-1", "next", false);
        }
    }

    fn exercise_review(menu: super::Value, option_id: &'static str, expected: &str, paired: bool) {
        assert_eq!(menu["draftSafe"], false);
        let manual = option_id == "manual-compact";
        let session = menu["sessionId"].as_str().unwrap();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (_tx, rx) = async_channel::unbounded();
        let mut app = TestAppContext::single();
        let (view, cx) = app.add_window_view(|window, cx| {
            Card(cx.new(|cx| {
                let mut w = Workspace::with_launch_options(commands, rx, window, cx, None);
                w.domain_ready = true;
                w.locale = super::InterfaceLocale::Chinese;
                w.order.push(session.into());
                w.graph = json!({"nodes":[{"sessionId":session,"currentMode":menu["agent"],
                "model":menu["current"]["model"],"workStatus":menu["workStatus"],"manualSummaryModel":menu.get("compact").map(|v|v["target"]["model"].clone())}]});
                w
            }))
        });
        cx.simulate_resize(size(px(1180.), px(762.)));
        cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear();
        });
        drain();
        let mut previous = None;
        for attempt in 0..4 {
            let direct = manual && attempt != 1;
            let trigger = cx
                .debug_bounds(if direct {
                    "footer-compact"
                } else {
                    "footer-model"
                })
                .expect("model trigger");
            cx.simulate_click(trigger.center(), Modifiers::none());
            let sent = drain();
            let [
                Command::InspectAgentModels {
                    request_id,
                    session_id,
                },
            ] = sent.as_slice()
            else {
                panic!("Expected one fresh read-only lookup")
            };
            assert_eq!(session_id, session);
            assert_ne!(previous, Some(*request_id));
            previous = Some(*request_id);
            cx.update(|window, app| {
                view.read(app).0.clone().update(app, |w, cx| {
                    let mut row = menu.clone();
                    row["requestId"] = json!(request_id);
                    row["state"] = json!("menu");
                    w.receive_model_results(&mut json!({"agentModelResults":[row]}), window, cx);
                });
                window.refresh();
                window.draw(app).clear();
            });
            let panel = cx.debug_bounds("footer-model-menu").unwrap();
            assert!(panel.bottom() <= trigger.top());
            if !direct {
                let manage = cx
                    .debug_bounds("model-manage")
                    .expect("open the current agent settings");
                assert!(panel.contains(&manage.center()));
                if option_id == "model-manage" {
                    cx.simulate_click(manage.center(), Modifiers::none());
                    cx.update(|_, app| {
                        let w = view.read(app).0.read(app);
                        assert!(w.settings.is_some());
                        assert!(w.footer_popovers.is_empty());
                    });
                    assert!(!drain().iter().any(|command| matches!(
                        command,
                        Command::Input { .. } | Command::ConfirmAgentModelSwitch { .. }
                    )));
                    return;
                }
                let option = cx.debug_bounds(option_id).unwrap();
                assert!(panel.contains(&option.center()));
                cx.simulate_click(option.center(), Modifiers::none());
                cx.update(|window, app| {
                    window.refresh();
                    window.draw(app).clear();
                });
            }
            let confirm = cx.debug_bounds("model-confirm").unwrap();
            let warning = cx.debug_bounds("model-draft-warning").unwrap();
            assert!(warning.bottom() <= confirm.top());
            let label = if manual {
                "model-button-开始压缩"
            } else if menu["workStatus"] == "idle" {
                "model-button-重启并切换"
            } else {
                "model-button-中断并切换"
            };
            assert!(confirm.contains(&cx.debug_bounds(label).unwrap().center()));
            cx.update(|window, app| {
                let w = view.read(app).0.read(app);
                assert!(w.control_focus["model-cancel"].is_focused(window));
                assert!(
                    w.footer_popovers[&window.window_handle()]
                        .model_choice
                        .is_some()
                );
            });
            assert!(drain().is_empty());
            match attempt {
                0 => {
                    let cancel = cx.debug_bounds("model-cancel").unwrap();
                    cx.simulate_click(cancel.center(), Modifiers::none());
                }
                1 => cx.update(|window, app| {
                    view.read(app).0.clone().update(app, |w, cx| {
                        assert!(w.footer_popover_key(
                            &gpui::Keystroke::parse("escape").unwrap(),
                            window,
                            cx
                        ));
                    });
                }),
                2 => {
                    cx.simulate_click(confirm.center(), Modifiers::none());
                    let sent = drain();
                    assert_eq!(
                        matches!(sent.first(), Some(Command::CompactAgentSession { .. })),
                        manual
                    );
                    let [
                        Command::CompactAgentSession {
                            session_id,
                            target,
                            request_id,
                            ..
                        }
                        | Command::ConfirmAgentModelSwitch {
                            session_id,
                            target,
                            request_id,
                            ..
                        },
                    ] = sent.as_slice()
                    else {
                        panic!("Expected one switch and no terminal input")
                    };
                    assert_eq!(session_id, session);
                    assert_eq!(target.model, expected);
                    cx.update(|window, app| {
                        view.read(app).0.clone().update(app, |w, cx| {
                            assert!(w.model_pending(session));
                            assert!(w.control_focus["footer-model"].is_focused(window));
                            w.confirm_card_model(window, cx);
                        });
                    });
                    assert!(drain().is_empty());
                    if paired {
                        println!(
                            "MATOU_CONFIRMED={}",
                            serde_json::to_string(&sent[0]).unwrap()
                        );
                        return;
                    }
                    cx.update(|window,app|{
                        view.read(app).0.clone().update(app,|w,cx|{
                            for state in ["restoring-original","restored"]{
                                let mut graph=json!({"agentModelResults":[{"sessionId":session,"requestId":request_id,"state":state}]});
                                w.receive_model_results(&mut graph,window,cx);
                                assert_eq!(w.model_pending(session),state=="restoring-original");
                            }
                            assert_eq!(w.model_feedback[session].state,"restored");
                        });
                    });
                }
                _ => cx.simulate_keystrokes("enter"),
            }
            cx.update(|window, app| {
                window.refresh();
                window.draw(app).clear();
                let w = view.read(app).0.read(app);
                assert!(
                    !w.footer_popovers.contains_key(&window.window_handle()),
                    "attempt {attempt}"
                );
                assert!(!w.model_pending(session));
                assert_eq!(w.graph["nodes"][0]["workStatus"], menu["workStatus"]);
            });
            assert!(drain().is_empty());
        }
    }
}
