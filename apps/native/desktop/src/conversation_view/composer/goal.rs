use super::*;
use crate::conversation_style::ConversationStyle;
use gpui_component::{Sizable, button::{Button, ButtonVariants}};
use matou_native_runtime::protocol::{CommandSource, Discovery, GoalChoice, GoalDecision, GoalInput, GoalPhase, GoalUsage, GoalView};

pub(super) fn summary(view: &GoalView, l: InterfaceLocale) -> String {
    if let GoalUsage::Native { can_query } = view.usage {
        return match (can_query, view.phase) {
            (true, GoalPhase::None) => l.text("设置或查询目标", "Set or inspect goal"),
            (true, GoalPhase::Active) => l.text("目标已设置", "Goal set"),
            (true, GoalPhase::Complete) => l.text("目标已完成", "Goal completed"),
            (true, _) => l.text("可查询原生目标", "Check goal in Claude"),
            (false, GoalPhase::Active) => l.text("本轮目标", "Goal for this task"),
            (false, _) => l.text("设置目标，确认后执行", "Set goal and confirm to run"),
        }
        .into();
    }
    let label = match view.phase {
        GoalPhase::None => return l.text("设置或查看目标", "Set or view a goal").into(),
        GoalPhase::Active => l.text("进行中", "Active"),
        GoalPhase::Inactive => l.text("等待恢复", "Waiting for resume"),
        GoalPhase::Paused => l.text("已暂停", "Paused"),
        GoalPhase::Blocked if view.allows(GoalChoice::Extend) => l.text("已达轮次上限", "Round limit reached"),
        GoalPhase::BudgetLimited if view.allows(GoalChoice::Resume) => l.text("等待恢复", "Waiting for resume"),
        GoalPhase::BudgetLimited => l.text("已达预算", "Budget reached"),
        GoalPhase::UsageLimited => l.text("用量受限", "Usage limited"),
        GoalPhase::Blocked => l.text("等待处理", "On hold"),
        GoalPhase::Complete => l.text("已完成", "Complete"),
    };
    match view.usage {
        GoalUsage::Native {..} => label.into(),
        GoalUsage::Rounds { rounds, limit } => format!("{label} · {rounds}/{limit}{}", l.text(" 轮", " rounds")),
        GoalUsage::Tokens { used, budget: Some(limit) } => format!("{label} · {used}/{limit} tokens"),
        GoalUsage::Tokens { used, budget: None } => format!("{label} · {used} tokens · {}", l.text("未设上限", "No budget")),
    }
}

pub(super) fn feedback(choice: GoalChoice, l: InterfaceLocale) -> &'static str {
    match choice {
        GoalChoice::Read => l.text(
            "已读取目标状态，可用 /goal 查看",
            "Goal status refreshed. Inspect it with /goal.",
        ),
        GoalChoice::StartNative => l.text("已确认设置目标", "Goal confirmed."),
        GoalChoice::Start(_) | GoalChoice::StartTokens(_) => l.text("目标已设置，可用 /goal 查看", "Goal set. View it with /goal."),
        GoalChoice::ExtendTokens => l.text("预算已增加，尚未恢复", "Budget increased. Still on hold."),
        GoalChoice::Edit => l.text("目标已修改，尚未恢复", "Goal updated. Still on hold."),
        GoalChoice::Extend => l.text("已增加 3 轮，尚未恢复", "Added 3 rounds. Still on hold."),
        GoalChoice::Resume => l.text("目标已恢复", "Goal resumed."),
        GoalChoice::Pause => l.text("目标已暂停", "Goal paused."),
        GoalChoice::Clear => l.text("目标已清除", "Goal cleared."),
    }
}

#[derive(Clone, Copy)]
pub(super) enum ButtonAction {
    Cancel,
    Write(bool),
    Ask(GoalChoice),
    Confirm(GoalChoice),
}

