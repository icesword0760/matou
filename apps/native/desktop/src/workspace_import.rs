//! Multi-select over the existing project history loader. Opening the
//! catalog is read-only. No provider is launched until the user confirms.
use super::*;
use matou_native_runtime::conversation::continuation::{Line, TextHistory};

#[derive(Default)]
pub(super) struct Imports {
    pub batch: bool,
    pub reviewing: bool,
    pub selected: Vec<TextHistory>,
}

impl SessionLoader {
    pub(super) fn in_batch(&self, session: &LoaderSession) -> bool {
        self.imports
            .selected
            .iter()
            .any(|h| h.provider == self.provider && h.original == session.id)
    }

    pub(super) fn importable(&self) -> bool {
        self.conversation
            && !self.history
            && self.selected_session().is_some_and(|s| {
                s.loaded_by.is_none()
                    && s.imported.is_none()
                    && s.cwd
                        .as_deref()
                        .is_some_and(|cwd| same_directory(cwd, &self.cwd))
            })
            && self.error.is_none()
            && !self.loading_detail
            && !self.loading_earlier
            && self.pending_detail.is_none()
            && self.import_lines().any(|e| e.kind == "user")
    }

    fn import_lines(&self) -> impl Iterator<Item = &LoaderEvent> {
        self.events
            .iter()
            .rev()
            .filter(|e| {
                matches!(e.kind.as_str(), "user" | "assistant")
                    && !e.text.trim().is_empty()
                    && e.tool_name.is_none()
            })
            .take(128)
            .scan(64 * 1024usize, |size, e| {
                *size = size.checked_sub(e.text.len() + 32)?;
                Some(e)
            })
    }
    fn history_text(&self) -> Option<Vec<Line>> {
        if !self.importable() {
            return None;
        }
        let mut rows = self
            .import_lines()
            .map(|e| Line {
                user: e.kind == "user",
                time: None,
                text: e.text.to_string(),
            })
            .collect::<Vec<_>>();
        rows.reverse();
        let first = rows.iter().position(|row| row.user)?;
        rows.drain(..first);
        Some(rows)
    }

    pub(super) fn import_notice(&self, l: InterfaceLocale) -> &'static str {
        let Some(s) = self.selected_session() else {
            return l.text(
                "先选择一条记录并核对右侧预览",
                "Select a session and review its preview.",
            );
        };
        if s.loaded_by.is_some() {
            return l.text(
                "已有原卡，跳过重复导入。",
                "Already open. Skipping duplicate.",
            );
        }
        if s.imported.is_some() {
            return l.text(
                "已导入，可回到文字副本。",
                "Already imported. Return to the text copy.",
            );
        }
        if self.in_batch(s) {
            return l.text(
                "已选中，再点一次可移出。",
                "Selected. Click again to remove.",
            );
        }
        if s.cwd
            .as_deref()
            .is_none_or(|dir| !same_directory(dir, &self.cwd))
        {
            return l.text(
                "目录不同或无法核实，已跳过。",
                "Directory differs or is unknown. Skipped.",
            );
        }
        if self.loading_detail || self.pending_detail.is_some() {
            return l.text("正在读取预览…", "Loading preview…");
        }
        if !self
            .events
            .iter()
            .any(|e| e.kind == "user" && !e.text.trim().is_empty())
        {
            return l.text(
                "尚无可用的用户消息，请载入更早记录。",
                "No user messages. Load earlier history.",
            );
        }
        l.text(
            "只带已预览的对话文字，不含权限、工具和附件。",
            "Previewed messages only. No permissions, tools or attachments.",
        )
    }
}

fn same_directory(a: &str, b: &str) -> bool {
    // No filesystem reads on every render. The owner also canonicalizes
    // both paths before accepting the transfer.
    std::path::Path::new(a) == std::path::Path::new(b)
}

impl Workspace {
    pub(super) fn workspace_import_source(&self, id: &str) -> Option<String> {
        if !self
            .hierarchy
            .as_ref()
            .and_then(|h| h.workspace.as_ref())
            .is_some_and(|w| w.id == id)
            || self.workspace_invalid(id)
        {
            return None;
        }
        let workspace = self.workspaces.iter().find(|w| w.id == id)?;
        self.level_focus()
            .into_iter()
            .chain(self.order.iter().map(String::as_str))
            .find(|card| {
                self.graph_node(card).is_some_and(|node| {
                    node["archivedAt"].is_null()
                        && node["cwd"]
                            .as_str()
                            .is_some_and(|cwd| same_directory(cwd, &workspace.root_directory))
                        && self.session_loader_blocked_reason(card, node).is_none()
                })
            })
            .map(str::to_owned)
    }
    pub(super) fn open_workspace_import(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace_menu = None;
        if !self.data_root.as_deref().is_some_and(|r| {
            ConversationMode::agent_launch_mode(r) == ConversationMode::Conversation
        }) {
            self.show_error_toast(
                self.locale.text(
                    "请在设置的「会话卡片」中开启会话界面，再导入本机记录。",
                    "Enable conversation view in Card settings to import sessions.",
                ),
                cx,
            );
            return;
        }
        let Some(source) = self.workspace_import_source(id) else {
            self.show_error_toast(
                self.locale.text(
                    "请先打开这个项目根目录的画布。",
                    "Open a canvas at this project root first.",
                ),
                cx,
            );
            return;
        };
        self.open_session_loader(&source, window, cx);
        if let Some(TabDialog::SessionLoader(s)) = &mut self.dialog
            && s.conversation
            && s.session_id == source
        {
            s.imports.batch = true;
            cx.notify();
        }
    }

