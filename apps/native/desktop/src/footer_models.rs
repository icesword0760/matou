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
    fn silent_success(&self) -> bool {
        self.error.is_none() && matches!(self.state.as_str(), "switched" | "model-set" | "effort-set")
    }
    fn pending(&self) -> bool {
        matches!(
            self.state.as_str(),
            "switching" | "restoring-original" | "compacting" | "setup"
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
        } else if state == "blocked" && result["reason"] == "claude-picker-unavailable" {
            "claude-picker-unavailable"
        } else if state == "blocked" && result["reason"] == "claude-selection-unconfirmed" {
            "claude-selection-unconfirmed"
        } else if state == "blocked" && result["reason"] == "official-draft-present" {
            "official-draft-present"
        } else if state == "blocked" && result["reason"] == "official-modal-open" {
            "official-modal-open"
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
            "model-set" => l.text(
                "本次会话已切换，下条消息生效。",
                "Model set for the next message.",
            ),
            "effort-set" => l.text(
                "已调整本次会话的推理强度，下条消息生效。",
                "Effort set for the next message in this session.",
            ),
            "setup" => l.text("等待终端确认…", "Waiting for confirmation…"),
            "switching" => l.text("切换中…", "Switching…"),
            "restoring-original" => l.text("正在恢复原模型…", "Restoring previous model…"),
            "switched" => l.text("已切换模型。", "Model switched."),
            "restored" => l.text(
                "新模型未能在原会话中启动，已恢复原模型。",
                "Could not start the new model in this session. Previous model restored.",
            ),
            "claude-picker-unavailable" => l.text(
                "Claude 模型菜单不可用，未切换。请回到输入框再试。",
                "Claude’s model menu was unavailable. Return to the prompt and try again.",
            ),
            "claude-selection-unconfirmed" => l.text(
                "Claude 尚未确认切换结果，请用 /model 核对。",
                "Claude hasn’t confirmed the change. Check /model.",
            ),
            "official-draft-present" => l.text(
                "检测到输入框中有未发送草稿，请先清空或复制后再切换模型。",
                "Unsent draft detected in the prompt. Clear or copy it before switching models.",
            ),
            "official-modal-open" => l.text(
                "终端正处于弹窗或非空闲状态，请先关闭弹窗或回到输入框后再切换。",
                "A terminal dialog or non-idle overlay is open. Return to the prompt before switching.",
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
    InPlace,
    Restart,
    TooSmall,
    Unavailable,
}
fn waiting_for_agent(status: &Value) -> bool {
    matches!(status.as_str(), Some("running" | "needs-input" | "checking-input" | "starting"))
}

fn is_hot_model_row(menu: &Value, group: &Value, model: &Value) -> bool {
    let status_ok = if model["hotSwap"] == true || model["officialInPlace"] == true {
        matches!(menu["workStatus"].as_str(), Some("idle" | "error"))
    } else {
        false
    };
    status_ok
        && group["unavailable"] != true
        && menu["reason"].is_null()
        && model["fits"] == true
        && group["source"] == menu["current"]["source"]
        && group["providerId"] == menu["current"]["providerId"]
        && target(group, model) != menu["current"]
}

fn is_hot_model_choice(menu: &Value, choice: &Value) -> bool {
    choice.get("sessionEffort").is_none()
        && choice["manual"] != true
        && menu["groups"].as_array().is_some_and(|groups| {
            groups.iter().any(|group| {
                group["name"] == choice["name"]
                    && group["endpoint"] == choice["endpoint"]
                    && group["models"].as_array().is_some_and(|models| {
                        models.iter().any(|model| {
                            target(group, model) == choice["target"]
                                && model["role"] == choice["role"]
                                && is_hot_model_row(menu, group, model)
                        })
                    })
            })
        })
}

fn action(menu: &Value, group: &Value, model: &Value) -> Action {
    if menu["agent"] == "codex"
        && group["source"] == "codex-native"
        && menu["current"] == target(group, model)
    {
        return Action::Current;
    }
    if group["native"] == true || group["unverified"] == true || group["unavailable"] == true {
        return Action::Unavailable;
    }
    if menu["current"] == target(group, model)
        && (menu["agent"] != "claude-code" || menu["currentRole"] == model["role"])
    {
        return Action::Current;
    }
    if waiting_for_agent(&menu["workStatus"]) {
        return Action::Unavailable;
    }
    // Same-provider third-party proxy hot-swap applies immediately without restarting the CLI.
    if is_hot_model_row(menu, group, model) {
        return Action::InPlace;
    }
    if menu["agent"] == "codex" && group["source"] == "codex-native" && group["official"] == true {
        if !menu["reason"].is_null()
            || !model["fits"].is_boolean()
            || !model["id"].as_str().is_some_and(|v| !v.is_empty())
            || !menu["revision"].is_u64()
        {
            return Action::Unavailable;
        }
        return if model["fits"] == true {
            Action::Restart
        } else {
            Action::TooSmall
        };
    }
    if menu["agent"] == "claude-code" && menu["nativePicker"] == true
        && model["nativeRole"] == true && model["fits"] == true
        && menu["current"]["model"] != model["id"]
    {
        return if menu["workStatus"] == "idle" { Action::InPlace } else { Action::Unavailable };
    }
    if menu["agent"] == "claude-code" && menu["liveModel"] == true {
        return if menu["workStatus"] != "idle"
            || !model["fits"].is_boolean()
            || group["providerId"] != menu["current"]["providerId"]
            || group["source"] != menu["current"]["source"]
        {
            Action::Unavailable
        } else if model["fits"] == true && menu["nativePicker"] == true
            && menu["nativeModels"].as_array().is_some_and(|ids| ids.contains(&model["id"])) {
            Action::InPlace
        } else if model["fits"] == true {
            Action::Restart
        } else {
            Action::TooSmall
        };
    }
    if menu["agent"] == "antigravity"
        && (menu["current"]["source"] == "agy-google-oauth"
            || group["source"] == "agy-google-oauth")
    {
        let pair = matches!(
            (menu["current"]["source"].as_str(), group["source"].as_str()),
            (Some("agy-google-oauth"), Some("agy-google-oauth" | "codex" | "claude-code" | "codex-subscription" | "antigravity-subscription"))
                | (Some("codex" | "claude-code" | "codex-subscription" | "antigravity-subscription"), Some("agy-google-oauth"))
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
        let fresh_official = menu["officialCodex"] == true && menu["freshCard"] == true;
        if !menu["currentEndpoint"].is_string()
            || (!fresh_official
                && menu["stableProvider"] != true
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
                && ((group["endpoint"] == menu["currentEndpoint"] && group["endpoint"] != "")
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

// Keep the original indices so a click still confirms the exact host row.
fn visible_models(menu: &Value) -> Vec<(usize, usize)> {
    let mut rows: Vec<(usize, usize)> = vec![];
    let mut seen = std::collections::HashMap::new();
    for (i, g) in menu["groups"].as_array().into_iter().flatten().enumerate() {
        for (j, m) in g["models"].as_array().into_iter().flatten().enumerate() {
            let key = (
                g["source"].as_str(),
                g["providerId"].as_str(),
                m["id"].as_str(),
            );
            let rank = match action(menu, g, m) {
                Action::Current => 3,
                Action::InPlace => 2,
                Action::Restart if menu["agent"] == "claude-code" && menu["nativePicker"] == true
                    && menu["nativeModels"].as_array().is_some_and(|ids| ids.contains(&m["id"])) => 0,
                Action::Restart => 2,
                Action::TooSmall => 1,
                Action::Unavailable => 0,
            };
            if let Some((index, previous)) = seen.get_mut(&key) {
                if rank > *previous {
                    rows[*index] = (i, j);
                    *previous = rank;
                }
            } else {
                seen.insert(key, (rows.len(), rank));
                rows.push((i, j));
            }
        }
    }
    // Show the active official group first so official Antigravity and Official
    // Codex cards present native models before third-party providers while keeping
    // original (group, model) indices intact for confirmation keys.
    if let Some(active_source) = menu["current"]["source"]
        .as_str()
        .filter(|s| matches!(*s, "agy-google-oauth" | "codex-native"))
    {
        rows.sort_by_key(|(i, _)| {
            if menu["groups"][*i]["source"] == active_source {
                0u8
            } else {
                1u8
            }
        });
    }
    rows
}

fn confirm_label(busy: bool, l: InterfaceLocale) -> &'static str {
    if busy {
        l.text("中断并切换", "Interrupt and switch")
    } else {
        l.text("重启并切换", "Restart and switch")
    }
}

fn effort_label(v: &Value, l: InterfaceLocale) -> &str {
    match v.as_str() {
        Some("none") => l.text("关闭", "Off"),
        Some(level) => crate::provider_settings::effort_label(level, l),
        None => l.text("模型默认", "Default"),
    }
}

fn native_effort(menu: &Value, level: &Value) -> bool {
    menu["hotEffort"] != true
        && menu["nativePicker"] == true
        && matches!(level.as_str(), Some("low" | "medium" | "high" | "max"))
        && menu["effortOptions"].as_array().is_some_and(|levels| levels.contains(level))
}

fn confirmation(menu: &Value, choice: &Value, request_id: u64) -> Option<Command> {
    let hot_effort = choice.get("sessionEffort").is_some() && menu["hotEffort"] == true;
    let hot_model = is_hot_model_choice(menu, choice);
    if !hot_effort && !hot_model && menu["nativePicker"] == true && menu["workStatus"] == "idle" {
        let target = &choice["target"];
        let level = choice.get("sessionEffort");
        let direct = if let Some(level) = level {
            *target == menu["current"] && *level != menu["currentEffort"]
                && native_effort(menu, level)
        } else {
            menu["groups"].as_array()?.iter().any(|g| g["models"].as_array().is_some_and(|rows|
                rows.iter().any(|m| action(menu,g,m)==Action::InPlace && *target==self::target(g,m))))
        };
        if direct {
            return Some(Command::SwitchClaudeInPlace {
                request_id,
                session_id: menu["sessionId"].as_str()?.into(),
                run_id: menu["runId"].as_str()?.into(),
                binding_id: menu["bindingId"].as_str()?.into(),
                revision: menu["revision"].as_u64()?,
                model: target["model"].as_str()?.into(),
                effort: level.and_then(Value::as_str).map(str::to_owned),
            });
        }
    }
    if let Some(level) = choice.get("sessionEffort") {
        let options = menu["effortOptions"].as_array()?;
        let effort_status_ok = menu["workStatus"] == "idle"
            || (menu["workStatus"] == "error" && menu["hotEffort"] == true);
        if !effort_status_ok
            || choice["target"] != menu["current"]
            || choice["role"] != menu["currentRole"]
            || level == &menu["currentEffort"]
            || level.is_null()
            || !options.contains(level)
        {
            return None;
        }
        return Some(Command::SetSessionEffort {
            request_id,
            session_id: menu["sessionId"].as_str()?.into(),
            run_id: menu["runId"].as_str()?.into(),
            binding_id: menu["bindingId"].as_str()?.into(),
            revision: menu["revision"].as_u64()?,
            target: serde_json::from_value(menu["current"].clone()).ok()?,
            role: menu["currentRole"].as_str().map(str::to_owned),
            level: level.as_str().map(str::to_owned),
        });
    }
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
                        && (matches!(action(menu, group, model), Action::Restart)
                            || is_hot_model_row(menu, group, model))
                })
            })
    });
    if !authorized {
        return None;
    }
    let mut selected = choice["target"].clone();
    if menu["agent"] == "claude-code" && menu["liveModel"] != true {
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
    pub(crate) fn setup_request(&self,id:&str)->Option<u64> {
        self.model_feedback.get(id).filter(|f| f.state=="setup").map(|f|f.request)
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
    // A menu is a snapshot. Coalesce graph changes during an outstanding
    // lookup and invalidate old confirmations before accepting another click.
    pub(crate) fn refresh_model_menu(&mut self, graph: &Value, window: &mut Window, cx: &mut Context<Self>) {
        let handle = window.window_handle();
        let Some(p) = self.footer_popovers.get(&handle).filter(|p| p.menu == FooterMenu::Model)
            else { return };
        let Some(next) = session_levels::node(session_levels::nodes(graph), &p.session) else {return};
        let Some(old) = self.graph_node(&p.session) else {return};
        let changed = ["modelRun","model","checkingInput","workStatus","currentMode","historyProviderSessionId"]
            .iter().any(|key| old[*key] != next[*key]);
        if !changed && !p.model_refresh_due {return}
        let p = self.footer_popovers.get_mut(&handle).unwrap();
        p.model_choice = None;
        p.error = None;
        p.model_refresh_due = p.request.is_some();
        if !p.model_refresh_due {
            self.request_models(window,cx);
        }
        cx.notify();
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
            if row["state"] == "catalog-updated" {
                let mut should_refresh = false;
                for p in self.footer_popovers.values_mut().filter(|p| {
                    p.menu == FooterMenu::Model
                        && p.request.is_none()
                        && p.result
                            .as_ref()
                            .is_some_and(|m| m["officialCatalogLoading"] == true)
                }) {
                    p.model_refresh_due = false;
                    should_refresh = true;
                }
                if should_refresh {
                    self.request_models(window, cx);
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
                let setup = feedback.state=="setup";
                if was_pending && !feedback.pending() && !feedback.silent_success() {
                    let message = feedback.display_label(self.locale);
                    if self.level_focus() == Some(id) {
                        self.show_card_notice(message.into(), cx);
                    }
                }
                if setup && self.level_focus()==Some(id) && self.settings.is_none() && self.dialog.is_none()
                    && let Some(terminal)=self.terminals.get(id) {
                    window.focus(&terminal.read(cx).focus);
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
        if p.request.is_some() || p.model_refresh_due {return}
        let (Some(menu), Some(choice)) = (&p.result, &p.model_choice) else {
            return;
        };
        if menu["sessionId"] != id
            || self.graph_node(&id).is_some_and(|node| waiting_for_agent(&node["workStatus"]))
        {
            return;
        }
        let Some(cmd) = confirmation(menu, choice, request) else {
            return;
        };
        let return_to_editor = matches!(cmd, Command::SwitchClaudeInPlace { .. })
            || (matches!(cmd, Command::SetSessionEffort { .. })
                && (menu["hotEffort"] == true || menu["currentRole"].is_string()))
            || (matches!(cmd, Command::ConfirmAgentModelSwitch { .. })
                && is_hot_model_choice(menu, choice));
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
            if return_to_editor && self.footer_session(window) == Some(id.as_str())
                && let Some(terminal) = self.terminals.get(&id)
            {
                window.focus(&terminal.read(cx).focus);
            }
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
            .when(primary, |b| b.bg(rgba((colors.accent & 0xffffff00) | 0x16)))
            .text_color(rgba(if primary { colors.accent } else { colors.text }))
            .cursor_pointer()
            .hover(move |s| s.bg(rgba((colors.accent & 0xffffff00) | 0x20)))
            .when(!label.is_empty(), |b| {
                b.child(
                    div()
                        .debug_selector(|| format!("model-button-{label}"))
                        .child(label),
                )
            });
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
            .w(px(if p.model_choice.is_some() { 380. } else { 318. })
                .min((viewport.width - px(24.)).max(px(1.))))
            .p(px(12.))
            .rounded(px(12.))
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
        if let Some(f) = self.model_feedback.get(&p.session).filter(|f| {
            !f.silent_success()
        }) {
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
            if menu["officialCodex"] == true {
                l.text("OpenAI 官方", "OpenAI Official")
            } else {
                l.text("本机原生", "Native")
            }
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
            } else if choice["target"]["source"] == "antigravity-subscription" {
                l.text("Antigravity 订阅", "Antigravity subscription")
            } else if choice["target"]["source"] == "codex-native" {
                l.text("OpenAI 官方", "OpenAI Official")
            } else {
                choice["name"].as_str().unwrap_or("—")
            };
            let next = choice["displayName"]
                .as_str()
                .or_else(|| choice["target"]["model"].as_str())
                .unwrap_or("—");
            let next = choice["role"]
                .as_str()
                .map_or_else(|| next.to_owned(), |role| format!("{next} · {role}"));
            let manual = choice["manual"] == true;
            let effort_change = choice.get("sessionEffort").is_some();
            let label = if effort_change {
                if menu["agent"] == "claude-code" && menu["liveModel"] != true {
                    l.text("应用", "Apply")
                } else {
                    l.text("重启并应用", "Restart and apply")
                }
            } else if manual {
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
            if effort_change {
                let impact = if menu["agent"] == "claude-code" && menu["liveModel"] != true {
                    l.text(
                        "从下一条消息起在当前卡片生效，不改变新卡默认设置。",
                        "Applies to this card from the next message. New card defaults stay unchanged.",
                    )
                } else if menu["freshCard"] == true {
                    l.text("仅重启这张空卡，不改变默认设置。请先复制未发送的草稿。", "Restart this empty card only. Copy unsent drafts first. Defaults stay unchanged.")
                } else {
                    l.text("仅重启当前会话并恢复历史，不改变默认设置。未发送的草稿可能丢失，请先复制。", "Restart this session with its history. Defaults stay unchanged. Copy unsent drafts first.")
                };
                body = body
                    .child(title(
                        l.text("调整当前会话的推理强度？", "Change session effort?")
                            .into(),
                    ))
                    .child(format!(
                        "{model} · {} → {}",
                        effort_label(&menu["currentEffort"], l),
                        effort_label(&choice["sessionEffort"], l)
                    ))
                    .child(note(impact.into()));
            } else if menu["freshCard"] == true && !manual {
                body = body
                    .child(
                        title(
                            l.text(
                                "重启这张空卡并切换模型？",
                                "Restart this empty card and switch models?",
                            )
                            .into(),
                        )
                        .debug_selector(|| "model-empty-card".into()),
                    )
                    .child(format!("{current} · {model} → {name} · {next}"))
                    .child(note(
                        l.text(
                            "只改当前卡片，不会自动发送消息。",
                            "Only this card changes. No message will be sent.",
                        )
                        .into(),
                    ))
                    .child(
                        title(
                            l.text(
                                "请先复制未发送的草稿，重启后可能丢失。",
                                "Copy any unsent draft before restarting.",
                            )
                            .into(),
                        )
                        .debug_selector(|| "model-draft-warning".into()),
                    );
            } else {
                body = body
                .child(title(if manual {l.text("用指定模型压缩当前会话？","Compact this session with the selected model?")} else {l.text("重启主会话并切换模型？","Restart the main session and switch models?")}.into()))
                .child(format!("{current} · {model} → {name} · {next}"))
                .child(impact)
                .child(l.text("待审批请求会中止，不会自动同意。已派出的独立任务继续运行。","Pending approvals stop without approval. Independent tasks continue."))
                .child(format!(
                    "{} {name} · {}",
                    l.text("历史接收方", "History recipient"),
                    if choice["target"]["source"] == "codex-subscription" {
                        l.text("ChatGPT 官方订阅", "ChatGPT subscription")
                    } else if choice["target"]["source"] == "antigravity-subscription" {
                        l.text("Antigravity 订阅", "Antigravity subscription")
                    } else if choice["target"]["source"] == "codex-native" {
                        l.text("OpenAI 官方（本机 Codex 登录）", "OpenAI Official (local Codex login)")
                    } else {
                        choice["endpoint"].as_str().unwrap_or("—")
                    }
                ))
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
        let visible = visible_models(menu);
        body = body.child(title(l.text("模型", "Model").into()));
        if visible.is_empty() {
            body = body.child(note(format!("{current} · {model}")));
        }
        if let Some(reason) = menu["reason"].as_str() {
            let hint = match reason {
                "native-override" => l.text(
                    "当前使用 Codex 临时选择，超出本卡的模型或档位配置。请用 /model 切回，重开后恢复卡片设置。",
                    "Temporary Codex choice outside this card’s allocation. Use /model to switch back. Reopening restores the card setting.",
                ),
                "catalog-conflict" => {
                    l.text("同名模型的上下文窗口冲突。", "Conflicting context limits.")
                }
                "codex-native" => l.text(
                    "本机会话请用 /model。",
                    "Use /model in this native session.",
                ),
                _ if menu["autoRecapUnverified"] == true => l.text(
                    "请在 DSH 的 /settings 关闭「打开会话时自动总结」，以免切换时自动发送历史。",
                    "Disable “Auto recap on open” in DSH /settings to prevent sending history on restart.",
                ),
                _ if menu["workStatus"] == "starting" => {
                    l.text("正在连接，请稍后重试。", "Connecting. Try again shortly.")
                }
                _ => l.text(
                    "当前连接暂不能切换模型。",
                    "Model switching unavailable for this connection.",
                ),
            };
            body = body.child(note(hint.into()));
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
        if menu["officialCatalogLoading"] == true && menu["reason"].is_null() {
            body = body.child(note(
                l.text("正在同步官方模型列表…", "Loading official models…")
                    .into(),
            ));
        }
        let mut list = div()
            .id("agent-model-options")
            .max_h((viewport.height - px(245.)).clamp(px(60.), px(330.)))
            .overflow_y_scroll();
        let mut heading = None;
        for (i, j) in visible {
            let group = &menu["groups"][i];
            let m = &group["models"][j];
            let provider = if group["source"] == "agy-google-oauth" {
                l.text("官方订阅", "Official subscription")
            } else if group["source"] == "codex-native" && group["official"] == true {
                l.text("OpenAI 官方", "OpenAI Official")
            } else {
                group["name"].as_str().unwrap_or(current)
            };
            if heading != Some(i) {
                let badge = crate::settings_shell::agent_settings::route_badge(group, menu["agent"].as_str().unwrap_or_default(), l);
                list = list.child(div().mt(px(5.)).mb(px(3.)).child(note(format!("{provider} · {badge}"))));
                heading = Some(i);
            }
            let name = m["displayName"]
                .as_str()
                .or_else(|| m["id"].as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(l.text("本机配置", "Native"));
            let state = action(menu, group, m);
            let detail = match state {
                Action::Unavailable if group["unavailable"] == true => {
                    l.text("订阅不可用", "Subscription unavailable").into()
                }
                Action::TooSmall => l.text("窗口不足", "Too small").into(),
                Action::Unavailable => match menu["workStatus"].as_str() {
                    Some("running") if menu["agent"]=="antigravity" && menu["bindingId"].is_null() =>
                        l.text("请先完成首次设置","Complete initial setup"),
                    Some("running") => l.text("回答结束后可切换", "Busy until reply ends"),
                    Some("needs-input") => l.text("请先处理确认", "Awaiting input"),
                    Some("checking-input") => l.text("正在确认输入", "Checking input"),
                    Some("starting") => l.text("正在连接", "Connecting"),
                    _ => l.text("当前连接不支持", "Not supported here"),
                }.into(),
                _ => match m["contextWindow"].as_u64() {
                    Some(1_048_576 | 1_000_000) => "1M".to_owned(),
                    Some(n) if n >= 1000 => format!("{}K", n / 1000),
                    _ => String::new(),
                },
            };
            let line = div()
                .flex()
                .items_center()
                .gap(px(7.))
                .w_full()
                .child(
                    div()
                        .w(px(12.))
                        .flex_none()
                        .child(if state == Action::Current { "✓" } else { "" }),
                )
                .child(div().flex_1().min_w_0().truncate().child(name.to_owned()))
                .child(note(detail));
            if p.request.is_none() && matches!(state, Action::InPlace | Action::Restart) {
                let mut choice = json!({"role":m["role"],"name":group["name"],"endpoint":group["endpoint"],"target":target(group,m)});
                if let Some(display) = m["officialDisplay"].as_str().or_else(|| m["displayName"].as_str()) {
                    choice["displayName"] = json!(display);
                }
                list = list.child(
                    self.model_button(
                        format!("model-{i}-{j}"),
                        String::new(),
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
                                if state == Action::InPlace {
                                    this.confirm_card_model(window,cx);
                                    return;
                                }
                                window.focus(&this.control_focus["model-cancel"]);
                                cx.notify();
                            }
                        },
                    )
                    .child(line),
                );
            } else {
                list = list.child(
                    div()
                        .debug_selector(|| format!("model-disabled-{i}-{j}"))
                        .px(px(9.))
                        .py(px(7.))
                        .rounded(px(6.))
                        .when(state == Action::Current, |b| {
                            b.bg(rgba((c.accent & 0xffffff00) | 0x12))
                        })
                        .text_color(rgba(if state == Action::Current {
                            c.accent
                        } else {
                            c.muted
                        }))
                        .child(line),
                );
            }
        }
        body = body.child(list);
        let effort_status_ok = menu["workStatus"] == "idle"
            || (menu["workStatus"] == "error" && menu["hotEffort"] == true);
        if effort_status_ok
            && let Some(levels) = menu["effortOptions"].as_array().filter(|v| !v.is_empty())
        {
            let live = menu["hotEffort"] == true
                || (menu["agent"] == "claude-code" && menu["liveModel"] != true);
            let mut row = div().flex().flex_wrap().gap(px(4.));
            for (i, level) in levels.iter().enumerate() {
                let current = menu["currentEffort"] == *level;
                let refreshing = p.request.is_some();
                let live = live || native_effort(menu, level);
                let choice = json!({"target":menu["current"],"role":menu["currentRole"],"sessionEffort":level});
                row = row.child(self.model_button(
                    format!("model-effort-{i}"),
                    effort_label(level, l).to_owned().into(),
                    current,
                    window,
                    cx,
                    move |this, window, cx| {
                        if !current && !refreshing
                            && let Some(p) = this
                                .footer_popovers
                                .get_mut(&window.window_handle())
                                .filter(|p| p.menu == FooterMenu::Model)
                        {
                            p.model_choice = Some(choice.clone());
                            if live {
                                this.confirm_card_model(window, cx);
                            } else {
                                window.focus(&this.control_focus["model-cancel"]);
                                cx.notify();
                            }
                        }
                    },
                ));
            }
            body = body
                .child(title(l.text("推理强度", "Reasoning").into()))
                .child(row);
            if menu["agent"] == "claude-code" && menu["currentEffort"] == "none" {
                body = body.child(note(l.text("思考已关闭。/model 不支持显示 none。", "Thinking is off. Claude’s /model has no none option and shows its own level.").into()));
            }
            if menu["agent"] == "antigravity" && menu["current"]["model"] == "gemini-4-neon"
                && matches!(menu["currentEffort"].as_str(), Some("low" | "medium")) {
                body = body.child(note(l.text("Neon 名称固定带 High，实际使用上方档位。","High is part of Neon’s native label. Requests use the selected level above.").into()));
            }
        } else if menu["reason"].is_null() && menu["workStatus"] != "idle" {
            body = body.child(note(
                l.text("会话空闲后可调整强度。", "Change effort when idle.")
                    .into(),
            ));
        }
        if !self.wiring.is_detached(&p.session) && self.settings.is_none() {
            let agent = menu["agent"].as_str().unwrap_or_default().to_owned();
            let label = l.text("管理模型　→", "Manage models　→");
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
    fn managed_subscription_round_trips_use_restart_without_exposing_pins() {
        for source in ["codex-subscription", "antigravity-subscription"] {
            let mut m = menu();
            m["workStatus"] = json!("idle");
            m["current"] = json!({"source":"agy-google-oauth","providerId":"","model":"local"});
            let group = json!({"source":source,"providerId":"account","endpoint":"","name":"Work"});
            let model = json!({"id":"same","contextWindow":256000,"fits":true});
            assert_eq!(action(&m,&group,&model), Action::Restart);
            m["current"] = target(&group,&model);
            let google = json!({"source":"agy-google-oauth","providerId":"","endpoint":"Google OAuth"});
            assert_eq!(action(&m,&google,&model), Action::Restart);
            m["agent"] = json!("dsh");
            m["currentEndpoint"] = json!("");
            m["dshManagedSwitch"] = json!(true);
            let mut second = group.clone();
            second["providerId"] = json!("second-account");
            assert_eq!(action(&m,&second,&model), Action::Restart);
            second["unavailable"] = json!(true);
            assert_eq!(action(&m,&second,&model), Action::Unavailable);
            let badge = crate::settings_shell::agent_settings::route_badge(
                &group, "dsh", InterfaceLocale::English,
            );
            assert_eq!(badge, "Cross-agent sub");
        }
    }

    #[test]
    fn unavailable_subscriptions_cannot_be_confirmed_from_stale_menu_choices() {
        for agent in ["codex", "antigravity", "dsh"] {
            for source in ["codex-subscription", "antigravity-subscription"] {
                let mut menu = menu();
                menu["agent"] = json!(agent);
                menu["workStatus"] = json!("idle");
                menu["current"] = json!({"source":source,"providerId":"work","model":"first"});
                let group = json!({
                    "name":"Account", "endpoint":"", "providerId":"work", "source":source,
                    "unavailable":true, "models":[{"id":"next","fits":true,"hotSwap":true,"contextWindow":512000}]
                });
                let model = &group["models"][0];
                assert_eq!(action(&menu, &group, model), Action::Unavailable);
                let choice = json!({"target":target(&group, model),"name":"Account","endpoint":""});
                menu["groups"] = json!([group]);
                assert!(confirmation(&menu, &choice, 1).is_none());
            }
        }
    }

    #[test]
    fn official_antigravity_shows_official_group_first_and_supports_official_model_and_effort_switches() {
        let m = json!({
            "sessionId": "card",
            "bindingId": "fresh:r1",
            "runId": "r1",
            "revision": 7,
            "agent": "antigravity",
            "workStatus": "idle",
            "used": 0,
            "current": {"source": "agy-google-oauth", "providerId": "", "model": "gemini-4-neon-high"},
            "effortOptions": ["low", "medium", "high", "xhigh"],
            "currentEffort": "high",
            "officialEffortOnly": true,
            "officialEffortTargets": {
                "low": "gemini-4-neon-low",
                "medium": "gemini-4-neon-medium",
                "high": "gemini-4-neon-high",
                "xhigh": "gemini-4-neon-xhigh"
            },
            "groups": [
                {
                    "source": "claude-code",
                    "providerId": "deepseek",
                    "name": "DeepSeek",
                    "endpoint": "https://api.deepseek.com",
                    "models": [
                        {"id": "deepseek-flash", "contextWindow": 1048576, "fits": true}
                    ]
                },
                {
                    "source": "agy-google-oauth",
                    "providerId": "",
                    "name": "Google OAuth",
                    "endpoint": "Google OAuth",
                    "models": [
                        {"id": "gemini-4-neon-high", "displayName": "Gemini 4 Neon", "contextWindow": 1048576, "fits": true},
                        {"id": "gemini-4-carbon-high", "displayName": "Gemini 4 Carbon", "contextWindow": 1048576, "fits": true},
                        {"id": "claude-opus-5-5-high", "displayName": "Claude Opus 5.5", "contextWindow": 1000000, "fits": true}
                    ]
                }
            ]
        });
        let rows = super::visible_models(&m);
        // Official group (index 1) is visually sorted ahead of third-party DeepSeek (index 0)
        // while keeping original indices intact.
        assert_eq!(rows, vec![(1, 0), (1, 1), (1, 2), (0, 0)]);
        let oauth = &m["groups"][1];
        assert_eq!(action(&m, oauth, &oauth["models"][0]), Action::Current);
        assert_eq!(action(&m, oauth, &oauth["models"][1]), Action::Restart);
        assert_eq!(action(&m, oauth, &oauth["models"][2]), Action::Restart);
        let deepseek = &m["groups"][0];
        assert_eq!(action(&m, deepseek, &deepseek["models"][0]), Action::Restart);

        // Official model switch confirms cleanly.
        let model_choice = json!({
            "name": "Google OAuth",
            "endpoint": "Google OAuth",
            "target": target(oauth, &oauth["models"][2])
        });
        assert!(matches!(
            confirmation(&m, &model_choice, 31),
            Some(Command::ConfirmAgentModelSwitch { target, .. })
                if target.source == "agy-google-oauth" && target.model == "claude-opus-5-5-high"
        ));

        // Official effort switch confirms explicit tiers and rejects Null (`模型默认`).
        let low_choice = json!({"target": m["current"], "sessionEffort": "low"});
        assert!(matches!(
            confirmation(&m, &low_choice, 32),
            Some(Command::SetSessionEffort { level: Some(level), .. }) if level == "low"
        ));
        let null_choice = json!({"target": m["current"], "sessionEffort": Value::Null});
        assert!(confirmation(&m, &null_choice, 33).is_none());
    }

    #[test]
    fn repeated_tiers_prefer_the_active_row_and_literal_switches_have_no_role() {
        let mut m = menu();
        m["agent"] = json!("claude-code");
        m["workStatus"] = json!("idle");
        m["currentRole"] = json!("sonnet");
        m["groups"][0]["models"] = json!([{"id":"first","role":"opus"},{"id":"first","role":"sonnet"},{"id":"first","role":"haiku"}]);
        assert_eq!(super::visible_models(&m), vec![(0, 1)]);
        m["currentRole"] = Value::Null;
        m["liveModel"] = json!(true);
        m["groups"][0]["models"] = json!([{"id":"first"},{"id":"next","fits":true}]);
        let g = &m["groups"][0];
        let choice =
            json!({"target":target(g,&g["models"][1]),"name":g["name"],"endpoint":g["endpoint"]});
        assert!(
            matches!(confirmation(&m,&choice,22),Some(Command::ConfirmAgentModelSwitch{target,..}) if target.model=="next" && target.source=="codex")
        );
        m["workStatus"] = json!("running");
        assert!(confirmation(&m, &choice, 23).is_none());
    }

    #[test]
    fn effort_confirmation_only_targets_the_current_idle_card() {
        for agent in ["claude-code", "antigravity", "codex", "dsh"] {
            let mut m = menu();
            m["agent"] = json!(agent);
            m["workStatus"] = json!("idle");
            m["effortOptions"] = json!(["high", "low"]);
            m["currentEffort"] = json!("low");
            let mut choice = json!({"target":m["current"],"sessionEffort":"high"});
            assert!(
                matches!(confirmation(&m,&choice,8), Some(Command::SetSessionEffort{level:Some(level),..}) if level=="high")
            );
            choice["sessionEffort"] = json!("max");
            assert!(confirmation(&m, &choice, 8).is_none());
            // "模型默认" (Null) is removed across all four agents.
            choice["sessionEffort"] = Value::Null;
            assert!(confirmation(&m, &choice, 8).is_none());
            m["workStatus"] = json!("running");
            choice["sessionEffort"] = json!("high");
            assert!(confirmation(&m, &choice, 8).is_none());
        }
    }

    #[test]
    fn official_codex_shows_official_group_first_and_requires_restart_confirmation() {
        let m = json!({
            "sessionId": "card",
            "bindingId": "fresh:r1",
            "runId": "r1",
            "revision": 9,
            "agent": "codex",
            "officialCodex": true,
            "freshCard": true,
            "workStatus": "idle",
            "used": 0,
            "currentEndpoint": "",
            "current": {"source": "codex-native", "providerId": "", "model": "gpt-6.3-astra"},
            "effortOptions": ["low", "medium", "high", "xhigh", "max"],
            "currentEffort": "low",
            "groups": [
                {
                    "source": "claude-code",
                    "providerId": "deepseek",
                    "name": "DeepSeek",
                    "endpoint": "https://api.deepseek.com/v1",
                    "models": [
                        {"id": "deepseek-v4-pro", "contextWindow": 1048576, "fits": true}
                    ]
                },
                {
                    "source": "codex-native",
                    "providerId": "",
                    "name": "OpenAI 官方",
                    "endpoint": "",
                    "official": true,
                    "models": [
                        {"id": "gpt-6.3-astra", "displayName": "GPT-6.3-Astra", "contextWindow": 872000, "fits": true},
                        {"id": "gpt-6.2-sol", "displayName": "GPT-6.2-Sol", "contextWindow": 872000, "fits": true}
                    ]
                }
            ]
        });
        assert_eq!(super::visible_models(&m), vec![(1, 0), (1, 1), (0, 0)]);
        let official = &m["groups"][1];
        assert_eq!(action(&m, official, &official["models"][0]), Action::Current);
        assert_eq!(action(&m, official, &official["models"][1]), Action::Restart);
        let third_party = &m["groups"][0];
        assert_eq!(action(&m, third_party, &third_party["models"][0]), Action::Restart);
        let switch_choice = json!({
            "name": "OpenAI 官方",
            "endpoint": "",
            "target": target(official, &official["models"][1])
        });
        assert!(matches!(
            confirmation(&m, &switch_choice, 41),
            Some(Command::ConfirmAgentModelSwitch { target, .. })
                if target.source == "codex-native" && target.model == "gpt-6.2-sol"
        ));
        let effort_choice = json!({"target": m["current"], "sessionEffort": "high"});
        assert!(matches!(
            confirmation(&m, &effort_choice, 42),
            Some(Command::SetSessionEffort { level: Some(level), .. }) if level == "high"
        ));
        let null_effort = json!({"target": m["current"], "sessionEffort": Value::Null});
        assert!(confirmation(&m, &null_effort, 43).is_none());
    }

    #[test]
    fn official_in_place_flags_enable_zero_modal_switching_while_cross_provider_keeps_restart() {
        // Official Antigravity with TUI-ready officialInPlace + hotEffort
        let agy = json!({
            "sessionId": "card",
            "bindingId": "fresh:r1",
            "runId": "r1",
            "revision": 7,
            "agent": "antigravity",
            "workStatus": "idle",
            "used": 0,
            "hotEffort": true,
            "officialEffortOnly": true,
            "current": {"source": "agy-google-oauth", "providerId": "", "model": "gemini-4-neon-high"},
            "effortOptions": ["low", "medium", "high", "xhigh"],
            "currentEffort": "high",
            "groups": [
                {
                    "source": "claude-code",
                    "providerId": "deepseek",
                    "name": "DeepSeek",
                    "endpoint": "https://api.deepseek.com",
                    "models": [
                        {"id": "deepseek-flash", "contextWindow": 1048576, "fits": true}
                    ]
                },
                {
                    "source": "agy-google-oauth",
                    "providerId": "",
                    "name": "Google OAuth",
                    "endpoint": "Google OAuth",
                    "models": [
                        {"id": "gemini-4-neon-high", "displayName": "Gemini Neon", "contextWindow": 1048576, "fits": true, "officialInPlace": true},
                        {"id": "gemini-4-carbon-high", "displayName": "Gemini Carbon", "contextWindow": 1048576, "fits": true, "officialInPlace": true}
                    ]
                }
            ]
        });
        let oauth = &agy["groups"][1];
        let deepseek = &agy["groups"][0];
        assert_eq!(action(&agy, oauth, &oauth["models"][0]), Action::Current);
        assert_eq!(action(&agy, oauth, &oauth["models"][1]), Action::InPlace);
        assert_eq!(action(&agy, deepseek, &deepseek["models"][0]), Action::Restart);
        let agy_choice = json!({
            "name": "Google OAuth",
            "endpoint": "Google OAuth",
            "target": target(oauth, &oauth["models"][1])
        });
        assert!(super::is_hot_model_choice(&agy, &agy_choice));
        assert!(matches!(
            confirmation(&agy, &agy_choice, 61),
            Some(Command::ConfirmAgentModelSwitch { target, .. })
                if target.source == "agy-google-oauth" && target.model == "gemini-4-carbon-high"
        ));

        // Third-party hot-swap and hot-effort remain available when workStatus is "error"
        // (e.g. immediately after a failed upstream request).
        let failed_tp = json!({
            "sessionId": "card",
            "bindingId": "b1",
            "runId": "r1",
            "revision": 7,
            "agent": "antigravity",
            "workStatus": "error",
            "used": 0,
            "hotEffort": true,
            "current": {"source": "claude-code", "providerId": "deepseek", "model": "deepseek-flash"},
            "effortOptions": ["none", "low", "high", "max"],
            "currentEffort": "high",
            "groups": [{
                "source": "claude-code",
                "providerId": "deepseek",
                "name": "DeepSeek",
                "endpoint": "https://api.deepseek.com/v1",
                "models": [
                    {"id": "deepseek-flash", "contextWindow": 1048576, "fits": true, "hotSwap": true},
                    {"id": "deepseek-v4-pro", "contextWindow": 1048576, "fits": true, "hotSwap": true}
                ]
            }]
        });
        let ds = &failed_tp["groups"][0];
        assert_eq!(action(&failed_tp, ds, &ds["models"][1]), Action::InPlace);
        let eff_choice = json!({"target": failed_tp["current"], "sessionEffort": "low"});
        assert!(matches!(
            confirmation(&failed_tp, &eff_choice, 62),
            Some(Command::SetSessionEffort { level: Some(level), .. }) if level == "low"
        ));

        // Official Codex with TUI-ready officialInPlace + hotEffort
        let codex = json!({
            "sessionId": "card",
            "bindingId": "fresh:r1",
            "runId": "r1",
            "revision": 9,
            "agent": "codex",
            "officialCodex": true,
            "freshCard": true,
            "workStatus": "idle",
            "used": 0,
            "hotEffort": true,
            "currentEndpoint": "",
            "current": {"source": "codex-native", "providerId": "", "model": "gpt-6.3-astra"},
            "effortOptions": ["low", "medium", "high", "xhigh", "max"],
            "currentEffort": "high",
            "groups": [
                {
                    "source": "claude-code",
                    "providerId": "deepseek",
                    "name": "DeepSeek",
                    "endpoint": "https://api.deepseek.com/v1",
                    "models": [
                        {"id": "deepseek-v4-pro", "contextWindow": 1048576, "fits": true}
                    ]
                },
                {
                    "source": "codex-native",
                    "providerId": "",
                    "name": "OpenAI 官方",
                    "endpoint": "",
                    "official": true,
                    "models": [
                        {"id": "gpt-6.3-astra", "displayName": "GPT-6.3-Astra", "contextWindow": 872000, "fits": true, "officialInPlace": true},
                        {"id": "gpt-6.2-sol", "displayName": "GPT-6.2-Sol", "contextWindow": 872000, "fits": true, "officialInPlace": true}
                    ]
                }
            ]
        });
        let official = &codex["groups"][1];
        let tp = &codex["groups"][0];
        assert_eq!(action(&codex, official, &official["models"][1]), Action::InPlace);
        assert_eq!(action(&codex, tp, &tp["models"][0]), Action::Restart);
        let codex_choice = json!({
            "name": "OpenAI 官方",
            "endpoint": "",
            "target": target(official, &official["models"][1])
        });
        assert!(super::is_hot_model_choice(&codex, &codex_choice));
        assert!(matches!(
            confirmation(&codex, &codex_choice, 62),
            Some(Command::ConfirmAgentModelSwitch { target, .. })
                if target.source == "codex-native" && target.model == "gpt-6.2-sol"
        ));

        // Draft guard blocked reason renders an explicit user-facing notice.
        let mut fb = super::ModelFeedback {
            request: 63,
            compact_models: None,
            state: "switching".into(),
            error: None,
        };
        fb.accept(&json!({
            "requestId": 63,
            "state": "blocked",
            "reason": "official-draft-present",
            "error": "检测到输入框中有未发送草稿，请先清空或复制后再切换模型"
        }));
        assert_eq!(fb.state, "official-draft-present");
        assert!(fb.display_label(InterfaceLocale::Chinese).contains("未发送草稿"));
    }

    #[test]
    fn third_party_hot_swap_and_hot_effort_bypass_native_picker_and_restart_modal() {
        // Antigravity via_chat third-party card: hot model + hot effort -> Action::InPlace + direct commands
        let agy = json!({
            "sessionId": "card",
            "bindingId": "fresh:r1",
            "runId": "r1",
            "revision": 5,
            "agent": "antigravity",
            "workStatus": "idle",
            "used": 100,
            "hotEffort": true,
            "current": {"source": "claude-code", "providerId": "ds", "model": "deepseek-flash"},
            "effortOptions": ["none", "low", "high", "max"],
            "currentEffort": "high",
            "groups": [{
                "source": "claude-code",
                "providerId": "ds",
                "name": "DeepSeek",
                "endpoint": "https://api.deepseek.com/v1",
                "models": [
                    {"id": "deepseek-flash", "contextWindow": 1048576, "fits": true},
                    {"id": "deepseek-v4-pro", "contextWindow": 1048576, "fits": true, "hotSwap": true}
                ]
            }]
        });
        let g = &agy["groups"][0];
        assert_eq!(action(&agy, g, &g["models"][1]), Action::InPlace);
        let model_choice = json!({"name": "DeepSeek", "endpoint": "https://api.deepseek.com/v1", "target": target(g, &g["models"][1])});
        assert!(matches!(
            confirmation(&agy, &model_choice, 51),
            Some(Command::ConfirmAgentModelSwitch { target, .. }) if target.model == "deepseek-v4-pro"
        ));
        let effort_choice = json!({"target": agy["current"], "sessionEffort": "low"});
        assert!(matches!(
            confirmation(&agy, &effort_choice, 52),
            Some(Command::SetSessionEffort { level: Some(level), .. }) if level == "low"
        ));

        // Claude direct third-party with hotSwap + hotEffort uses Gateway commands instead of PTY SwitchClaudeInPlace!
        let claude = json!({
            "sessionId": "card",
            "bindingId": "b1",
            "runId": "r1",
            "revision": 5,
            "agent": "claude-code",
            "workStatus": "idle",
            "liveModel": true,
            "nativePicker": true,
            "nativeModels": ["deepseek-flash", "deepseek-v4-pro"],
            "hotEffort": true,
            "used": 0,
            "current": {"source": "claude-code", "providerId": "ds", "model": "deepseek-flash"},
            "effortOptions": ["none", "low", "high", "max"],
            "currentEffort": "high",
            "groups": [{
                "source": "claude-code",
                "providerId": "ds",
                "name": "DeepSeek",
                "endpoint": "https://api.deepseek.com/anthropic",
                "models": [
                    {"id": "deepseek-flash", "contextWindow": 1048576, "fits": true},
                    {"id": "deepseek-v4-pro", "contextWindow": 1048576, "fits": true, "hotSwap": true}
                ]
            }]
        });
        let cg = &claude["groups"][0];
        let c_model = json!({"name": "DeepSeek", "endpoint": "https://api.deepseek.com/anthropic", "target": target(cg, &cg["models"][1])});
        assert!(matches!(
            confirmation(&claude, &c_model, 53),
            Some(Command::ConfirmAgentModelSwitch { target, .. }) if target.model == "deepseek-v4-pro"
        ));
        let c_effort = json!({"target": claude["current"], "sessionEffort": "max"});
        assert!(matches!(
            confirmation(&claude, &c_effort, 54),
            Some(Command::SetSessionEffort { level: Some(level), .. }) if level == "max"
        ));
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
    fn model_success_is_silent_but_failure_and_rollback_are_visible() {
        let (commands, _drain) = RuntimeCommands::recording_for_test();
        let (_tx, rx) = async_channel::unbounded();
        let mut app = TestAppContext::single();
        let (view,cx)=app.add_window_view(|window,cx|Card(cx.new(|cx|{
            let mut w=Workspace::with_launch_options(commands,rx,window,cx,None);
            w.domain_ready=true; w.order.push("card".into()); w.focused=Some("card".into());
            w.graph=json!({"nodes":[{"sessionId":"card","currentMode":"antigravity","workStatus":"idle"}]});
            w
        })));
        cx.update(|window,app|view.read(app).0.clone().update(app,|w,cx|{
            for (state,visible) in [("switched",false),("model-set",false),("effort-set",false),("blocked",true),("restored",true),("unconfirmed",true)] {
                w.permission_toast=None;
                w.model_feedback.insert("card".into(),super::ModelFeedback{state:"switching".into(),request:55,compact_models:None,error:None});
                w.receive_model_results(&mut json!({"agentModelResults":[{"sessionId":"card","requestId":55,"state":state}]}),window,cx);
                assert_eq!(w.permission_toast.is_some(),visible,"{state}");
                assert!(!w.model_pending("card"));
            }
        }));
    }

    #[test]
    fn agy_setup_enter_reaches_the_switch_not_the_chat() {
        use crate::terminal_surface::{SurfaceEvent,SurfaceEventKind,TerminalSurface};
        let (commands,drain)=RuntimeCommands::recording_for_test();
        let (_tx,rx)=async_channel::unbounded();
        let mut app=TestAppContext::single();
        let (view,cx)=app.add_window_view(|window,cx|Card(cx.new(|cx|{
            let mut w=Workspace::with_launch_options(commands,rx,window,cx,None);
            w.domain_ready=true;w.transport_connected=true;
            w.commands.set_test_connection(w.runtime_generation,crate::runtime_bridge::ConnectionPhase::Ready);
            w.order.push("card".into());w.focused=Some("card".into());
            w.session_frames.insert("card".into());w.recovery.insert("card".into(),super::RecoveryState::Ready);
            w.graph=json!({"nodes":[{"sessionId":"card","currentMode":"antigravity","workStatus":"starting"}]});
            w.terminals.insert("card".into(),cx.new(TerminalSurface::new));
            w.model_feedback.insert("card".into(),super::ModelFeedback{state:"switching".into(),request:42,compact_models:None,error:None});w
        })));
        drain();
        cx.update(|window,app|view.read(app).0.clone().update(app,|w,cx|{
            let event=|bytes:Vec<u8>|SurfaceEvent{generation:w.runtime_generation,kind:SurfaceEventKind::Input(bytes)};
            let enter=event(vec![13]);let chat=event(b"draft".to_vec());
            w.handle_surface_event("card",&enter,cx);assert!(drain().is_empty());
            w.receive_model_results(&mut json!({"agentModelResults":[{"sessionId":"card","requestId":42,"state":"setup"}]}),window,cx);
            assert!(w.model_pending("card"));
            w.handle_surface_event("card",&chat,cx);assert!(drain().is_empty());
            w.handle_surface_event("card",&enter,cx);
            let sent=drain();assert_eq!(sent.len(),1);
            let command=serde_json::to_value(&sent[0]).unwrap();assert_eq!(command["AgentSetupInput"]["request_id"],42);assert_eq!(command["AgentSetupInput"]["bytes"],json!([13]));
        }));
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
    fn fresh_provider_menu_clicks_change_only_the_current_run() {
        let mut menu = tests::menu();
        menu["agent"] = json!("claude-code");
        menu["liveModel"] = json!(true);
        menu["workStatus"] = json!("idle");
        menu["current"]["source"] = json!("claude-code");
        menu["groups"][0]["source"] = json!("claude-code");
        menu["groups"][0]["models"][1]["fits"] = json!(true);
        menu["effortOptions"] = json!(["low", "high", "max"]);
        menu["currentEffort"] = json!("high");
        exercise_review(menu.clone(), "model-0-1", "next", false);
        exercise_review(menu.clone(), "model-effort-2", "max", false);
        menu["nativePicker"] = json!(true);
        menu["nativeModels"] = json!(["first","next"]);
        exercise_review(menu.clone(), "model-0-1", "next", false);
        exercise_review(menu.clone(), "model-effort-2", "max", false);
        // Third-party Gateway hot-swap applies immediately without modal or PTY picker!
        menu["hotEffort"] = json!(true);
        menu["groups"][0]["models"][1]["hotSwap"] = json!(true);
        exercise_review(menu.clone(), "model-0-1", "next", false);
        exercise_review(menu, "model-effort-2", "max", false);
    }

    #[test]
    fn open_menu_tracks_status_without_repeated_lookups() {
        let mut menu = tests::menu();
        menu["workStatus"] = json!("idle");
        exercise_review(menu, "test-menu-refresh", "", false);
    }

    #[test]
    fn model_footer_manage_does_not_send_or_switch() {
        let mut menu = tests::menu();
        menu["workStatus"] = json!("idle");
        exercise_review(menu, "model-manage", "", false);
    }

    #[test]
    fn disabled_subscription_rows_ignore_clicks_on_fresh_and_bound_cards() {
        for agent in ["antigravity", "codex", "dsh"] {
            for fresh in [true, false] {
                let mut menu = tests::menu();
                menu["agent"] = json!(agent);
                menu["freshCard"] = json!(fresh);
                menu["workStatus"] = json!("idle");
                menu["stableProvider"] = json!(true);
                menu["dshManagedSwitch"] = json!(true);
                menu["currentEndpoint"] = menu["groups"][0]["endpoint"].clone();
                menu["groups"][0]["models"][1]["fits"] = json!(true);
                menu["groups"].as_array_mut().unwrap().push(json!({
                    "name":"Account", "endpoint":"", "providerId":"work",
                    "source":"antigravity-subscription", "unavailable":true,
                    "models":[{"id":"gemini-pro","fits":false,"contextWindow":512000}]
                }));
                exercise_review(menu, "model-disabled-1-0", "gemini-pro", false);
            }
        }
    }

    #[test]
    fn model_footer_disables_busy_rows_and_cancel_sends_nothing() {
        let mut menu = tests::menu();
        for status in ["running", "needs-input", "idle"] {
            menu["workStatus"] = json!(status);
            exercise_review(menu.clone(), "model-0-1", "next", false);
        }
    }

    // Drive the same footer for synthetic menus and menus collected from a running CLI.
    #[test]
    fn four_agent_first_message_switch_and_effort() {
        if let Ok(raw) = std::env::var("MATOU_FOOTER_STEP") {
            let step: super::Value = serde_json::from_str(&raw).unwrap();
            let m = &step["menu"];
            let target = &step["target"];
            let (selector, expected) = if let Some(level) = step["level"].as_str() {
                assert_eq!(target, &m["current"]);
                let i = m["effortOptions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .position(|v| v == level)
                    .unwrap();
                (format!("model-effort-{i}"), level)
            } else {
                let (i, j) = super::visible_models(m)
                    .into_iter()
                    .find(|&(i, j)| {
                        let group = &m["groups"][i];
                        super::target(group, &group["models"][j]) == *target
                    })
                    .expect("requested model not visible");
                (format!("model-{i}-{j}"), target["model"].as_str().unwrap())
            };
            exercise_review(
                m.clone(),
                Box::leak(selector.into_boxed_str()),
                expected,
                true,
            );
            return;
        }
        for agent in ["antigravity", "codex", "dsh", "claude-code"] {
            let mut m = tests::menu();
            m["freshCard"] = json!(true);
            m["agent"] = json!(agent);
            m["workStatus"] = json!("idle");
            m["bindingId"] = json!("fresh:process");
            m["used"] = json!(0);
            m["currentEndpoint"] = m["groups"][0]["endpoint"].clone();
            m["groups"][0]["models"][1]["fits"] = json!(true);
            m["dshManagedSwitch"] = json!(true);
            m["liveModel"] = json!(agent == "claude-code");
            m["effortOptions"] = json!(["low", "high"]);
            m["currentEffort"] = json!("low");
            exercise_review(m.clone(), "model-0-1", "next", false);
            exercise_review(m, "model-effort-1", "high", false);
        }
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
                let group = &row["groups"][i];
                if super::target(group, &group["models"][0]) == row["current"] {
                    let visible = super::visible_models(&row);
                    assert_eq!(visible.len(), 1);
                    let (g, m) = visible[0];
                    assert_eq!(row["groups"][g]["models"][m]["role"], row["currentRole"]);
                    exercise_review(row, "model-manage", "shared-model", false);
                    println!("MATOU_SINGLE_MODEL");
                    return;
                }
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
            if option_id == "model-disabled-1-0" {
                let row = cx.debug_bounds(option_id).expect("disabled subscription stays visible");
                assert!(panel.contains(&row.center()));
                assert!(cx.debug_bounds("model-1-0").is_none());
                assert!(cx.debug_bounds("model-0-1").is_some(), "API target should remain enabled");
                cx.simulate_click(row.center(), Modifiers::none());
                cx.update(|window, app| {
                    window.refresh();
                    window.draw(app).clear();
                });
                assert!(cx.debug_bounds("model-confirm").is_none());
                assert!(drain().is_empty());
                return;
            }
            if option_id == "test-menu-refresh" {
                cx.update(|window, app| {
                    view.read(app).0.clone().update(app, |w, cx| {
                        let handle=window.window_handle();
                        w.footer_popovers.get_mut(&handle).unwrap().model_choice=Some(json!({"target":"old"}));
                        let mut graph=w.graph.clone();
                        graph["nodes"][0]["workStatus"]=json!("running");
                        w.refresh_model_menu(&graph,window,cx);
                        assert!(w.footer_popovers[&handle].model_choice.is_none());
                        let sent=drain();
                        let [Command::InspectAgentModels{request_id,..}]=sent.as_slice() else { panic!("expected refresh") };
                        w.graph=graph.clone();
                        w.refresh_model_menu(&graph,window,cx);
                        graph["nodes"][0]["workStatus"]=json!("idle");
                        w.refresh_model_menu(&graph,window,cx);
                        w.graph=graph.clone();
                        assert!(drain().is_empty());
                        let reply=|request:&u64,status:&str| json!({"agentModelResults":[{"sessionId":session,"requestId":request,"state":"menu","workStatus":status}]});
                        w.receive_model_results(&mut reply(request_id,"running"),window,cx);
                        w.refresh_model_menu(&graph,window,cx);
                        let sent=drain();
                        let [Command::InspectAgentModels{request_id,..}]=sent.as_slice() else {panic!("expected coalesced update")};
                        w.receive_model_results(&mut reply(request_id,"idle"),window,cx);
                        w.refresh_model_menu(&graph,window,cx);
                        assert!(drain().is_empty());
                        assert_eq!(w.footer_popovers[&handle].result.as_ref().unwrap()["workStatus"],"idle");
                    });
                });
                return;
            }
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
                if super::waiting_for_agent(&menu["workStatus"]) {
                    assert!(cx.debug_bounds(option_id).is_none());
                    assert!(cx.debug_bounds("model-effort-0").is_none());
                    assert!(cx.debug_bounds("model-confirm").is_none());
                    assert!(drain().is_empty());
                    println!("MATOU_BUSY_DISABLED");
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
            let immediate = if option_id.starts_with("model-effort-") {
                menu["hotEffort"] == true
                    || (menu["agent"] == "claude-code" && menu["liveModel"] != true)
                    || super::native_effort(&menu, &json!(expected))
            } else {
                menu["groups"].as_array().is_some_and(|groups| {
                    groups.iter().any(|g| {
                        g["models"].as_array().is_some_and(|models| {
                            models.iter().any(|m| {
                                m["id"] == expected && super::is_hot_model_row(&menu, g, m)
                            })
                        })
                    })
                }) || (menu["nativePicker"] == true
                    && menu["nativeModels"]
                        .as_array()
                        .is_some_and(|models| models.contains(&json!(expected))))
            };
            if immediate {
                let sent = drain();
                if matches!(sent.as_slice(), [Command::SetSessionEffort{level:Some(level),..}] if level == expected) {
                    assert!(menu["hotEffort"] == true || menu["agent"] == "claude-code");
                    assert!(cx.debug_bounds("model-confirm").is_none());
                    if paired { println!("MATOU_CONFIRMED={}", serde_json::to_string(&sent[0]).unwrap()); }
                    return;
                }
                if matches!(sent.as_slice(), [Command::ConfirmAgentModelSwitch { session_id, target, .. }]
                    if session_id == session && target.model == expected)
                {
                    assert!(cx.debug_bounds("model-confirm").is_none());
                    if paired { println!("MATOU_CONFIRMED={}", serde_json::to_string(&sent[0]).unwrap()); }
                    return;
                }
                assert!(matches!(sent.as_slice(), [Command::SwitchClaudeInPlace { session_id,model,effort,.. }]
                    if session_id == session && effort.as_deref().unwrap_or(model)==expected));
                if paired {
                    println!("MATOU_CONFIRMED={}", serde_json::to_string(&sent[0]).unwrap());
                }
                assert!(cx.debug_bounds("model-confirm").is_none());
                return;
            }
            let confirm = cx.debug_bounds("model-confirm").unwrap();
            if option_id.starts_with("model-effort-") {
                assert!(drain().is_empty());
                cx.simulate_click(confirm.center(), Modifiers::none());
                let sent = drain();
                assert!(
                    matches!(sent.as_slice(),[Command::SetSessionEffort{level:Some(level),..}] if level==expected)
                );
                if paired {
                    println!(
                        "MATOU_CONFIRMED={}",
                        serde_json::to_string(&sent[0]).unwrap()
                    );
                }
                return;
            }
            if menu["freshCard"] == true {
                assert!(
                    cx.debug_bounds("model-empty-card").is_some(),
                    "empty card must not claim to restore history"
                );
            }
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
