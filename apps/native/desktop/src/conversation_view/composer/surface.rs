use super::*;
use crate::conversation_style::ConversationStyle;
use gpui_component::{
    Icon, IconName, Sizable,
    button::{Button, ButtonCustomVariant, ButtonVariants},
};

const SKILL_ROW_HEIGHT: f32 = 36.;
const COMMAND_ROW_HEIGHT: f32 = 34.;

pub(super) fn control_width(window: &Window, text: &str, weight: FontWeight) -> f32 {
    let mut font = window.text_style().font();
    font.weight = weight;
    let run = TextRun {
        len: text.len(), font, color: rgba(0).into(),
        background_color: None, underline: None, strikethrough: None,
    };
    f32::from(window.text_system().shape_line(text.to_owned().into(), px(13.), &[run], None).width).ceil()
}

// Skills form one group. The heading and search scroll with the list.
// GPUI applies keyboard reveals during prepaint,
// so build around the destination on that frame, then follow the wheel.
fn menu_window(
    scroll: &ScrollHandle,
    count: usize,
    reveal: Option<usize>,
    row_height: f32,
) -> std::ops::Range<usize> {
    // Cover a full viewport on either side, including the leading controls
    // and room for a page with an expanded draft before its first layout.
    let radius = (f32::from(scroll.bounds().size.height).max(720.) / row_height).ceil() as usize;
    let anchor = reveal.unwrap_or_else(|| {
        (-f32::from(scroll.offset().y) / row_height) as usize
    }).min(count);
    anchor.saturating_sub(radius)..(anchor + radius + 1).min(count)
}

fn command_icon(entry: &Entry, color: u32) -> AnyElement {
    let asset = match entry.kind {
        Kind::File if entry.id == "file" => "icons/photo.svg",
        Kind::File | Kind::Reference => "icons/document.svg",
        Kind::CopyReply => "icons/copy.svg",
        Kind::Archive | Kind::Export => "icons/download.svg",
        Kind::Diff => "icons/git-branch.svg",
        Kind::Model => return model_icon(color).into_any_element(),
        Kind::Permission => return permission_icon(color).into_any_element(),
        Kind::Command(_) => match entry.id.as_str() {
            "dsh-goal" | "codex-goal" | "native-goal" => "icons/target.svg",
            "session-plan" | "acp-plan" => "icons/plan.svg",
            "acp-usage" => "icons/graph-ring.svg",
            "dsh-feedback" | "codex-feedback" => "icons/send.svg",
            "compact" | "compact-task" => "icons/compact.svg",
            "codex-review" => "icons/search.svg",
            "agent-panel" | "card-action" => match entry.native.as_str() {
                "theme" | "color" => "icons/palette.svg",
                "keybindings" | "keymap" => "icons/keyboard.svg",
                "dictate" => "icons/voice.svg",
                "plan-mode" => "icons/plan.svg",
                "new" => "icons/plus.svg",
                "clear" => "icons/history.svg",
                "files" | "open" | "projects" | "workspace" | "artifact" | "ide" => "icons/folder.svg",
                "details" => "icons/graph-ring.svg",
                "handoff" => "icons/copy-plus.svg",
                "instructions" => "icons/book-open.svg",
                "save-draft" => "icons/document.svg",
                "side" | "btw" => "icons/layers.svg",
                "rename" => "icons/pencil.svg",
                "resume" | "recap" | "rewind" => "icons/history.svg",
                "fork" | "branch" | "worktree" => "icons/git-branch.svg",
                "config" | "settings" | "effort" | "fast" => "icons/settings-2.svg",
                "usage" | "context" | "cost" | "tokens" => "icons/graph-ring.svg",
                "plugin" | "plugins" | "skills" => "icons/layers.svg",
                "model" => return model_icon(color).into_any_element(),
                "permissions" | "permission" => return permission_icon(color).into_any_element(),
                _ => return div().w(px(14.)).text_center().child("/").into_any_element(),
            },
            _ => return div().w(px(14.)).text_center().child("/").into_any_element(),
        },
        Kind::Skill => "icons/layers.svg",
        Kind::Directory => "icons/folder.svg",
    };
    svg().path(asset).size(px(14.)).text_color(rgba(color)).into_any_element()
}

fn model_icon(color: u32) -> impl IntoElement {
    canvas(|_, _, _| (), move |bounds, _, window, _| {
        let at = |x, y| bounds.origin + point(px(x), px(y));
        let mut stack = PathBuilder::stroke(px(1.2));
        stack.move_to(at(2., 4.));
        stack.cubic_bezier_to(at(14., 4.), at(2., 0.75), at(14., 0.75));
        stack.line_to(at(14., 12.));
        stack.cubic_bezier_to(at(2., 12.), at(14., 15.25), at(2., 15.25));
        stack.close();
        for y in [4., 8.] {
            stack.move_to(at(2., y));
            stack.cubic_bezier_to(at(14., y), at(2., y + 3.25), at(14., y + 3.25));
        }
        if let Ok(path) = stack.build() {
            window.paint_path(path, rgba(color));
        }
    }).size(px(16.))
}

fn permission_icon(color: u32) -> impl IntoElement {
    canvas(|_, _, _| (), move |bounds, _, window, _| {
        let at = |x, y| bounds.origin + point(px(x), px(y));
        let mut shield = PathBuilder::stroke(px(1.));
        shield.move_to(at(7., 1.));
        shield.line_to(at(12., 3.));
        shield.line_to(at(12., 6.));
        shield.curve_to(at(7., 13.), at(12., 11.));
        shield.curve_to(at(2., 6.), at(2., 11.));
        shield.line_to(at(2., 3.));
        shield.close();
        shield.move_to(at(4.5, 5.5));
        shield.line_to(at(9.5, 5.5));
        shield.move_to(at(4.5, 8.));
        shield.line_to(at(7.5, 8.));
        if let Ok(path) = shield.build() {
            window.paint_path(path, rgba(color));
        }
    }).size(px(14.))
}

#[derive(IntoElement)]
struct PermissionInfo {
    detail: String,
    width: f32,
    style: ConversationStyle,
    menu_open: bool,
}

impl RenderOnce for PermissionInfo {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = window.use_keyed_state("permission-info-focus", cx, |_, cx| {
            cx.focus_handle().tab_stop(true)
        }).read(cx).clone();
        let focused = focus.is_focused(window);
        div()
            .id("composer-permission-info")
            .debug_selector(|| "composer-current-permission".into())
            .absolute().inset_0().size_full()
            .track_focus(&focus)
            .on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default())
            .when(!self.menu_open && focused, |anchor| {
                anchor.child(div()
                    .debug_selector(|| "composer-permission-detail".into())
                    .absolute().bottom(relative(1.)).left_0().mb(px(4.))
                    .w(px(self.width)).px(px(8.)).py(px(4.))
                    .rounded(px(6.)).bg(rgba(self.style.input_bg))
                    .shadow(self.style.soft_shadow())
                    .text_color(rgba(self.style.text)).text_size(px(12.)).line_height(px(18.))
                    .child(self.detail.clone()))
            })
            .when(!self.menu_open && !focused, |anchor| {
                anchor.tooltip(move |w, cx| {
                    crate::conversation_input::wrapped_tooltip(
                        self.detail.clone(),
                        px(self.width),
                        w,
                        cx,
                    )
                })
            })
    }
}

