use super::*;
use matou_native_core::dispatch_roles::DEFAULT_HANDBOOK;

pub(super) struct Handbook {
    pub(super) open: bool,
    pub(super) editor: Entity<RenameInput>,
    pub(super) original: Entity<RenameInput>,
    saved: String,
    preview: bool,
    confirming: bool,
    before_reset: Option<String>,
    notice: Option<Result<(), String>>,
    tabs: [FocusHandle; 2],
    compare: FocusHandle,
    reset: FocusHandle,
    cancel: FocusHandle,
    discard: FocusHandle,
    save: FocusHandle,
}

impl Handbook {
    pub(super) fn new(text: String, cx: &mut Context<DispatchRolesPanel>) -> Self {
        let editor = cx.new(|cx| {
            RenameInput::instructions(text.clone(), cx.focus_handle().tab_stop(true), cx)
        });
        let original = cx.new(|cx| {
            let mut input = RenameInput::instructions(
                DEFAULT_HANDBOOK.into(),
                cx.focus_handle().tab_stop(true),
                cx,
            );
            input.set_document_read_only(true, cx);
            input
        });
        let focus = || cx.focus_handle().tab_stop(true);
        Self {
            open: false,
            editor,
            original,
            saved: text,
            preview: false,
            confirming: false,
            before_reset: None,
            notice: None,
            tabs: [focus(), focus()],
            compare: focus(),
            reset: focus(),
            cancel: focus(),
            discard: focus(),
            save: focus(),
        }
    }

    pub(super) fn changed(&mut self, cx: &App) {
        self.notice = None;
        self.confirming = false;
        if self.editor.read(cx).text != DEFAULT_HANDBOOK {
            self.before_reset = None;
        }
    }

    fn can_save(&self, cx: &App) -> bool {
        let input = self.editor.read(cx);
        !self.preview
            && !self.confirming
            && !input.composing()
            && input.text != self.saved
            && !input.text.trim().is_empty()
    }
}

impl DispatchRolesPanel {
    pub(super) fn tabs(&self, colors: Colors, cx: &mut Context<Self>) -> Div {
        let h = &self.handbook;
        let mut tabs = div()
            .flex()
            .flex_none()
            .rounded(px(8.))
            .p(px(3.))
            .bg(rgba(colors.palette.line));
        for (i, label) in [
            self.text("执行者与模型", "Agents & models"),
            self.text("协作手册", "Handbook"),
        ]
        .into_iter()
        .enumerate()
        {
            let active = h.open == (i == 1);
            let dirty = if i == 1 {
                h.editor.read(cx).text != h.saved
            } else {
                self.draft != self.saved
            };
            let tab = div()
                .h(px(26.))
                .flex()
                .items_center()
                .px(px(10.))
                .rounded(px(6.))
                .text_size(px(12.))
                .font_weight(FontWeight(550.))
                .when(active, |el| el.bg(rgba(colors.control)))
                .when(!active, |el| el.text_color(rgba(colors.palette.muted)))
                .child(label)
                .when(dirty, |el| {
                    el.child(
                        div()
                            .ml(px(4.))
                            .size(px(5.))
                            .rounded_full()
                            .bg(rgba(colors.palette.accent)),
                    )
                });
            tabs = tabs.child(Self::button(
                ("dispatch-tab", i),
                tab,
                &h.tabs[i],
                true,
                move |this, _, cx| {
                    this.handbook.open = i == 1;
                    this.handbook.confirming = false;
                    cx.notify();
                },
                cx,
            ));
        }
        tabs
    }

    fn save_handbook(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let h = &mut self.handbook;
        if !h.can_save(cx) {
            return;
        }
        let text = &h.editor.read(cx).text;
        h.notice = Some(self.store.save_handbook(text).map_err(|e| e.to_string()));
        if matches!(h.notice, Some(Ok(()))) {
            h.saved.clone_from(text);
            h.before_reset = None;
        }
        cx.notify();
    }