pub(super) struct Panel {
    pub title: String,
    pub detail: String,
    pub buttons: Vec<(&'static str, ButtonAction)>,
}

impl Composer {
    pub(super) fn current_goal(&self) -> Option<(Key, &GoalView)> {
        let index = self
            .catalog
            .as_ref()?
            .entries
            .iter()
            .position(|e| matches!(e.id.as_str(), "dsh-goal" | "codex-goal" | "native-goal"))?;
        let key = self.key(index);
        let view = self.goal(&key)?;
        (!matches!(view.phase, GoalPhase::None | GoalPhase::Complete) && !view.objective.is_empty())
            .then_some((key, view))
    }
    fn goal(&self, key: &Key) -> Option<&GoalView> {
        self.lookup(key)?;
        if key.id == "codex-goal" {
            return self.catalog.as_ref()?.control.codex_goal.as_ref().filter(|v| v.ticket == key.version);
        }
        let (_, Discovery::Ready(items)) = self.discovery.as_ref()? else { return None };
        items.iter().find_map(|item| match &item.source {
            CommandSource::DshGoal(view) | CommandSource::NativeGoal(view) if view.ticket == key.version => Some(view),
            _ => None,
        })
    }
}

impl ConversationView {
    pub(crate) fn goal_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.locked() { return None; }
        let (key, view) = self.composer.current_goal()?;
        let style = ConversationStyle::resolve(&self.skin);
        let l = self.strip_locale;
        let width = self.composer_width() - 32.;
        let icon = |path| svg().path(path).size(px(14.)).text_color(rgba(style.tertiary));
        let button = |id: &'static str, glyph, tip: &'static str, action, cx: &mut Context<Self>| {
            let key = key.clone();
            Button::new(id).debug_selector(move || id.into()).ghost().with_size(px(28.))
                .size(px(28.)).rounded(px(999.)).p_0().tooltip(tip).child(icon(glyph))
                .on_click(cx.listener(move |v, _, w, cx| v.goal_action(key.clone(), action, w, cx)))
        };
        let mut bar = div().debug_selector(|| "composer-goal".into())
            .w_full().min_w_0().flex().items_center().min_h(px(36.)).gap(px(10.))
            .pl(px(12.)).pr(px(5.)).py(px(4.)).rounded(px(12.))
            .bg(rgba(style.card_bg)).shadow(style.soft_shadow())
            .border(px(0.5)).border_color(rgba(style.border_l1)).text_size(px(13.));
        let mut actions = div().flex_none().flex().items_center().gap(px(8.));
        if let Some((_, editor)) = &self.composer.goal_editor {
            let input = editor.read(cx);
            let lines = input.text.lines().count().clamp(1, 4) as f32;
            bar = bar.child(div().flex_1().min_w_0().h(px(8. + 20. * lines)).child(editor.clone())
                .capture_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                    let k = &e.keystroke;
                    if k.key != "escape" && (k.key != "enter" || k.modifiers.shift) { return; }
                    if let Some((key, editor)) = v.composer.goal_editor.clone() {
                        if editor.read(cx).composing() { return; }
                        w.prevent_default();
                        cx.stop_propagation();
                        if !e.is_held {
                            v.goal_action(key, if k.key == "escape" { Dock::Cancel } else { Dock::Save }, w, cx);
                        }
                    }
                })));
            actions = actions
                .child(button("goal-save", "icons/check.svg", l.text("保存目标", "Save goal"), Dock::Save, cx))
                .child(button("goal-cancel", "icons/x.svg", l.text("取消编辑", "Cancel edit"), Dock::Cancel, cx));
        } else {
            let title = match view.phase {
                _ if matches!(view.usage, GoalUsage::Native { can_query:false }) => l.text("本轮目标","Task objective"),
                _ if matches!(view.usage, GoalUsage::Native { can_query:true }) => l.text("原生目标","Claude goal"),
                GoalPhase::Active => l.text("进行中的目标", "Ongoing goal"),
                GoalPhase::Blocked if view.allows(GoalChoice::Extend) => l.text("已达轮次上限", "Limit reached"),
                GoalPhase::BudgetLimited if view.allows(GoalChoice::Resume) => l.text("等待恢复", "On hold"),
                GoalPhase::BudgetLimited => l.text("已达预算", "Budget reached"),
                GoalPhase::UsageLimited => l.text("用量受限", "Usage limited"),
                GoalPhase::Blocked => l.text("待处理的目标", "Goal on hold"),
                _ => l.text("已暂停的目标", "Paused goal"),
            };
            let inspect = key.clone();
            bar = bar.child(div().id("goal-status").flex_1().min_w_0().flex().items_center().gap(px(10.))
                .cursor_pointer()
                .child(icon("icons/goal.svg").flex_none())
                .child(div().flex_none().line_height(px(24.)).font_weight(FontWeight::MEDIUM)
                    .text_color(rgba(style.text)).child(title))
                .when(width > 255., |d| d.child(div().min_w_0().truncate().line_height(px(20.))
                    .text_color(rgba(style.secondary)).child(view.objective.clone())))
                .on_click(cx.listener(move |v, _, w, cx| v.goal_action(inspect.clone(), Dock::Inspect, w, cx))));
            if view.allows(GoalChoice::Edit) && width > 235. {
                actions = actions.child(button("goal-edit", "icons/pencil.svg",
                    l.text("编辑目标", "Edit goal"), Dock::Edit, cx));
            }
            if view.allows(GoalChoice::Clear) && width > 235. {
                actions = actions.child(button("goal-clear", "icons/trash-2.svg",
                    l.text("清除目标", "Clear goal"), Dock::Change(GoalChoice::Clear), cx));
            }
            if matches!(view.usage, GoalUsage::Native {..}) {
                actions = actions.child(button("goal-inspect","icons/chevron-down.svg",l.text("查看目标","View goal"), Dock::Inspect,cx));
            } else {
            actions = actions.child(if view.phase == GoalPhase::Active {
                button("goal-pause", "icons/pause.svg", l.text("暂停目标", "Pause goal"),
                    Dock::Change(GoalChoice::Pause), cx)
            } else if view.allows(GoalChoice::ExtendTokens) && !view.allows(GoalChoice::Resume) {
                button("goal-extend", "icons/plus.svg", l.text("增加预算", "Increase budget"),
                    Dock::Change(GoalChoice::ExtendTokens), cx)
            } else if view.allows(GoalChoice::Extend) {
                button("goal-extend", "icons/plus.svg", l.text("增加 3 轮", "Add 3 rounds"),
                    Dock::Change(GoalChoice::Extend), cx)
            } else {
                button("goal-resume", "icons/play.svg", l.text("恢复目标", "Resume goal"),
                    Dock::Change(GoalChoice::Resume), cx)
            });
            }
        }
        Some(div().w_full().max_w(px(style.composer_width)).px(px(16.)).pb(px(6.)).child(bar.child(actions)))
    }

    fn goal_action(&mut self, key: Key, action: Dock, w: &mut Window, cx: &mut Context<Self>) {
        if self.locked() || self.composer.pending.is_some() || self.composer.submitted.is_some() { return; }
        if matches!(action, Dock::Cancel) {
            self.composer.goal_editor = None;
            w.focus(&self.input.focus);
            cx.notify();
            return;
        }
        self.composer.close();
        let Some(view) = self.composer.goal(&key) else { return };
        let Some(mut op) = self.setting_op(key.clone()) else { return };
        match action {
            Dock::Edit if view.allows(GoalChoice::Edit) => {
                let body = view.objective.clone();
                let editor = cx.new(|cx| {
                    let mut e = crate::rename_input::RenameInput::instructions(body, cx.focus_handle(), cx);
                    e.set_composer_skin(&self.skin);
                    e.set_inline_document_layout(px(4.));
                    e.set_document_typography(px(13.), px(20.));
                    e
                });
                w.focus(&editor.read(cx).focus);
                self.composer.goal_editor = Some((key, editor));
            }
            Dock::Save => {
                let Some((selected, editor)) = &self.composer.goal_editor else { return };
                let e = editor.read(cx);
                let objective = e.text.trim();
                if selected != &key || !self.permission_idle() || e.composing() || !view.allows(GoalChoice::Edit) {
                    self.composer.feedback = Some(self.strip_locale.text("目标已变化或正在执行，请重新核对",
                        "The goal has changed or is running. Check it again.").into());
                } else if objective.is_empty() || objective.len() > 16 * 1024 {
                    self.composer.feedback = Some(self.strip_locale.text("目标不能为空或过长", "Enter a shorter, nonempty goal.").into());
                } else if objective == view.objective {
                    self.composer.goal_editor = None;
                } else {
                    op.goal = Some(GoalDecision::InlineEdit(objective.into()));
                    self.bind(op);
                }
                w.focus(&self.input.focus);
            }
            Dock::Inspect | Dock::Change(_) => {
                if let Dock::Change(choice) = action { op.goal = Some(GoalDecision::Confirm(choice)); }
                self.open_goal(op, cx);
                w.focus(&self.input.focus);
            }
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn open_goal(&mut self, mut op: Submit, cx: &mut Context<Self>) {
        op.expected_turn = None;
        self.composer.activate(0);
        self.composer.menu = Some(Menu::Confirm(op));
        cx.notify();
    }

    pub(super) fn goal_panel(&self, op: &Submit, text: &str) -> Panel {
        use ButtonAction::*;
        use GoalChoice::*;
        let l = self.strip_locale;
        let mut p = Panel {
            title: l.text("目标已变化", "Goal changed").into(),
            detail: l.text("请重新打开 /goal，草稿已保留。", "Reopen /goal. Your draft is saved.").into(),
            buttons: vec![(l.text("取消", "Cancel"), Cancel)],
        };
        let Some(view) = self.composer.goal(&op.binding.key) else { return p; };
        p.title = summary(view, l);
        p.detail = view.objective.clone();
        let Some(input) = op.binding.goal_input(text) else {
            p.detail = l.text("输入 /goal 查看目标。修改请用 /goal edit 加上新目标。",
                "Use /goal to view the goal or /goal edit followed by a new objective.").into();
            return p;
        };
        if self.composer.rich || self.composer.selected.as_ref().is_some_and(|s| s.key != op.binding.key) {
            p.detail = l.text("请先处理已选的材料或指令。", "Finish the selected attachment or command first.").into();
            return p;
        }
        match input {
            GoalInput::View if op.goal.is_none() => {
                let can_write = text.is_empty() || op.binding.token.is_some();
                if let GoalUsage::Native { can_query } = view.usage {
                    p.detail = match (can_query,view.phase) {
                        (true,GoalPhase::None) => l.text("确认后 Claude 会自行继续执行，可能多次消耗额度。可随时查询。","Claude may run multiple paid requests after confirmation. Check here for updates.").into(),
                        (true,_) => format!("{}\n{}",view.objective,l.text("停止本轮会保留目标。","Stopping the turn does not clear the goal. Check for the latest state.")),
                        (false,GoalPhase::Active) => format!("{}\n{}",view.objective,l.text("可停止本轮。Agent 未提供目标暂停和完成状态。","You can stop this task. No goal pause or completion status is available.")),
                        (false,_) => l.text("输入目标并确认后才执行。此 Agent 不提供目标进度查询。","Enter an objective and confirm to run. Goal status is unavailable.").into(),
                    };
                    if view.allows(Read) {
                        p.buttons
                            .push((l.text("查询状态", "Check status"), Confirm(Read)));
                    }
                } else if view.phase == GoalPhase::None {
                    p.title = l.text("尚未设置目标", "No goal set").into();
                    p.detail = if view.token_goal() {
                        l.text("输入 /goal 和目标内容。确认预算后才会开始。", "Type /goal and your objective. Confirm the token budget to start.")
                    } else {
                        l.text("输入 /goal 和目标内容。确认轮次后才会开始。", "Type /goal and your objective. Confirm the round limit to start.")
                    }.into();
                }
                if can_write && (view.allows(StartNative) || view.allows(Start(1)) || view.allows(StartTokens(2_000))) {
                    p.buttons.push((l.text("填写新目标", "Write a new goal"), Write(false)));
                }
                if can_write && view.allows(Edit) {
                    p.buttons.push((l.text("修改目标", "Edit goal"), Write(true)));
                }
                for (choice, label) in [
                    (Pause, l.text("暂停目标", "Pause goal")),
                    (Extend, l.text("增加 3 轮", "Add 3 rounds")),
                    (ExtendTokens, l.text("增加预算", "Increase budget")),
                    (Resume, l.text("恢复目标", "Resume goal")),
                    (Clear, l.text("清除目标", "Clear goal")),
                ] {
                    if view.allows(choice) { p.buttons.push((label, Ask(choice))); }
                }
            }
            GoalInput::New(body) if view.allows(StartNative) => {
                p.title = l.text("开始自动执行目标？", "Start this goal?").into();
                p.detail=format!("{}\n{body}",l.text("可能连续请求模型并产生费用。此处无法限制轮次和用量，可停止当前轮。","This may incur repeated charges. No round or usage limit can be set here. You can stop the current turn."));
                p.buttons.push((
                    l.text("确认并开始", "Confirm and start"),
                    Confirm(StartNative),
                ));
            }
            GoalInput::New(body) if view.allows(StartTokens(2_000)) => {
                p.title = l.text("累计用量达到多少后暂停？", "When should Codex pause?").into();
                p.detail = format!("{body}\n{}", l.text(
                    "确认后会自动执行多轮。每次请求结束后才检查用量，首轮也可能超出所选值。实际费用按服务商账单计算。",
                    "Runs automatically. Usage is checked after requests, so even the first can exceed this amount. Your provider determines charges."
                ));
                for (budget, label) in [(2_000, "2,000 tokens"), (8_000, "8,000 tokens"), (32_000, "32,000 tokens")] {
                    p.buttons.push((label, Confirm(StartTokens(budget))));
                }
            }
            GoalInput::New(body) if view.allows(Start(1)) => {
                p.title = if view.phase == GoalPhase::Complete {
                    l.text("替换已完成的目标并开始？", "Replace the completed goal and start?")
                } else {
                    l.text("开始目标？", "Start this goal?")
                }.into();
                p.detail = format!("{}\n{body}", l.text("会自动执行并消耗用量。可用 /goal 暂停。", "Runs automatically and uses quota. Pause with /goal."));
                for (n, label) in [(1, l.text("只运行 1 轮", "Run 1 round")),
                    (3, l.text("最多 3 轮", "Up to 3 rounds")), (10, l.text("最多 10 轮", "Up to 10 rounds"))] {
                    p.buttons.push((label, Confirm(Start(n))));
                }
            }
            GoalInput::Edit(body) if view.allows(Edit) => {
                p.title = l.text("修改目标并保持暂停？", "Update goal and keep on hold?").into();
                p.detail = format!("{}\n→ {body}", view.objective);
                p.buttons.push((l.text("确认修改", "Update goal"), Confirm(Edit)));
            }
            _ => {
                let choice = match input { GoalInput::Control(c) => Some(c), _ => op.goal.as_ref().map(GoalDecision::choice) };
                let Some(choice) = choice.filter(|c| input.confirm(view, *c).is_some()) else {
                    p.detail = if view.phase == GoalPhase::Active {
                        l.text("已有目标正在执行。用 /goal pause 暂停后再修改。", "Use /goal pause before editing this active goal.")
                    } else {
                        l.text("当前目标不能执行此操作。用 /goal 查看可用操作。", "Use /goal to see available actions for this goal.")
                    }.into();
                    return p;
                };
                let (title, label) = match choice {
                    Pause if view.token_goal() => (l.text("暂停后续执行？当前轮仍会继续。", "Pause future turns? The current turn will continue."),
                        l.text("确认暂停", "Pause goal")),
                    Pause => (l.text("暂停目标并中断当前轮？", "Pause the goal and interrupt this round?"), l.text("确认暂停", "Pause goal")),
                    Resume => (l.text("恢复后会自动执行并消耗用量", "Resuming runs automatically and uses quota"), l.text("确认恢复", "Resume goal")),
                    Extend => (l.text("增加 3 轮，暂不恢复？", "Add 3 rounds and stay on hold?"), l.text("确认增加", "Add rounds")),
                    ExtendTokens => (l.text("再留 8,000 tokens，暂不恢复？", "Allow 8,000 more tokens and stay on hold?"),
                        l.text("确认增加", "Increase budget")),
                    Clear => (l.text("清除当前目标？会话记录保留。", "Clear this goal and keep the chat history?"), l.text("确认清除", "Clear goal")),
                    _ => return p,
                };
                p.title = title.into();
                p.detail = format!("{}\n{}", summary(view, l), view.objective);
                if choice == ExtendTokens && let Some(budget) = view.extended_token_budget() {
                    p.detail.push_str(&format!("\n{} {budget} tokens", l.text("新预算", "New budget")));
                }
                p.buttons.push((label, Confirm(choice)));
            }
        }
        p
    }

    pub(super) fn choose_goal(&mut self, mut op: Submit, i: usize, cx: &mut Context<Self>) {
        let text = self.input.draft.read(cx).text.clone();
        if i == 0 || !self.input_ready(true) || self.input.composing(cx)
            || !self.input.authority.as_ref().is_some_and(|d| d.generation == op.generation
                && d.version == op.version && d.text == text) { return; }
        let panel = self.goal_panel(&op, &text);
        match panel.buttons.get(i).map(|b| b.1) {
            Some(ButtonAction::Write(edit)) => {
                let Some(view) = self.composer.goal(&op.binding.key) else { return };
                let word = if edit { format!("/goal edit {}", view.objective) } else { "/goal ".into() };
                if self.input.draft.read(cx).composer_cursor() != Some(text.len()) {
                    self.composer.feedback = Some(self.strip_locale.text("请将光标移到末尾", "Move the cursor to the end.").into());
                    return;
                }
                self.composer.selected = None;
                self.input.draft.update(cx, |e, cx| e.complete_word(0..text.len(), &word, cx));
            }
            Some(ButtonAction::Ask(choice)) => {
                op.goal = Some(GoalDecision::Confirm(choice));
                self.open_goal(op, cx);
            }
            Some(ButtonAction::Confirm(choice)) => {
                if choice != GoalChoice::Pause && !self.permission_idle() {
                    self.composer.feedback = Some(self.strip_locale.text(
                        "请等当前操作结束后再更改目标", "Wait for the current task to finish.").into());
                    return;
                }
                op.goal = Some(GoalDecision::Confirm(choice));
                self.bind(op);
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy)]
enum Dock { Inspect, Edit, Save, Cancel, Change(GoalChoice) }