impl ConversationView {
    pub(super) fn tail_confirmation(&self) -> (&'static str, [&'static str; 3]) {
        let locale = self.strip_locale;
        (
            locale.text(
                "压缩后会把以下内容作为新任务发送，可能产生用量",
                "After compaction this starts a new task and may incur usage",
            ),
            [
                locale.text("压缩并发送任务", "Compact and send"),
                locale.text("仅压缩，保留文字", "Compact only, keep text"),
                locale.text("取消", "Cancel"),
            ],
        )
    }

    pub(crate) fn composer_width(&self) -> f32 {
        (f32::from(self.list.viewport_bounds().size.width)
            - 2. * crate::conversation_style::COMPOSER_GUTTER)
            .min(crate::conversation_style::COMPOSER_WIDTH)
    }
    pub(crate) fn composer_control_gap(&self) -> f32 {
        if self.composer_width() <= 576. { 8. } else { 12. }
    }
    pub(in crate::conversation_view) fn shows_composer_tools(&self) -> bool {
        self.composer.catalog.as_ref().is_some_and(|c| {
            match c.status {
                Status::Unsupported => false,
                Status::Loading | Status::Failed => true,
                Status::Ready => c.references || c.entries.iter().any(|e| !e.exact_only),
            }
        })
    }

    pub(crate) fn composer_placeholder(&self) -> &'static str {
        let locale = self.strip_locale;
        let Some(c) = self.composer.catalog.as_ref().filter(|c| c.status == Status::Ready) else {
            return locale.text("输入消息…", "Message…");
        };
        let commands = c.entries.iter().any(|e| !e.exact_only && !matches!(e.kind, Kind::Reference | Kind::Directory | Kind::File));
        match (commands, c.references) {
            (true, true) => locale.text(
                "发消息，/ 调用指令，@ 引用文件或目录",
                "Message, / commands, @ files or folders",
            ),
            (true, false) => locale.text("发消息，/ 调用指令", "Message, / commands"),
            (false, true) => locale.text("发消息，@ 引用文件或目录", "Message, @ files or folders"),
            (false, false) => locale.text("输入消息…", "Message…"),
        }
    }
    fn compacting(&self) -> bool {
        self.composer.submitted.as_ref().is_some_and(|op| op.binding.key.id == "compact")
    }
    pub(crate) fn composer_turn_blocked(&self) -> bool {
        self.compacting() || self.composer.catalog.as_ref().is_some_and(|c| c.control.blocked.is_some())
    }

    pub(crate) fn composer_message(&self, send_error: Option<&str>, busy: bool) -> Option<String> {
        if let Some(op) = self.unresolved_draft() {
            if op.binding.key.id == "compact" {
                return Some(self.strip_locale.text("压缩结果未确认，草稿已保留", "Compaction unconfirmed. Draft kept.").into());
            }
            return Some(self.strip_locale.text(
                "操作结果未确认，请先核对",
                "Outcome unknown. Check before retrying.",
            ).into());
        }
        if self.composer.preparing_files.is_some() {
            return Some(self.strip_locale.text("正在核对文件和草稿…", "Checking files and draft…").into());
        }
        if self.composer.submitted.as_ref().is_some_and(|op| op.binding.key.source == "mcp") {
            return Some(self.strip_locale.text("正在向 MCP 服务请求提示词…", "Requesting the MCP prompt…").into());
        }
        if self.composer.file_retry.is_some() && self.composer.feedback.is_none() {
            return Some(self.strip_locale.text(
                "文件未加入，草稿已保留。请重新选择或移除。",
                "Files not added. Draft kept. Select again or remove them.",
            ).into());
        }
        let control = self.composer.catalog.as_ref().map(|c| &c.control);
        send_error
            .or(self.composer.feedback.as_deref())
            .or_else(|| self.compacting().then(|| {
                if self.composer.submitted.as_ref().is_some_and(|op| op.binding.follow_up) {
                    self.strip_locale.text("正在压缩并等待后续任务回执…", "Waiting for compaction and follow-up…")
                } else {
                    self.strip_locale.text("正在压缩上下文…", "Compacting context…")
                }
            }))
            .or_else(|| control.filter(|_| !busy)?.blocked.as_deref())
            .or_else(|| control?.queue.as_deref())
            .or_else(|| {
                let selected = self.composer.selected.as_ref().is_some_and(|choice| choice.key.id == "compact");
                let typed = self.composer.catalog.as_ref()?.entries.iter().any(|e| e.id == "compact"
                    && self.input.authority.as_ref().is_some_and(|draft| {
                        draft.text.trim() == "/compact" || matches!(e.kind, Kind::Command(Args::Optional | Args::FollowUp))
                            && draft.text.split_whitespace().next() == Some("/compact")
                    }));
                (selected || typed).then(|| self.strip_locale.text(
                    "压缩会调用模型，可能产生费用",
                    "Compaction uses the model and may incur costs.",
                ))
            })
            .map(str::to_owned)
    }
    pub(crate) fn composer_cost(&self, cx: &App) -> Option<Div> {
        let l = self.strip_locale;
        let message = match self.composer.visible_pill(&self.input.draft.read(cx).text, l)? {
            ModePill::PlanThenExecute(_) => l.text(
                "仅本次任务，会调用模型并沿用当前权限",
                "This task only. Uses the model with current permissions.",
            ),
            ModePill::Intent(DraftIntent::GoalDraft) => match self.composer.catalog.as_ref()?.provider {
                ProviderId::Dsh => l.text(
                    "将持续执行并消耗用量（默认最多 3 轮，可随时在上方暂停）",
                    "Uses quota for up to 3 rounds by default. Pause above at any time.",
                ),
                ProviderId::Codex => l.text(
                    "将持续执行并消耗用量（默认预算 8,000 tokens，可随时在上方暂停）",
                    "Uses quota continuously. Default budget 8,000 tokens. Pause above at any time.",
                ),
                ProviderId::Claude => l.text(
                    "将由 Claude 自行推进并可能多次消耗用量（可用停止键中断当前轮）",
                    "Claude may use quota multiple times. Stop interrupts the current turn.",
                ),
                ProviderId::Antigravity => l.text(
                    "将发送本次原生目标任务（不支持暂停与进度查询）",
                    "Sends one native goal task. No pause or progress queries.",
                ),
            },
            _ => return None,
        };
        Some(
            div()
                .debug_selector(|| "composer-cost".into())
                .px(px(14.))
                .text_size(px(12.))
                .line_height(px(17.))
                .text_color(rgba(ConversationStyle::resolve(&self.skin).secondary))
                .child(message),
        )
    }

    pub(crate) fn composer_tray(&self, cx: &mut Context<Self>) -> Option<Div> {
        let tray = self.composer.tray.as_ref().map(|f| f(cx));
        let pill = self.composer.visible_pill(&self.input.draft.read(cx).text,self.strip_locale);
        let style = ConversationStyle::resolve(&self.skin);
        let l = self.strip_locale;
        if tray.is_none() && pill.is_none() && self.composer.restored.is_none() && self.composer.file_retry.is_none() {
            return None;
        }
        let goal = matches!(pill, Some(ModePill::Intent(DraftIntent::GoalDraft) | ModePill::ExitingPlanForGoal));
        let ink = Hsla::from(rgba(if goal { style.send_bg } else { style.text }));
        let icon = match &pill {
            Some(ModePill::Plan | ModePill::PlanThenExecute(_)) => Some(("icons/plan.svg", 12.5)),
            _ if goal => Some(("icons/target.svg", 13.)),
            Some(ModePill::Intent(DraftIntent::OneShotCommand(_)))
                if self.composer.selected.as_ref().is_some_and(|choice| choice.key.id == "compact") =>
                Some(("icons/compact.svg", 12.5)),
            _ => None,
        };
        let mut row = div().min_w_0().max_w_full().flex().items_center().text_size(px(12.))
            .rounded(px(999.)).bg(rgba(style.question_badge)).text_color(ink)
            .map(|row| if let Some((asset, size)) = icon {
                row.flex_none().h(px(26.)).pl(px(9.)).pr(px(6.)).gap(px(5.))
                    .font_weight(FontWeight::MEDIUM).border(px(0.5))
                    .border_color(ink.opacity(if goal { 0.38 } else { 0.16 }))
                    .when(goal, |row| row.bg(ink.opacity(0.12)))
                    .child(svg().path(asset).size(px(size)).flex_none().text_color(ink))
            } else {
                row.gap(px(4.)).pl(px(10.)).pr(px(4.)).line_height(px(26.))
            });
        let close = || div().id("composer-remove").debug_selector(|| "composer-remove".into())
            .size(px(16.)).flex_none().rounded(px(999.)).flex().items_center().justify_center()
            .line_height(px(16.)).cursor_pointer().hover(move |button| button.bg(ink.opacity(0.12)))
            .on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default())
            .child("×").on_click(cx.listener(|view, _, window, cx| view.cancel_choice(window, cx)));
        let label = match &pill {
            Some(ModePill::Plan) => Some(l.text("计划模式","Plan mode")),
            Some(ModePill::ExitingPlanForGoal) => Some(l.text("正在退出计划并切入目标…","Leaving plan for goal…")),
            Some(ModePill::PlanThenExecute(_)) => Some(l.text("先规划再执行","Plan then execute")),
            Some(ModePill::Intent(DraftIntent::GoalDraft)) => Some(l.text("目标模式","Goal mode")),
            _ => None,
        };
        if let Some(label) = label {
            row = row.child(div().min_w_0().truncate().child(label));
            if !matches!(pill,Some(ModePill::ExitingPlanForGoal)) {
                row = row.child(close());
            }
        } else if let Some(saved) = &self.composer.restored {
            let locale = self.strip_locale;
            let source = match saved.source.as_str() {
                "repo" => locale.text("当前项目", "Project"),
                "user" => locale.text("个人", "Personal"),
                "system" if self.provider.is_some_and(|p| p.id() == ProviderId::Antigravity) =>
                    locale.text("内置", "Built-in"),
                "system" => locale.text("系统", "System"),
                "extension" => locale.text("自定义", "Custom"),
                "plugin" => locale.text("插件", "Plugin"),
                "mcp" => locale.text("MCP 提示词", "MCP prompt"),
                _ => locale.text("当前会话", "This session"),
            };
            let caption = format!("{} · {source}", saved.name);
            let choice = saved.clone();
            let confirm = if saved.source == "command" { locale.text("重新选择", "Select again") }
                else { locale.text("重新确认", "Confirm again") };
            let remove = saved.clone();
            row = row
                .child(div().min_w_0().truncate().text_size(px(12.))
                    .text_color(rgba(ConversationStyle::resolve(&self.skin).text)).child(caption))
                .child(Button::new("confirm-saved-action").small().ghost().child(confirm)
                    .on_click(cx.listener(move |v, _, w, cx| v.reselect_skill(&choice, w, cx))))
                .child(Button::new("remove-saved-action").small().ghost()
                    .tooltip(locale.text("取消操作", "Remove action")).child("×")
                    .on_click(cx.listener(move |v, _, w, cx| {
                        if v.composer.restored.as_ref() == Some(&remove) { v.cancel_choice(w, cx); }
                    })));
        } else if let Some(ch) = &self.composer.selected {
            let e = self.composer.lookup(&ch.key);
            let label = if ch.key.source == "mcp"
                && self.composer.submitted.as_ref().is_some_and(|op| op.binding.key == ch.key)
            {
                format!("{} · {}", ch.native, self.strip_locale.text("MCP 提示词", "MCP prompt"))
            } else if ch.key.id == "compact" && ch.use_body && e.is_some() {
                self.strip_locale.text("压缩后继续任务", "Compact and continue").to_owned()
            } else if ch.key.id == "compact"
                && self.composer.submitted.as_ref().is_some_and(|op| op.binding.key == ch.key)
            {
                self.strip_locale.text("压缩上下文 · 当前会话", "Compact context · This session").to_owned()
            } else { e
                .map(|e| format!("{} · {}", e.label, e.source_label(self.strip_locale)))
                .unwrap_or_else(|| {
                    self.strip_locale
                        .text("原操作已失效 · 重新选择", "Unavailable · select again")
                        .into()
                }) };
            let style = ConversationStyle::resolve(&self.skin);
            row = row.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(rgba(style.text))
                    .child(label),
            );
            if ch.token.is_none()
                && !matches!(ch.key.id.as_str(), "compact" | "acp-plan")
                && e.is_some_and(|e| {
                    matches!(
                        e.kind,
                        Kind::Skill
                            | Kind::Command(Args::Required | Args::Optional | Args::FollowUp)
                    )
                })
            {
                row = row.child(
                    Button::new("composer-use")
                        .debug_selector(|| "composer-use".into())
                        .small()
                        .ghost()
                        .child(if ch.use_body {
                            self.strip_locale.text("已使用当前草稿", "Using draft")
                        } else {
                            self.strip_locale.text("使用当前草稿", "Use draft")
                        })
                        .on_click(cx.listener(|v, _, w, cx| {
                            if let Some(ch) = &mut v.composer.selected {
                                ch.use_body = !ch.use_body
                            }
                            crate::conversation_input::sync_editor(v, cx);
                            v.composer.feedback = None;
                            v.composer.pending = None;
                            v.composer.close();
                            w.focus(&v.input.focus);
                            cx.notify();
                        })),
                );
            }
            row = if icon.is_some() {
                row.child(close())
            } else {
                row.child(Button::new("composer-remove")
                    .debug_selector(|| "composer-remove".into())
                    .small()
                    .ghost()
                    .tooltip(self.strip_locale.text("取消操作", "Remove action"))
                    .child("×")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.cancel_choice(w, cx);
                    })))
            };
        }
        let mut row = div().w_full().min_w_0().px(px(12.)).pt(px(2.)).flex().flex_wrap().items_center().gap(px(6.))
            .when(pill.is_some() || self.composer.restored.is_some(), |r| r.child(row.debug_selector(||"composer-mode".into())))
            .when_some(tray, |r, tray| r.child(div().w_full().min_w_0().flex().text_color(rgba(style.secondary)).child(tray)));
        if let Some(id) = self.composer.file_retry {
            row = row.child(
                Button::new("composer-discard-selection")
                    .debug_selector(|| "composer-discard-selection".into())
                    .small()
                    .ghost()
                    .child(self.strip_locale.text("放弃本次添加", "Discard selection"))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if v.composer.file_retry == Some(id) {
                            v.composer.file_retry = None;
                            v.composer.feedback = None;
                            cx.notify();
                        }
                    })),
            );
        }
        Some(row)
    }
    fn setting(&self, kind: Kind, value: &str, compact: bool, cx: &mut Context<Self>) -> Option<Div> {
        let c = self.composer.catalog.as_ref()?;
        let permission = kind == Kind::Permission;
        let style = ConversationStyle::resolve(&self.skin);
        let detail = c.control.permission_detail.as_ref().filter(|_| permission
            && !c.entries.iter().any(|e| e.id == "permission-value"));
        let tooltip = c.control.permission_detail.as_deref().filter(|_| permission).unwrap_or(value);
        let button = if let Some(detail) = detail {
            PermissionInfo {
                detail: detail.clone(),
                width: (self.composer_width() - 60.).clamp(140., 320.),
                style,
                menu_open: self.composer.menu.is_some(),
            }.into_any_element()
        } else {
            if c.status != Status::Ready {
                return None;
            }
            let target_id = if permission { "permission" } else { "model" };
            let i = c.entries.iter()
                .position(|e| e.id == target_id && !e.exact_only && e.disabled.is_none())?;
            let key = self.composer.key(i);
            Button::new(if permission {
                "composer-permission"
            } else {
                "composer-model"
            })
            .debug_selector(move || {
                if permission {
                    "composer-current-permission".into()
                } else {
                    "composer-current-model".into()
                }
            })
            .small()
            .ghost()
            .absolute()
            .inset_0()
            .size_full()
            .p_0()
            .when(self.composer.menu.is_none(), |b| b.tooltip(tooltip.to_owned()))
            .on_click(cx.listener(move |v, _, w, cx| v.choose(key.clone(), false, w, cx)))
            .into_any_element()
        };
        let (label, effort) = if permission {
            (self.permission_caption(value), None)
        } else {
            self.model_caption(value)
        };
        let danger_tint = permission && c.control.permission_unrestricted;
        let fg_color = if danger_tint { 0xB42B1EFF } else { style.secondary };
        let caret_color = if danger_tint { 0xB42B1ECC } else { style.caption };
        // The button centers an intrinsic-width label. Let the row lay out
        // the visible content directly and paint the button behind it so hover never dims the label.
        let content = div()
            .relative()
            .h(px(28.))
            .max_w(px(if permission { 220. } else { 360. }))
            .pl(px(8.)).pr(px(4.))
            .flex()
            .min_w_0()
            .items_center()
            .gap(px(4.))
            .text_size(px(13.))
            .line_height(px(20.))
            .font_weight(if permission { FontWeight::MEDIUM } else { FontWeight::NORMAL })
            .text_color(rgba(fg_color))
            .child(button)
            .when(permission, |row| row.child(
                div().flex_none().size(px(14.))
                    .debug_selector(|| "composer-permission-icon".into())
                    .child(permission_icon(fg_color))
            ))
            .when(compact && !permission, |row| row.child(
                div().flex_none().size(px(16.))
                    .debug_selector(|| "composer-model-icon".into())
                    .child(model_icon(style.secondary))
            ))
            .when(!compact, |row| row
                .child(div().min_w_0().truncate()
                    .debug_selector(move || if permission { "composer-permission-text" } else { "composer-model-text" }.into())
                    .child(label.to_owned()))
                .when_some(effort, |row, value| row.child(
                    div().flex_none().max_w(px(85.)).truncate()
                        .text_color(rgba(style.caption))
                        .debug_selector(|| "composer-model-effort".into())
                        .child(value.to_owned())
                )))
            .when(detail.is_none(), |row| row
                .child(div().flex_none().size(px(12.))
                    .debug_selector(move || if permission { "composer-permission-caret" } else { "composer-model-caret" }.into())
                    .child(Icon::new(IconName::ChevronDown).with_size(px(12.)).text_color(rgba(caret_color)))));
        Some(content)
    }
    pub(crate) fn hud_permission(
        &self, hud: &serde_json::Value,
    ) -> Option<(String, String)> {
        let control = self.composer.catalog.as_ref().map(|catalog| &catalog.control);
        if let Some(control) = control && let Some(value) = &control.permission {
            return Some((self.permission_caption(value).to_owned(),
                control.permission_detail.clone().unwrap_or_else(|| value.clone())));
        }
        let provider = self.provider?.id();
        if let Ok(fact) = serde_json::from_value(hud["conversationPermission"].clone()) {
            return permission_labels(provider, fact, self.strip_locale);
        }
        let (label, detail) = permission_labels(provider,
            serde_json::from_value(hud["startupPermission"].clone()).ok()?, self.strip_locale)?;
        let prefix = self.strip_locale.text("启动时", "At launch");
        Some((format!("{prefix} · {label}"), format!("{prefix} · {detail}")))
    }

    // Resolve on click, so an old HUD cannot act on a new menu generation.
    pub(crate) fn hud_setting_available(&self, permission: bool) -> bool {
        self.hud_setting(permission).is_some()
    }

    fn hud_setting(&self, permission: bool) -> Option<Key> {
        let catalog = self.composer.catalog.as_ref()?;
        let target_id = if permission { "permission" } else { "model" };
        if self.locked() || self.question_pinned() || self.history_open
            || catalog.status != Status::Ready { return None; }
        let i = catalog.entries.iter()
            .position(|e| e.id == target_id && !e.exact_only && e.disabled.is_none())?;
        Some(self.composer.key(i))
    }

    pub(crate) fn open_hud_setting(&mut self, permission: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.hud_setting(permission) {
            self.choose(key, false, window, cx);
        }
    }

    pub fn confirmed_model(&self) -> Option<&str> {
        self.composer.catalog.as_ref()?.control.confirmed_model.as_deref()
    }
    pub(super) fn model_label(&self) -> Option<&str> {
        let c = &self.composer;
        if let Some(next) = &c.next_setting {
            return Some(&next.label);
        }
        if let Some((id, label)) = &c.applying_setting
            && c.pending.iter().chain(&c.submitted).any(|op| op.op_id == *id)
        {
            return Some(label);
        }
        c.catalog.as_ref()?.control.model.as_deref()
    }
    fn permission_caption<'a>(&self, value: &'a str) -> &'a str {
        let Some(c) = &self.composer.catalog else { return value };
        if c.provider != ProviderId::Codex || self.composer_width() >= 540. { return value; }
        match c.entries.iter().find(|e| e.id == "permission-value").map(|e| e.source.as_str()) {
            Some("on-request") if c.control.codex_planning => self.strip_locale.text("计划·按需审批", "Plan · Ask"),
            Some("untrusted") if c.control.codex_planning => self.strip_locale.text("计划·严格审批", "Plan · Untrusted"),
            Some("on-request") => self.strip_locale.text("只读·按需审批", "On request"),
            Some("untrusted") => self.strip_locale.text("只读·严格审批", "Ask: untrusted"),
            _ => value,
        }
    }

    fn model_caption<'a>(&self, value: &'a str) -> (&'a str, Option<&'a str>) {
        if let Some((name, effort)) = value.rsplit_once(" · ")
            && self.confirmed_model() == Some(name) {
            return (name, Some(effort));
        }
        (value, None)
    }

    fn compact_permission(&self) -> bool {
        self.composer_width() - 16. <= 460.
    }

    pub(crate) fn composer_model(&self, window: &Window, actions: usize, cx: &mut Context<Self>) -> Option<Div> {
        let c = self.composer.catalog.as_ref()?;
        let value = self.model_label()?;
        let gap = self.composer_control_gap();
        let measure = |text: &str, weight| control_width(window, text, weight);
        // Measure the expanded controls, even if the preceding frame only fit
        // icons. This keeps a change of model, language or stop buttons stable.
        let mut left = if self.shows_composer_tools() { 28. } else { 0. };
        if let Some(label) = c.control.permission.as_deref() {
            let actionable = c.entries.iter().any(|e| e.id == "permission-value");
            if left > 0. { left += gap; }
            let mut permission: f32 = 12. + 14.;
            if actionable { permission += 4. + 12.; }
            if !self.compact_permission() {
                permission += 4. + measure(self.permission_caption(label), FontWeight::MEDIUM);
            }
            left += permission.min(220.);
        }
        let (name, effort) = self.model_caption(value);
        let model = (12. + measure(name, FontWeight::NORMAL) + 4. + 12.
            + effort.map_or(0., |v| 4. + measure(v, FontWeight::NORMAL).min(85.))).min(360.);
        let ring = if self.preferences.context && self.resolved_context_hud().is_some() {
            58.
        } else {
            0.
        };
        let needed = left + 12. + model + ring + actions as f32 * (gap + 34.);
        self.setting(Kind::Model, value, needed > self.composer_width() - 16., cx)
    }

    pub(crate) fn composer_context_ring(
        &self,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if !self.preferences.context {
            return None;
        }
        let (percent, tokens) = self.resolved_context_hud()?;
        let clamped = percent.clamp(0., 100.);
        let label = format!("{}%", clamped.round() as u64);
        let style = ConversationStyle::resolve(&self.skin);
        let dark = self.skin.popover_is_dark();
        let (ring_color, text_color, track_color) = if clamped >= 85. {
            let danger = if self.skin.is_custom {
                rgba(self.skin.popover.danger_text)
            } else if dark {
                rgb(0xf47067)
            } else {
                rgb(0xdc2626)
            };
            (danger, danger, rgba(style.border_l2))
        } else if clamped >= 68. {
            let warn = if dark { rgb(0xe0ad55) } else { rgb(0xc27803) };
            (warn, warn, rgba(style.border_l2))
        } else {
            let accent = if self.skin.is_custom {
                rgba(self.skin.palette.footer.usage_accent)
            } else {
                rgba(style.send_bg)
            };
            (accent, rgba(style.secondary), rgba(style.border_l2))
        };
        let format_tokens = |n: u64| -> String {
            if n >= 1_000_000 {
                format!("{:.1}M", n as f64 / 1_000_000.)
            } else if n >= 1_000 {
                format!("{}K", (n + 500) / 1_000)
            } else {
                n.to_string()
            }
        };
        let token_line = tokens.map(|(used, size)| {
            format!("{} / {} tokens", format_tokens(used), format_tokens(size))
        });
        let tooltip: SharedString = match &token_line {
            Some(line) => format!("{} {label} · {line}", self.strip_locale.text("上下文", "Context")).into(),
            None => format!("{} {label}", self.strip_locale.text("上下文", "Context")).into(),
        };
        let ring = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let center = bounds.center();
                let radius = px(4.75);
                let paint = |window: &mut Window, start: f32, sweep: f32, color: Rgba| {
                    if !(sweep > 0.) {
                        return;
                    }
                    let at = |angle: f32| center + point(radius * angle.cos(), radius * angle.sin());
                    let segments = (sweep / std::f32::consts::FRAC_PI_2).ceil().max(1.) as usize;
                    let step = sweep / segments as f32;
                    let mut path = PathBuilder::stroke(px(1.5));
                    path.move_to(at(start));
                    for idx in 0..segments {
                        path.arc_to(
                            point(radius, radius),
                            px(0.),
                            false,
                            true,
                            at(start + step * (idx + 1) as f32),
                        );
                    }
                    if let Ok(built) = path.build() {
                        window.paint_path(built, color);
                    }
                };
                paint(window, -std::f32::consts::FRAC_PI_2, std::f32::consts::TAU, track_color);
                let fraction = (clamped / 100.) as f32;
                if fraction > 0. {
                    paint(
                        window,
                        -std::f32::consts::FRAC_PI_2,
                        std::f32::consts::TAU * fraction,
                        ring_color,
                    );
                }
            },
        )
        .size(px(11.))
        .flex_none();

        let open = self.context_popover_open;
        let ring_bounds = self.context_ring_bounds.clone();

        Some(
            div()
                .id("composer-context-ring")
                .debug_selector(|| "composer-context-ring".into())
                .relative()
                .flex_none()
                .h(px(26.))
                .px(px(7.))
                .rounded(px(999.))
                .flex()
                .items_center()
                .gap(px(4.))
                .text_size(px(12.))
                .text_color(text_color)
                .when(open, |btn| btn.bg(rgba(style.selector_hover)))
                .hover(move |s| s.bg(rgba(style.selector_hover)))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, w, cx| {
                    w.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|v, _, _, cx| {
                    v.context_popover_open = !v.context_popover_open;
                    if v.context_popover_open {
                        v.composer.close();
                    }
                    cx.notify();
                }))
                .when(!open, |btn| {
                    btn.tooltip(move |w, cx| {
                        crate::conversation_input::wrapped_tooltip(
                            tooltip.clone(),
                            px(240.),
                            w,
                            cx,
                        )
                    })
                })
                .child(ring)
                .child(label)
                .child(
                    canvas(
                        move |bounds, _, _| ring_bounds.set(Some(bounds)),
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                ),
        )
    }

    pub(crate) fn composer_context_popover(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if !self.context_popover_open || !self.preferences.context {
            return None;
        }
        let (percent, tokens) = self.resolved_context_hud()?;
        let clamped = percent.clamp(0., 100.);
        let label = format!("{}%", clamped.round() as u64);
        let style = ConversationStyle::resolve(&self.skin);
        let dark = self.skin.popover_is_dark();
        let (ring_color, text_color, track_color) = if clamped >= 85. {
            let danger = if self.skin.is_custom {
                rgba(self.skin.popover.danger_text)
            } else if dark {
                rgb(0xf47067)
            } else {
                rgb(0xdc2626)
            };
            (danger, danger, rgba(style.border_l2))
        } else if clamped >= 68. {
            let warn = if dark { rgb(0xe0ad55) } else { rgb(0xc27803) };
            (warn, warn, rgba(style.border_l2))
        } else {
            let accent = if self.skin.is_custom {
                rgba(self.skin.palette.footer.usage_accent)
            } else {
                rgba(style.send_bg)
            };
            (accent, rgba(style.secondary), rgba(style.border_l2))
        };
        let format_tokens = |n: u64| -> String {
            if n >= 1_000_000 {
                format!("{:.1}M", n as f64 / 1_000_000.)
            } else if n >= 1_000 {
                format!("{}K", (n + 500) / 1_000)
            } else {
                n.to_string()
            }
        };
        let token_line = tokens.map(|(used, size)| {
            format!("{} / {} tokens", format_tokens(used), format_tokens(size))
        });
        let locale = self.strip_locale;
        let outside_bounds = self.context_ring_bounds.clone();
        let compact_key = self.composer.catalog.as_ref().and_then(|c| {
            c.entries
                .iter()
                .enumerate()
                .find(|(_, e)| {
                    matches!(e.id.as_str(), "compact" | "compact-task")
                        && e.disabled.is_none()
                        && !e.exact_only
                })
                .map(|(i, _)| self.composer.key(i))
        });
        let can_handoff = self.agent_card_action.is_some() && !self.strip_read_only;
        let pop_bg = if self.skin.is_custom {
            rgba(self.skin.popover.background)
        } else if dark {
            rgb(0x1c2128)
        } else {
            rgb(0xffffff)
        };
        let pop_border = if self.skin.is_custom {
            rgba(self.skin.popover.border)
        } else if dark {
            rgb(0x30363d)
        } else {
            rgb(0xd8dee4)
        };
        let pop_text = if self.skin.is_custom {
            rgba(self.skin.popover.text)
        } else if dark {
            rgb(0xe6edf3)
        } else {
            rgb(0x1f2328)
        };
        let pop_muted = if self.skin.is_custom {
            rgba(self.skin.popover.muted)
        } else if dark {
            rgb(0x8b949e)
        } else {
            rgb(0x656d76)
        };
        let btn_hover = if self.skin.is_custom {
            rgba(self.skin.popover.hover_bg)
        } else if dark {
            rgba(0xffffff14)
        } else {
            rgba(0x0000000c)
        };
        let action_style = ButtonCustomVariant::new(cx)
            .color(rgba(0).into())
            .foreground(pop_text.into())
            .border(pop_border.into())
            .hover(btn_hover.into())
            .active(btn_hover.into())
            .shadow(false);
        let bar_width = (clamped / 100.0) as f32;
        Some(
            div()
                .id("composer-context-popover")
                .debug_selector(|| "composer-context-popover".into())
                .absolute()
                .bottom(relative(1.))
                .right(px(8.))
                .mb(px(8.))
                .w(px(244.))
                .p(px(12.))
                .rounded(px(10.))
                .border_1()
                .border_color(pop_border)
                .bg(pop_bg)
                .text_color(pop_text)
                .text_size(px(12.))
                .shadow_lg()
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, w, cx| {
                    w.prevent_default();
                    cx.stop_propagation();
                })
                .on_mouse_down_out(cx.listener(move |v, e: &MouseDownEvent, _, cx| {
                    if outside_bounds
                        .get()
                        .is_some_and(|bounds| bounds.contains(&e.position))
                    {
                        return;
                    }
                    v.context_popover_open = false;
                    cx.notify();
                }))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(locale.text("上下文占用", "Context usage")),
                        )
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(text_color)
                                .child(label),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(4.))
                        .rounded(px(999.))
                        .bg(track_color)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(relative(bar_width))
                                .rounded(px(999.))
                                .bg(ring_color),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(pop_muted)
                        .child(token_line.unwrap_or_else(|| {
                            locale
                                .text("按会话上报比例估算", "Estimated from session usage")
                                .to_owned()
                        })),
                )
                .when(clamped >= 75., |panel| {
                    panel.child(
                        div()
                            .text_size(px(11.))
                            .text_color(ring_color)
                            .child(locale.text(
                                "占用较高，建议压缩或交接现场",
                                "High usage — consider compacting or handing off",
                            )),
                    )
                })
                .when(compact_key.is_some() || can_handoff, |panel| {
                    panel.child(
                        div()
                            .pt(px(6.))
                            .border_t_1()
                            .border_color(pop_border)
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .when_some(compact_key, |row, key| {
                                row.child(
                                    Button::new("composer-context-compact")
                                        .debug_selector(|| "composer-context-compact".into())
                                        .custom(action_style)
                                        .flex_1()
                                        .h(px(26.))
                                        .rounded(px(6.))
                                        .text_size(px(11.5))
                                        .child(locale.text("压缩上下文", "Compact"))
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.context_popover_open = false;
                                            let target = if key.id == "compact-task" {
                                                Key {
                                                    id: "compact".into(),
                                                    ..key.clone()
                                                }
                                            } else {
                                                key.clone()
                                            };
                                            if let Some(entry) = v.composer.lookup(&target).cloned() {
                                                v.composer.close();
                                                v.composer.feedback = None;
                                                v.select_choice(
                                                    Choice {
                                                        native: entry.native,
                                                        key: target,
                                                        token: None,
                                                        use_body: true,
                                                    },
                                                    cx,
                                                );
                                                w.focus(&v.input.focus);
                                            }
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(can_handoff, |row| {
                                row.child(
                                    Button::new("composer-context-handoff")
                                        .debug_selector(|| "composer-context-handoff".into())
                                        .custom(action_style)
                                        .flex_1()
                                        .h(px(26.))
                                        .rounded(px(6.))
                                        .text_size(px(11.5))
                                        .child(locale.text("交接现场 ↗", "Handoff ↗"))
                                        .on_click(cx.listener(|v, _, w, cx| {
                                            v.context_popover_open = false;
                                            if let Some(open) = v.agent_card_action.clone() {
                                                open(
                                                    crate::conversation_view::AgentCardAction::Handoff,
                                                    w,
                                                    cx,
                                                );
                                            }
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                }),
        )
    }
    pub(crate) fn composer_tools(&self, cx: &mut Context<Self>) -> Option<Div> {
        let c = self.composer.catalog.as_ref()?;
        if !self.shows_composer_tools() {
            return self.setting(Kind::Permission, c.control.permission.as_deref()?, self.compact_permission(), cx);
        }
        let style = ConversationStyle::resolve(&self.skin);
        let add_style = ButtonCustomVariant::new(cx)
            .color(rgba(style.selector_bg).into())
            .foreground(rgba(style.text).into())
            .border(rgba(0).into())
            .hover(rgba(style.selector_hover).into())
            .active(rgba(style.selector_hover).into())
            .shadow(false);
        Some(
            div()
                .flex()
                .items_center()
                .flex_none()
                .gap(px(self.composer_control_gap()))
                .child(
                    Button::new("composer-plus")
                        .debug_selector(|| "composer-plus".into())
                        .custom(add_style)
                        .with_size(px(28.))
                        .size(px(28.))
                        .p_0()
                        .when(self.composer.menu.is_none(), |b| {
                            b.tooltip(self.strip_locale.text("添加或调用指令", "Add or run a command"))
                        })
                        .rounded(px(999.))
                        .child(Icon::new(IconName::Plus).with_size(px(14.)))
                        .on_click(cx.listener(|v, _, w, cx| v.browse(w, cx))),
                )
                .children(
                    c.control
                        .permission
                        .as_deref()
                        .and_then(|s| self.setting(Kind::Permission, s, self.compact_permission(), cx)),
                ),
        )
    }
    // Hover and keyboard navigation share a single highlight. Pointer motion
    // must not scroll the panel or activate an approval button.
    pub(super) fn point_at_option(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.composer.active != index {
            self.composer.active = index;
            cx.notify();
        }
    }

    fn menu_placement(&self) -> Placement {
        let waiting = self.composer.catalog.as_ref().is_some_and(|c| c.control.waiting);
        placement(
            f32::from(self.list.viewport_bounds().size.height),
            waiting || self.pinned_request.is_some(),
        )
    }
    pub(crate) fn composer_covers_input(&self) -> bool {
        self.composer.menu.as_ref().is_some_and(|menu|
            menu.is_model() || self.menu_placement() == Placement::Page)
    }
    pub(crate) fn composer_menu_hint(&self) -> Option<&'static str> {
        let locale = self.strip_locale;
        if self.composer.menu.is_none() {
            use crate::rename_input::composer_vim::Mode;
            return match self.composer.vim {
                Mode::Off => None,
                Mode::Insert => {
                    Some(locale.text("Vim 插入 · Esc 普通模式", "Vim Insert · Esc Normal"))
                }
                Mode::Normal => Some(locale.text("Vim 普通 · i 插入", "Vim Normal · i Insert")),
                Mode::Delete => Some(locale.text("Vim 删除 · Esc 取消", "Vim Delete · Esc Cancel")),
                Mode::Change => Some(locale.text("Vim 修改 · Esc 取消", "Vim Change · Esc Cancel")),
            };
        }
        Some(match self.composer.menu.as_ref()? {
            Menu::CommandPanel(_) | Menu::Usage(_) => {
                locale.text("Esc 返回", "Esc to go back")
            }
            Menu::Confirm(_) => locale.text("Esc 取消", "Esc to cancel"),
            _ => locale.text("↑↓ 选择 · Esc 返回", "↑↓ Select · Esc Back"),
        })
    }
    pub(crate) fn composer_menu(&self, window: &Window, trailing_actions: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let c = self.composer.catalog.as_ref()?;
        let menu = self.composer.menu.as_ref()?;
        let locale = self.strip_locale;
        let st = ConversationStyle::resolve(&self.skin);
        let viewport = self.list.viewport_bounds().size;
        let width = f32::from(viewport.width);
        let position = self.menu_placement();
        let frame = div()
            .absolute()
            .left_0()
            .w_full()
            .flex()
            .flex_col()
            .justify_end();
        let frame = match position {
            Placement::Blocked => return None,
            // Span the actual input card and the message viewport above it.
            Placement::Page => frame.top(-viewport.height).bottom_0(),
            // The model trigger is 28 high and centered in the 34 high
            // action row. Allow 6 below the row and 8 above the trigger.
            Placement::Popup(h) if menu.is_model() => frame.bottom(px(6. + 3. + 28. + 8.)).max_h(px(h)),
            Placement::Popup(h) => frame.bottom(relative(1.)).mb(px(6.)).max_h(px(h)),
        };
        let border = div()
            .debug_selector(|| "composer-menu".into())
            .occlude()
            .flex()
            .flex_col()
            .min_h_0()
            .rounded(px(14.))
            .bg(rgba(st.input_bg))
            .border_1()
            .border_color(rgba(st.input_border))
            .shadow(st.soft_shadow())
            .text_color(rgba(st.text))
            .text_size(px(13.))
            .on_mouse_down(MouseButton::Left, |_, w, cx| {
                w.prevent_default();
                cx.stop_propagation()
            })
            .on_scroll_wheel(cx.listener(|v, _, _, cx| {
                v.composer.menu_scroll_epoch = v.composer.menu_scroll_epoch.wrapping_add(1);
                cx.stop_propagation();
                cx.notify();
            }));
        // The scroll handle measures the content box, excluding the border.
        if let Menu::CommandPanel(key) = menu {
            return Some(self.agent_panel(key, position, frame, border, cx));
        }
        if let Menu::Usage(usage) = menu {
            let row = |label: &'static str, value: String| div().flex().items_center()
                .justify_between().h(px(22.))
                .child(div().text_color(rgba(st.secondary)).child(label))
                .child(value);
            let panel = border.px(px(12.)).py(px(8.))
                .child(div().flex().items_center().justify_between().h(px(26.))
                    .child(locale.text("本会话用量", "Session usage"))
                    .child(Button::new("composer-usage-close").small().ghost()
                        .child(locale.text("关闭", "Close"))
                        .on_click(cx.listener(|v, _, w, cx| {
                            if matches!(v.composer.menu, Some(Menu::Usage(_))) {
                                v.composer.close();
                                w.focus(&v.input.focus);
                                cx.notify();
                            }
                        }))))
                .child(row(locale.text("上下文", "Context"), usage.context.map_or_else(
                    || locale.text("未提供", "Unavailable").into(),
                    |(used, capacity)| format!("{used} / {capacity}"))))
                .child(row(locale.text("累计用量", "Total"), format!("{} tokens", usage.tokens)));
            return Some(frame.child(panel).into_any_element());
        }
        if menu.is_model() || matches!(menu, Menu::Permissions) {
            return Some(self.setting_picker(menu, position, trailing_actions, frame, border, window, cx));
        }
        // A short card has no exposed input to click outside the picker.
        // Keep Back above the scroll area, including after a keyboard wrap.
        let border = border.when(position == Placement::Page, |border| {
            border.child(div().flex_none().flex().h(px(28.)).items_center().pl(px(4.))
                .child(Button::new("composer-back")
                    .debug_selector(|| "composer-back".into())
                    .small()
                    .ghost()
                    .child(locale.text("‹ 返回", "‹ Back"))
                    .on_click(cx.listener(|v, _, w, cx| {
                        if matches!(v.composer.menu, Some(Menu::Skills(_))) {
                            v.browse(w, cx);
                        } else if v.composer.search.is_some() && !v.composer.folders.is_empty() {
                            v.browse_folder(None, cx);
                        } else {
                            v.composer.close();
                        }
                        w.focus(&v.input.focus);
                        cx.notify();
                    }))))
        });
        let commands = matches!(menu, Menu::Browse | Menu::Token(_));
        let border = border.when(commands, |outer| outer.rounded(px(16.)).p(px(4.)));
        let scroll = &self.composer.scroll;
        let tip_epoch = self
            .composer
            .menu_scroll_epoch
            .wrapping_add((f32::from(scroll.offset().y).round() as i32 as u32) as u64);
        let mut panel = div()
            .id("composer-menu")
            .flex()
            .flex_col()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(scroll);
        let finish = |panel: Stateful<Div>, target: Option<usize>, child: usize| {
            // Resolve the option against the children just emitted, once per change.
            // The initial Cancel has no previous viewport for scroll_to_item.
            if self.composer.reveal_active.take()
                && let Some(index) = target
            {
                if index + 1 == child {
                    scroll.scroll_to_bottom();
                } else {
                    scroll.scroll_to_item(index);
                }
            }
            Some(frame.child(border.child(panel)).into_any_element())
        };
        let mut child = 0;
        let mut target = None;
        let mut add = |option: Option<usize>, element: AnyElement| {
            if option == Some(self.composer.active) {
                target = Some(child);
            }
            panel.extend(std::iter::once(element));
            child += 1;
        };
        let text = &self.input.draft.read(cx).text;
        if let Menu::Confirm(op) = menu {
            let (prompt, choices) = self.tail_confirmation();
            let permission = op.changes_policy();
            let goal_panel;
            let mcp_detail;
            let (prompt, tail, choices) = if self.composer.lookup(&op.binding.key).is_none() {
                (locale.text("操作已失效", "Action expired").into(),
                    locale.text("会话状态已变化。请重新选择，草稿已保留。", "Session changed. Select again. Your draft is saved."),
                    vec![locale.text("关闭", "Close")])
            } else if self.composer.confirm_plan_after_pause.as_ref().is_some_and(|(id,_)| *id==op.op_id) {
                (locale.text("暂停当前目标并进入计划模式？","Pause the current goal and enter plan mode?").into(),
                    locale.text("暂停后不会自动恢复目标。","The goal will stay paused until you resume it."),
                    vec![locale.text("取消","Cancel"),locale.text("暂停并进入计划模式","Pause and plan")])
            } else if op.binding.key.source == "mcp" {
                let entry = self.composer.lookup(&op.binding.key)?;
                let (host, name) = matou_native_runtime::protocol::claude_mcp_prompt(&entry.native)?;
                let mut args = text.get(op.binding.args.clone())?.trim().chars();
                let mut preview = args.by_ref().take(48).collect::<String>();
                if args.next().is_some() { preview.push('…'); }
                let notice = locale.text("返回内容会交给模型，可能产生费用。", "The response goes to the model and may incur charges.");
                mcp_detail = if preview.is_empty() {
                    format!("{}{}", locale.text("向服务请求提示词，不带参数。", "Requests a prompt without arguments. "), notice)
                } else {
                    format!("{} {preview}\n{}{notice}", locale.text("发送给服务的参数", "Arguments for the server"),
                        locale.text("按顺序取值，可能忽略多余参数。", "Extra arguments may be ignored. "))
                };
                (
                    format!("MCP · {host} / {name}"), mcp_detail.as_str(),
                    vec![locale.text("取消", "Cancel"), locale.text("请求并发送", "Request and send")],
                )
            } else if op.binding.key.id == "claude-plugins" {
                (
                    locale.text("重新加载本会话的插件？", "Reload session plugins?").into(),
                    locale.text(
                        "可能启用新的技能、工具和钩子。若影响缓存会暂缓加载。不会发送草稿。",
                        "May activate new skills, tools and hooks. Skips changes that affect the cache. Your draft stays unsent.",
                    ),
                    vec![locale.text("取消", "Cancel"), locale.text("重新加载", "Reload")],
                )
            } else if op.binding.key.is_goal() {
                goal_panel = self.goal_panel(op, text);
                (goal_panel.title, goal_panel.detail.as_str(), goal_panel.buttons.iter().map(|b| b.0).collect())
            } else if op.binding.sends_plan_task() || op.binding.key.id == "acp-plan" {
                let mut task = text.get(op.binding.args.clone())?.trim().chars();
                let mut preview = task.by_ref().take(60).collect::<String>();
                if task.next().is_some() { preview.push('…'); }
                (
                    format!("{} · {preview}", if op.binding.key.id == "acp-plan" {
                        locale.text("先规划再执行", "Plan before acting")
                    } else { locale.text("进入计划模式并发送", "Plan and send") }),
                    if op.binding.key.id == "acp-plan" {
                        locale.text(
                            "仅本次任务。会调用模型，可能产生费用。仍按当前权限执行，不切换会话模式。",
                            "Uses the model for this task only and may incur charges. Current permissions and session mode stay in effect.",
                        )
                    } else { locale.text(
                        "将向当前会话发送完整任务，可能产生费用。文件权限不变，尚未批准执行。",
                        "Sends the full task to this session and may incur charges. File access stays the same. Execution still needs approval.",
                    ) },
                    vec![locale.text("取消", "Cancel"), if op.binding.token.is_none() {
                        locale.text("使用当前草稿发送", "Use draft and send")
                    } else { locale.text("发送计划任务", "Send task") }],
                )
            } else if permission {
                let current = self.composer.catalog.as_ref()?.control.permission.as_deref()?;
                let next = &self.composer.lookup(&op.binding.key)?.label;
                let detail = if op.binding.key.id == "session-plan" {
                    locale.text("只切换当前会话的计划模式，文件权限和审批规则不变。不会发送任务。",
                        "Only plan mode changes. File access and approval stay the same. No task is sent.")
                } else if matches!(op.binding.key.version.as_str(), "on-request" | "untrusted") {
                    locale.text("仅当前会话。审批人仍是你，沙箱仍只读，网络和目录不变。审批时机可能改变，操作仍可能产生副作用。",
                        "This session only. You remain the reviewer. The sandbox stays read-only; network and folders are unchanged. Approval timing may change and actions can still have side effects.")
                } else if op.binding.key.version == "bypassPermissions" {
                    locale.text("将放开本会话全部文件读写与终端命令执行，不再逐次弹窗审批。请仅在可信工作区开启。",
                        "Allows all file edits and shell commands in this session without approval prompts. Only enable in trusted workspaces.")
                } else if op.binding.key.version == "danger-full-access" {
                    locale.text("将跳过沙箱隔离并关闭审批提示，请仅在可信工作区开启。",
                        "Bypasses sandbox isolation and disables approval prompts. Only enable in trusted workspaces.")
                } else if op.binding.key.version == ":full-access" {
                    locale.text("将移除沙箱限制并关闭审批弹窗，命令可直接读写工作区外文件及访问网络。请仅在可信工作区开启。",
                        "Removes sandbox limits and disables approval prompts. Commands may modify files outside the workspace and access the network.")
                } else if op.binding.key.version == ":danger-full-access" {
                    locale.text("仅当前会话。移除沙箱限制后，命令可修改工作区外的文件和访问网络。按需审批并不保证每次操作都先询问你。",
                        "This session can modify files outside the workspace and access the network. On-request approval does not prompt before every action.")
                } else if op.binding.key.version == ":workspace" {
                    locale.text("仅当前会话。允许修改工作区和临时目录，沙箱内不可联网。按需审批和计划模式保持不变。",
                        "Allow writes to the workspace and temporary folders. No sandbox network access. Approval and plan mode are unchanged.")
                } else if op.binding.key.version == ":read-only" {
                    locale.text("仅当前会话。沙箱内不可写入或联网。按需审批和计划模式保持不变。",
                        "No writes or network access in the sandbox. Approval and plan mode are unchanged.")
                } else if op.binding.key.version == "workspace-write" {
                    locale.text("仅当前会话。允许在工作区内修改文件，仍按需请求审批。计划模式保持不变。",
                        "This session can edit workspace files. Approval stays on request. Plan mode is unchanged.")
                } else if op.binding.key.version == "read-only" {
                    locale.text("仅当前会话。切换到只读沙箱，仍按需请求审批。计划模式保持不变。",
                        "Use a read-only sandbox for this session. Approval stays on request. Plan mode is unchanged.")
                } else if op.binding.key.version == "accept-edits" {
                    locale.text("仅当前会话。自动通过工作区内的文件修改，运行命令前仍询问你。",
                        "This session only. Auto-approves workspace file edits; commands still prompt.")
                } else if op.binding.key.version == "auto" {
                    locale.text("仅当前会话。自动通过文件修改和安全命令，不可逆操作前仍询问你。",
                        "This session only. Auto-approves edits and safe commands; irreversible actions still prompt.")
                } else if op.binding.key.version == "plan" {
                    locale.text("仅当前会话。计划模式不代表批准执行，写入范围尚未核实。",
                        "This session only. Planning does not approve execution. Write scope is unverified.")
                } else {
                    locale.text("仅当前会话。退出计划模式后可能允许执行和写入，具体范围尚未核实。",
                        "This session only. Leaving plan mode may allow execution and writes. Scope is unverified.")
                };
                let confirm_label = if super::events::is_unrestricted_permission_target(&op.binding.key.version) {
                    locale.text("确认开启", "Enable anyway")
                } else {
                    locale.text("确认更改", "Confirm change")
                };
                (
                    format!("{current} → {next}"),
                    detail,
                    vec![locale.text("取消", "Cancel"), confirm_label],
                )
            } else {
                (prompt.to_owned(), text.get(op.binding.args.clone())?, choices.to_vec())
            };
            let expired = self.composer.lookup(&op.binding.key).is_none();
            let dangerous = !expired
                && permission
                && super::events::is_unrestricted_permission_target(&op.binding.key.version);
            let danger_badge = (dangerous
                && matches!(
                    op.binding.key.version.as_str(),
                    "bypassPermissions" | "danger-full-access" | ":full-access"
                ))
            .then(|| locale.text("无限制", "Unrestricted"));
            let dark = self.skin.settings_is_dark();
            let (danger_solid, danger_hover, danger_soft, danger_fg) = if dark {
                (0xDC3E32FF, 0xE84B3FFF, 0xEF444424, 0xF87171FF)
            } else {
                (0xC93426FF, 0xB42B1EFF, 0xFEE2E2FF, 0xB42B1EFF)
            };
            let icon_bg = if dangerous { danger_soft } else { st.selector_bg };
            let icon_fg = if dangerous {
                danger_fg
            } else if expired {
                st.secondary
            } else {
                st.text
            };
            let icon_el: AnyElement = if expired {
                svg()
                    .path("icons/history.svg")
                    .size(px(13.))
                    .text_color(rgba(icon_fg))
                    .into_any_element()
            } else if self
                .composer
                .confirm_plan_after_pause
                .as_ref()
                .is_some_and(|(id, _)| *id == op.op_id)
                || op.binding.key.is_goal()
            {
                svg()
                    .path("icons/target.svg")
                    .size(px(13.))
                    .text_color(rgba(icon_fg))
                    .into_any_element()
            } else if op.binding.sends_plan_task() || op.binding.key.id == "acp-plan" {
                svg()
                    .path("icons/plan.svg")
                    .size(px(13.))
                    .text_color(rgba(icon_fg))
                    .into_any_element()
            } else if op.binding.key.source == "mcp" || op.binding.key.id == "claude-plugins" {
                svg()
                    .path("icons/layers.svg")
                    .size(px(13.))
                    .text_color(rgba(icon_fg))
                    .into_any_element()
            } else if permission {
                div()
                    .flex_none()
                    .size(px(13.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(permission_icon(icon_fg))
                    .into_any_element()
            } else {
                svg()
                    .path("icons/send.svg")
                    .size(px(13.))
                    .text_color(rgba(icon_fg))
                    .into_any_element()
            };
            let primary_bg = if dangerous { danger_solid } else { st.send_bg };
            let primary_hover = if dangerous { danger_hover } else { st.send_hover };
            let primary_fg = if dangerous { 0xFFFFFFFF } else { st.send_fg };
            let choice_count = choices.len();
            let op_id = op.op_id;
            let show_footer_hint = choice_count <= 2 && width >= 340.;
            let footer_hint = if choice_count <= 1 {
                locale.text("Esc 关闭", "Esc to close")
            } else {
                locale.text("Esc 取消 · Enter 确认", "Esc cancel · Enter confirm")
            };
            let mut action_buttons = div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.));
            for (i, label) in choices.into_iter().enumerate() {
                let is_primary = choice_count > 1 && i + 1 == choice_count;
                let focused = i == self.composer.active;
                let btn = div()
                    .id(("composer-confirm", i))
                    .debug_selector(move || format!("composer-confirm-{i}"))
                    .cursor_pointer()
                    .h(px(28.))
                    .px(px(if is_primary { 13. } else { 12. }))
                    .rounded(px(8.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .when(is_primary, |b| {
                        b.bg(rgba(if focused { primary_hover } else { primary_bg }))
                            .text_color(rgba(primary_fg))
                            .border_1()
                            .border_color(rgba(if focused {
                                if dark { 0xFFFFFF88 } else { 0x0F111566 }
                            } else {
                                0x00000000
                            }))
                            .hover(|h| h.bg(rgba(primary_hover)))
                    })
                    .when(!is_primary, |b| {
                        b.border_1()
                            .border_color(rgba(if focused {
                                st.border_l3
                            } else {
                                st.border_l2
                            }))
                            .bg(rgba(if focused { st.hover } else { 0x00000000 }))
                            .text_color(rgba(st.text))
                            .hover(|h| h.bg(rgba(st.hover)))
                    })
                    .on_mouse_move(cx.listener(move |v, _, _, cx| v.point_at_option(i, cx)))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if matches!(&v.composer.menu, Some(Menu::Confirm(current)) if current.op_id == op_id) {
                            v.confirm_tail(i, cx);
                        }
                    }))
                    .child(label);
                action_buttons = action_buttons.child(btn);
            }
            add(
                None,
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .px(px(14.))
                            .pt(px(12.))
                            .pb(px(10.))
                            .flex()
                            .flex_col()
                            .gap(px(5.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .flex_none()
                                            .size(px(22.))
                                            .rounded(px(6.))
                                            .bg(rgba(icon_bg))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(icon_el),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(13.))
                                            .line_height(px(18.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgba(st.text))
                                            .child(prompt),
                                    )
                                    .when_some(danger_badge, |row, badge| {
                                        row.child(
                                            div()
                                                .flex_none()
                                                .px(px(6.))
                                                .h(px(18.))
                                                .rounded(px(5.))
                                                .bg(rgba(danger_soft))
                                                .text_color(rgba(danger_fg))
                                                .text_size(px(10.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .flex()
                                                .items_center()
                                                .child(badge),
                                        )
                                    }),
                            )
                            .when(!tail.trim().is_empty(), |col| {
                                col.child(
                                    div()
                                        .pl(px(30.))
                                        .text_size(px(12.))
                                        .line_height(px(18.))
                                        .text_color(rgba(st.secondary))
                                        .child(tail.to_owned()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .px(px(14.))
                            .py(px(9.))
                            .border_t_1()
                            .border_color(rgba(st.border_l1))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .when(show_footer_hint, |row| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .text_size(px(11.))
                                        .text_color(rgba(st.caption))
                                        .child(footer_hint),
                                )
                            })
                            .child(div().flex_1().flex().justify_end().child(action_buttons)),
                    )
                    .into_any_element(),
            );
            return finish(panel, target, child);
        }
        if let Menu::Skills(input) = menu {
            add(
                None,
                div()
                    .flex_none()
                    .h(px(36.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .child(
                        Button::new("skills-back")
                            .ghost()
                            .small()
                            .child("‹")
                            .on_click(cx.listener(|v, _, w, cx| v.browse(w, cx))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(input.clone())
                            .capture_key_down(cx.listener(|v, event, w, cx| {
                                v.composer_key(event, w, cx);
                            })),
                    )
                    .into_any_element(),
            );
        }
        if let Some((_, label)) = self.composer.folders.last().filter(|_| self.composer.search.is_some()) {
            add(None, div()
                .id("composer-folder-up")
                .flex_none().flex().items_center().gap(px(8.)).h(px(34.)).px(px(12.))
                .cursor_pointer().hover(|r| r.bg(rgba(st.hover)))
                .child(div().flex_none().child(locale.text("‹ 上一级", "‹ Back")))
                .child(div().flex_1().min_w_0().truncate().text_color(rgba(st.secondary)).child(label.clone()))
                .on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default())
                .on_click(cx.listener(|v, _, _, cx| v.browse_folder(None, cx)))
                .into_any_element());
        }
        let rows = self.composer.rows(text, cx);
        let row_count = rows.len();
        let all_skills = if self.composer.all_skills() {
            Some(
                div()
                    .id("composer-skills-link")
                    .debug_selector(|| "composer-all-skills".into())
                    .flex_none()
                    .h(px(36.))
                    .line_height(px(36.))
                    .px(px(12.))
                    .cursor_pointer()
                    .when(self.composer.active == rows.len(), |r| r.bg(rgba(st.hover)))
                    .on_mouse_move(cx.listener(move |v, _, _, cx| v.point_at_option(row_count, cx)))
                    .child(locale.text("全部技能 ›", "All skills ›"))
                    .on_click(cx.listener(|v, _, w, cx| v.open_skills(w, cx))),
            )
        } else {
            None
        };
        if rows.is_empty() && !self.composer.all_skills() {
            let retry_commands = self.composer.commands.failed
                && matches!(menu,Menu::Token(r) if text.as_bytes().get(r.start)==Some(&b'/'));
            let state = if retry_commands {
                Status::Failed
            } else if matches!(menu,Menu::Token(r) if text.get(r.clone()).is_some_and(|w|w.starts_with('@')))
            {
                self.composer.search_status.unwrap_or(Status::Loading)
            } else if matches!(menu,Menu::Token(r) if text.get(r.clone()).is_some_and(|w|w.starts_with('$'))) {
                self.composer.skill_status()
            } else if self.composer.commands.reading && matches!(menu, Menu::Token(_)) {
                Status::Loading
            } else {
                c.status
            };
            let label = match state {
                Status::Loading => locale.text("正在获取…", "Loading…"),
                Status::Failed => locale.text("获取失败 · 重试", "Failed · Retry"),
                Status::Ready if self.composer.search_coverage.partial && self.composer.search.is_some() => {
                    locale.text("已搜索的目录中没有匹配项", "No matches in the folders searched")
                }
                Status::Ready if matches!(menu, Menu::Browse) || matches!(menu, Menu::Token(r) if text.get(r.clone()) == Some("$")) => {
                    locale.text("当前项目没有可用技能", "No available skills")
                }
                _ => locale.text("没有找到匹配项", "No matches"),
            };
            add(
                None,
                div()
                    .id("composer-empty")
                    .debug_selector(|| "composer-empty".into())
                    .px(px(12.))
                    .h(px(36.))
                    .line_height(px(36.))
                    .child(label)
                    .when(state == Status::Failed, |row| {
                        let retry = self.composer.discovery.as_ref()
                            .filter(|(_, snapshot)| matches!(snapshot, matou_native_runtime::protocol::Discovery::Failed))
                            .map(|(sequence, _)| (c.scope, *sequence));
                        row.cursor_pointer().on_click(cx.listener(move |v, _, _, cx| {
                            if retry_commands {
                                v.composer.request_commands();
                            } else if v.composer.search.is_some() {
                                v.sync_composer_draft(cx)
                            } else if let Some((scope,sequence)) = retry {
                                v.composer.dispatch(v.strip_locale, ComposerRequest::RetryDiscovery { scope, sequence });
                            } else if let Some(c) = &v.composer.catalog {
                                v.composer
                                    .dispatch(v.strip_locale, ComposerRequest::Refresh(c.scope));
                            }
                            cx.notify();
                        }))
                    })
                    .into_any_element(),
            );
        }
        let row_height = if commands {
            COMMAND_ROW_HEIGHT
        } else {
            SKILL_ROW_HEIGHT
        };
        let range = if (commands || matches!(menu, Menu::Skills(_))) && row_count > 64 {
            menu_window(
                scroll,
                row_count,
                self.composer.reveal_active.get().then_some(self.composer.active),
                row_height,
            )
        } else {
            0..row_count
        };
        let spacer = |len: usize| {
            div()
                .flex_none()
                .h(px(len as f32 * row_height))
                .into_any_element()
        };
        let mut previous = None;
        for n in range.clone() {
            let i = rows[n];
            let e = self.composer.entry(i);
            let group = e.group();
            // Keep catalog and selection order intact. Only the presentation
            // of a settings choice differs from a command or a reference.
            let setting = e.id == "permission-value";
            let title = if matches!(menu,Menu::Browse) {
                match e.browse_group() {
                    0 => locale.text("添加材料","Add materials"),
                    1 => locale.text("执行模式","Execution mode"),
                    2 => locale.text("输入辅助","Input tools"),
                    3 => locale.text("抽屉与会话动作","Conversation actions"),
                    _ => locale.text("技能与插件","Skills and plugins"),
                }
            } else { match e.id.as_str() {
                "permission-value" => locale.text("权限", "Permissions"),
                _ => match group {
                    4 => locale.text("本卡会话","Conversation"),
                    0 if matches!(menu, Menu::Token(_)) => locale.text("指令", "Commands"),
                    0 => locale.text("添加", "Add"),
                    1 => locale.text("指令", "Commands"),
                    2 => locale.text("技能与插件", "Skills and plugins"),
                    _ => {
                        let coverage = self.composer.search_coverage;
                        match (coverage.partial, coverage.more) {
                            (true, true) => locale.text("引用 · 部分目录，前 64 项", "References · Some folders, first 64"),
                            (true, false) => locale.text("引用 · 仅搜索了部分目录", "References · Some folders searched"),
                            (false, true) => locale.text("引用 · 仅显示前 64 项", "References · First 64 matches"),
                            _ => locale.text("引用", "References"),
                        }
                    },
                },
            }};
            if previous != Some(title) {
                previous = Some(title);
                add(
                    None,
                    div()
                        .flex_none()
                        .h(px(if commands { 30. } else { 24. }))
                        .line_height(px(if commands { 28. } else { 24. }))
                        .px(px(if commands { 8. } else { 12. }))
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(11.))
                        .text_color(rgba(st.secondary))
                        .debug_selector(move || format!("composer-group-{title}"))
                        .child(title)
                        .into_any_element(),
                );
            }
            if n == range.start && n > 0 {
                add(None, spacer(n));
            }
            let key = self.composer.row_key(i);
            let dynamic_label;
            let mode_label = if matches!(menu, Menu::Browse) {
                match e.id.as_str() {
                    "session-plan" => locale.text("计划模式","Plan mode"),
                    _ if key.is_goal() => locale.text("目标模式","Goal mode"),
                    "card-action" if e.native == "instructions" => {
                        if let Some(name) = self.hud_context.project_instructions_name.as_deref() {
                            dynamic_label = format!(
                                "{} ({name})",
                                locale.text("项目指令", "Project instructions")
                            );
                            dynamic_label.as_str()
                        } else {
                            &e.label
                        }
                    }
                    _ => &e.label,
                }
            } else { &e.label };
            let checked = matches!(menu, Menu::Browse) && e.browse_group()==1 && match self.composer.mode_pill() {
                Some(ModePill::Plan) => e.id=="session-plan" || e.native=="plan-mode",
                Some(ModePill::ExitingPlanForGoal | ModePill::Intent(DraftIntent::GoalDraft)) => key.is_goal(),
                _ => self.composer.selected.as_ref().is_some_and(|c| c.key.id == key.id && c.key.source == key.source && c.native == e.native),
            };
            let preview_key = key.clone();
            let folder_key = key.clone();
            let disabled = e.disabled.is_some() || e.exact_only;
            let review_setup = e.id == "codex-review" && e.disabled.is_some();
            let narrow_hint = commands && width < 420.
                && matches!(e.kind, Kind::Command(_) | Kind::Permission);
            // Keep both steps visible even on the narrowest card. The full
            // Windows instruction is available by hover and keyboard.
            let native_name = e.id == "agent-panel" && !e.native.eq_ignore_ascii_case(&e.label);
            let reason = if native_name && !disabled && width < 420. {
                e.native.as_str()
            } else if review_setup {
                locale.text("设置沙箱后重连", "Set up sandbox, then reconnect")
            } else {
                e.disabled.as_deref().unwrap_or(&e.detail)
            };
            let row = div()
                .id(("composer-row", n))
                .debug_selector(move || format!("composer-row-{n}"))
                .flex_none()
                .flex()
                .items_center()
                .gap(px(if commands { 6. } else { 8. }))
                .h(px(if commands { COMMAND_ROW_HEIGHT } else { SKILL_ROW_HEIGHT }))
                .px(px(if commands { 8. } else { 12. }))
                .when(commands, |r| r.rounded(px(12.)).line_height(px(20.)))
                .when(n == self.composer.active, |r| r.bg(rgba(st.hover)))
                .when(!disabled, |r| {
                    r.cursor_pointer().on_mouse_move(cx.listener(move |v, _, _, cx| v.point_at_option(n, cx))).on_click(
                        cx.listener(move |v, _, w, cx| v.choose(key.clone(), false, w, cx)),
                    )
                })
                .when(disabled, |r| r.text_color(rgba(st.caption)))
                .when(setting, |r| {
                    r.child(div().flex_none().w(px(14.)).child(
                        if e.label.starts_with("✓ ") { "✓" } else { "" }
                    ))
                })
                .when(!setting, |r| {
                    let color = if disabled { st.caption } else { st.text };
                    r.child(div().flex_none().size(px(14.)).flex().items_center().justify_center()
                        .child(command_icon(e, color)))
                })
                .child(div().min_w_0().truncate().child(
                    if setting { e.native.clone() }
                    else if checked { format!("✓ {mode_label}") }
                    else if e.native=="dictate" && self.voice_active() { locale.text("● 停止听写","● Stop dictation").into() }
                    else { mode_label.to_owned() }
                ))
                .when(e.kind == Kind::Directory, |r| {
                    r.child(div().flex_1())
                        .child(div().flex_none().text_size(px(11.)).text_color(rgba(st.secondary))
                            .child(locale.text("引用目录", "Reference")))
                        .child(div().id(("composer-folder-open", n)).flex_none()
                            .h(px(26.)).line_height(px(26.)).px(px(8.)).rounded(px(6.))
                            .text_size(px(12.)).text_color(rgba(st.text)).cursor_pointer()
                            .hover(|b| b.bg(rgba(st.input_bg)))
                            .child(locale.text("进入 ›", "Open ›"))
                            .on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default())
                            .on_click(cx.listener(move |v, _, _, cx| {
                                cx.stop_propagation();
                                v.browse_folder(Some(&folder_key), cx);
                            })))
                })
                .when(!setting && width > 300. && (!narrow_hint || reason.is_empty())
                    && !(native_name && width < 420.)
                    && !e.native.is_empty() && !e.native.eq_ignore_ascii_case(&e.label)
                    && !matches!(e.kind, Kind::File | Kind::Skill | Kind::Reference | Kind::Directory)
                    && e.id != "discovered", |r| {
                    r.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(rgba(st.secondary))
                            .child(e.native.clone()),
                    )
                })
                .when(!e.source.is_empty() && (matches!(e.kind, Kind::Skill | Kind::Reference)
                    || e.id == "discovered"), |r| {
                    r.child(
                        div()
                            .max_w(px(104.))
                            .truncate()
                            .text_size(px(11.))
                            .text_color(rgba(st.secondary))
                            .child(e.source_label(self.strip_locale).to_owned()),
                    )
                })
                .when(e.kind != Kind::Directory && (width > 360. || disabled || commands), |r| {
                    r.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .when(narrow_hint, |r| r.whitespace_normal().line_clamp(2))
                            .when(!narrow_hint, |r| r.truncate())
                            .text_right()
                            .text_size(px(12.))
                            .line_height(px(if narrow_hint { 15. } else { 18. }))
                            .text_color(rgba(st.secondary))
                            .child(reason.to_owned()),
                    )
                });
            let row = row.when(review_setup, |r| {
                let instruction = e.detail.clone();
                let tip_id = SharedString::from(format!("composer-row-tip-{n}-{tip_epoch}"));
                r.relative().child(
                    div()
                        .id(tip_id)
                        .absolute()
                        .inset_0()
                        .tooltip(move |w, cx| {
                            crate::conversation_input::wrapped_tooltip(
                                instruction.clone(),
                                px(230.),
                                w,
                                cx,
                            )
                        }),
                )
            });
            let row=row.when(e.kind==Kind::Skill && !disabled && e.source!="mcp" && e.version.contains(':'),|r| {
                r.child(Button::new(SharedString::from(format!("skill-body-{n}-{tip_epoch}"))).small().ghost()
                    .label(locale.text("预览","Preview"))
                    .tooltip(locale.text("查看正文，不调用技能","Read without invoking"))
                    .on_click(cx.listener(move |v,_,_,cx| {
                        cx.stop_propagation();
                        v.request_skill_text(Some(preview_key.clone()),false,cx);
                    })))
            });
            add(Some(n), row.into_any_element());
        }
        if range.end < row_count {
            add(None, spacer(row_count - range.end));
        }
        if let Some(link) = all_skills {
            add(Some(row_count), link.into_any_element());
        }
        finish(panel, target, child)
    }
}