    pub(super) fn handbook_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = &event.keystroke.modifiers;
        let shortcut = if cfg!(target_os = "macos") {
            modifiers.platform
        } else {
            modifiers.control
        };
        if event.keystroke.key == "s" && shortcut && !modifiers.alt && !modifiers.shift {
            self.save_handbook(window, cx);
            cx.stop_propagation();
        } else if event.keystroke.key == "escape"
            && (self.handbook.preview || self.handbook.confirming)
        {
            if self.handbook.confirming {
                self.handbook.confirming = false;
            } else {
                self.handbook.preview = false;
            }
            cx.stop_propagation();
            cx.notify();
        }
    }

    pub(super) fn handbook_view(
        &self,
        colors: Colors,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let h = &self.handbook;
        let input = h.editor.read(cx);
        let composing = input.composing();
        let dirty = input.text != h.saved;
        let custom = input.text != DEFAULT_HANDBOOK;
        let visible = if h.preview { &h.original } else { &h.editor };
        let label = if h.preview {
            self.text("默认原文 · 只读", "Default · Read only")
        } else if dirty {
            self.text("未保存", "Unsaved")
        } else if custom {
            self.text("已自定义", "Custom")
        } else {
            self.text("默认", "Default")
        };
        let (notice, tint) = if h.preview {
            (
                self.text("正在查看默认原文，草稿已保留。", "Your draft is preserved.")
                    .to_owned(),
                colors.palette.muted,
            )
        } else if input.text.trim().is_empty() {
            (
                self.text(
                    "手册不能为空，可以恢复默认。",
                    "Enter text or restore the default.",
                )
                .to_owned(),
                colors.error,
            )
        } else if let Some(result) = &h.notice {
            match result {
                Ok(()) => (
                    self.text(
                        "已保存。新任务和进行中任务的下一轮使用新版。",
                        "Saved for new tasks and the next round of active tasks.",
                    )
                    .to_owned(),
                    colors.success,
                ),
                Err(e) => (
                    format!(
                        "{} {e}",
                        self.text("保存失败，草稿已保留。", "Save failed. Draft retained.")
                    ),
                    colors.error,
                ),
            }
        } else if dirty && h.before_reset.is_some() {
            (
                self.text(
                    "已恢复默认，保存后生效。",
                    "Default restored. Save to apply.",
                )
                .to_owned(),
                colors.palette.muted,
            )
        } else {
            (
                self.text(
                    "仅用于码头内的派活，不修改独立技能。",
                    "Only affects Matou dispatches, not the standalone skill.",
                )
                .to_owned(),
                colors.palette.muted,
            )
        };
        let compare = Self::button(
            "handbook-compare",
            self.action(
                colors,
                if h.preview {
                    self.text("返回编辑", "Back to edit")
                } else {
                    self.text("查看默认原文", "View default")
                },
                false,
            )
            .min_w(px(94.)),
            &h.compare,
            !h.confirming,
            |this, _, cx| {
                this.handbook.preview = !this.handbook.preview;
                cx.notify();
            },
            cx,
        );
        let reset = Self::button(
            "handbook-reset",
            self.action(
                colors,
                if h.confirming {
                    self.text("确认恢复", "Confirm")
                } else {
                    self.text("恢复默认", "Restore default")
                },
                false,
            ),
            &h.reset,
            custom && !composing,
            |this, _, cx| {
                let h = &mut this.handbook;
                if h.confirming {
                    h.before_reset = Some(h.editor.read(cx).text.clone());
                    h.editor
                        .update(cx, |input, cx| input.replace_document(DEFAULT_HANDBOOK, cx));
                    h.preview = false;
                }
                h.confirming = !h.confirming;
                cx.notify();
            },
            cx,
        );
        let bar = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.))
            .flex_none()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight(600.))
                            .child(self.text("协作手册", "Handbook")),
                    )
                    .when(!compact || !h.confirming, |el| {
                        el.child(
                            Self::label(colors, label)
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .bg(rgba(colors.palette.accent_soft))
                                .text_color(rgba(colors.palette.accent)),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .when(!compact && !h.confirming, |el| {
                        el.child(Self::label(
                            colors,
                            format!(
                                "{} {}",
                                visible.read(cx).text.chars().count(),
                                self.text("字", "characters")
                            ),
                        ))
                    })
                    .when(h.confirming, |el| {
                        el.child(Self::button(
                            "handbook-cancel",
                            self.action(colors, self.text("取消", "Cancel"), false),
                            &h.cancel,
                            true,
                            |this, _, cx| {
                                this.handbook.confirming = false;
                                cx.notify()
                            },
                            cx,
                        ))
                    })
                    .child(reset),
            );
        let actions = div()
            .flex()
            .flex_none()
            .gap(px(7.))
            .when(h.before_reset.is_some() && !h.preview, |el| {
                el.child(Self::button(
                    "handbook-undo",
                    self.action(colors, self.text("撤销恢复", "Undo reset"), false),
                    &h.cancel,
                    true,
                    |this, _, cx| {
                        let h = &mut this.handbook;
                        if let Some(previous) = h.before_reset.take() {
                            h.editor
                                .update(cx, |input, cx| input.replace_document(&previous, cx));
                        }
                        cx.notify();
                    },
                    cx,
                ))
            })
            .child(Self::button(
                "handbook-discard",
                self.action(colors, self.text("放弃修改", "Discard"), false),
                &h.discard,
                dirty && !h.preview && !composing,
                |this, _, cx| {
                    let h = &mut this.handbook;
                    h.before_reset = None;
                    h.editor
                        .update(cx, |input, cx| input.replace_document(&h.saved, cx));
                    cx.notify();
                },
                cx,
            ))
            .child(Self::button(
                "handbook-save",
                self.action(colors, self.text("保存", "Save"), true),
                &h.save,
                h.can_save(cx),
                Self::save_handbook,
                cx,
            ));
        div().flex().flex_col().flex_1().min_h_0().gap(px(10.))
            .child(div().flex().items_center().justify_between().gap(px(10.)).flex_none()
                .child(Self::label(colors,self.text("所有项目共用。新任务立即生效，进行中的任务从下一轮起生效。","Applies to all projects. Active tasks switch at the next round.")).flex_1().min_w_0().whitespace_normal())
                .child(compare))
            .child(colors.card().flex_1().min_h_0().child(bar)
            .when(h.confirming,|el|el.child(Self::label(colors,self.text("用默认手册替换当前内容？保存后生效，模型和职责不变。","Replace this draft with the default? Models and roles are unaffected.")).text_color(rgba(colors.error))))
            .child(div().flex().flex_1().min_h_0().border_t_1().border_color(rgba(colors.palette.line)).child(visible.clone())))
            .child(div().flex().flex_none().items_center().justify_between().pt(px(10.)).border_t_1().border_color(rgba(colors.palette.line)).gap(px(8.))
                .when(compact,|el|el.flex_col().items_end())
                .child(Self::label(colors,notice).when(!compact,|el|el.flex_1()).when(compact,|el|el.w_full()).min_w_0().whitespace_normal().text_color(rgba(tint)))
                .child(actions))
    }
}