    pub(super) fn return_to_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(TabDialog::SessionLoader(s)) = &self.dialog else {
            return;
        };
        let Some(item) = s
            .selected_session()
            .filter(|item| item.imported.is_some() || item.loaded_by.is_some())
        else {
            return;
        };
        let source = s.session_id.clone();
        let resume = (s.provider.to_string(), item.id.clone());
        self.close_dialog(window, cx);
        self.open_agent_sibling(&source, Some(resume), None, true, cx);
    }
    pub(super) fn choose_for_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(TabDialog::SessionLoader(state)) = &mut self.dialog else {
            return;
        };
        if !state.conversation || state.history || state.imports.reviewing {
            return;
        }
        let Some(s) = state.selected_session() else {
            return;
        };
        if let Some(index) = state
            .imports
            .selected
            .iter()
            .position(|item| item.original == s.id && item.provider == state.provider)
        {
            state.imports.selected.remove(index);
        } else {
            let Some(rows) = state.history_text() else {
                return;
            };
            let next = TextHistory {
                provider: state.provider.into(),
                original: s.id.clone(),
                title: s.title.clone(),
                cwd: state.cwd.clone(),
                rows,
            };
            state.imports.selected.push(next);
        }
        if !state.imports.batch && !state.imports.selected.is_empty() {
            self.review_import(window, cx);
            return;
        }
        cx.notify();
    }

    pub(super) fn review_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(TabDialog::SessionLoader(s)) = &mut self.dialog
            && !s.imports.selected.is_empty()
        {
            s.imports.reviewing = true;
            window.focus(&self.dialog_controls[10]);
            cx.notify();
        }
    }
    pub(super) fn revise_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(TabDialog::SessionLoader(s)) = &mut self.dialog {
            s.imports.reviewing = false;
            if !s.imports.batch {
                s.imports.selected.clear();
            }
            window.focus(&s.list_focus);
            cx.notify();
        }
    }
    pub(super) fn finish_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parent = self.level_parent().map(str::to_owned);
        let scene = self.active_scene_id().map(str::to_owned);
        let Some(TabDialog::SessionLoader(s)) = &mut self.dialog else {
            return;
        };
        if !s.conversation
            || !s.imports.reviewing
            || s.imports.selected.is_empty()
            || scene.as_deref() != Some(&s.scene_id)
        {
            return;
        }
        let source_session_id = s.session_id.clone();
        let scene_id = s.scene_id.clone();
        let selected = std::mem::take(&mut s.imports.selected);
        self.close_dialog(window, cx);
        self.flush_geometry(cx);
        self.clear_pending_split();
        self.cancel_new_card_reveal();
        let mut submitted = 0;
        for item in selected {
            let command = Command::CreateAgentSibling {
                scene_id: scene_id.clone(),
                source_session_id: source_session_id.clone(),
                parent_session_id: parent.clone(),
                resume: None,
                branch: None,
                text_history: Some(Box::new(item)),
            };
            if self
                .commands
                .send_at(self.runtime_generation, command)
                .is_err()
            {
                self.show_error_toast(
                    self.locale.text(
                        "导入中断，已创建的卡片仍会保留。",
                        "Import interrupted. Created cards were kept.",
                    ),
                    cx,
                );
                return;
            }
            // Each request produces a separate graph focus receipt.
            self.record_pending_shell_focus(true);
            submitted += 1;
        }
        self.show_toast(
            match self.locale {
                InterfaceLocale::Chinese => format!("正在导入 {submitted} 条记录…"),
                InterfaceLocale::English => format!("Importing {submitted} sessions…"),
            },
            cx,
        );
    }

    pub(super) fn import_review(
        &self,
        s: &SessionLoader,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let l = self.locale;
        let skin = self.skin().as_ref();
        let n = s.imports.selected.len();
        let title = match l {
            InterfaceLocale::Chinese => format!("导入 {n} 条会话文字？"),
            InterfaceLocale::English => format!("Import {n} conversations?"),
        };
        let cancel = self.button(
            tabs_ui::dialog_button("import-back", l.text("返回", "Back"), false, false, skin),
            &self.dialog_controls[10],
            Self::revise_import,
            cx,
        );
        let confirm = self.button(
            tabs_ui::dialog_button(
                "import-confirm",
                l.text("创建会话卡片", "Create cards"),
                true,
                false,
                skin,
            ),
            &self.dialog_controls[2],
            Self::finish_import,
            cx,
        );
        let size = f32::from(w.viewport_size().height);
        let rows = div()
            .id("import-review-list")
            .max_h(px((size * 0.35).max(70.)))
            .overflow_y_scroll()
            .children(s.imports.selected.iter().map(|h| {
                div()
                    .py(px(5.))
                    .text_size(px(13.))
                    .truncate()
                    .child(format!(
                        "{} · {} {} · {}",
                        h.provider,
                        h.rows.len(),
                        l.text("条消息", "messages"),
                        h.display_title()
                    ))
            }));
        tabs_ui::dialog_overlay("import-review").occlude()
            .child(tabs_ui::dialog_panel(f32::from(w.viewport_size().width),skin)
            .child(tabs_ui::dialog_header().child(tabs_ui::dialog_title(title,skin)))
            .child(tabs_ui::dialog_body(skin).child(ui_text(l.text(
                "在当前画布创建同级卡片。每条取已载入的最近问答，最多 128 条消息、64 KiB。不带工具、附件和授权，不修改原记录。第一次发送会带上这些文字。",
                "Create peer cards with the loaded conversation text, up to 128 messages and 64 KiB each. No tools, attachments or grants transfer. Originals stay unchanged. History is included on your first send."
            )).pre_line()).child(rows))
            .child(tabs_ui::dialog_footer().child(cancel).child(confirm))).into_any_element()
    }
}
