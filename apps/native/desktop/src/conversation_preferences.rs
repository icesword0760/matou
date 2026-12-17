//! App-owned conversation preferences. No changes to provider dotfiles,
//! terminal keymaps or a project's checked-in configuration.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;

const NAME: &str = "conversation-preferences.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    SendShortcut,
    CompactTools,
    Model,
    Context,
    Agents,
    Quota,
}
impl Field {
    fn name(self) -> &'static str {
        match self {
            Self::SendShortcut => "modifiedEnter",
            Self::CompactTools => "compactTools",
            Self::Model => "model",
            Self::Context => "context",
            Self::Agents => "agents",
            Self::Quota => "quota",
        }
    }
    const ALL: [Self; 6] = [
        Self::SendShortcut,
        Self::CompactTools,
        Self::Model,
        Self::Context,
        Self::Agents,
        Self::Quota,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preferences {
    pub modified_enter: bool,
    pub compact_tools: bool,
    pub model: bool,
    pub context: bool,
    pub agents: bool,
    pub quota: bool,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            modified_enter: false,
            compact_tools: false,
            model: true,
            context: true,
            agents: true,
            quota: true,
        }
    }
}

impl Preferences {
    pub fn get(&self, key: Field) -> bool {
        match key {
            Field::SendShortcut => self.modified_enter,
            Field::CompactTools => self.compact_tools,
            Field::Model => self.model,
            Field::Context => self.context,
            Field::Agents => self.agents,
            Field::Quota => self.quota,
        }
    }
    fn apply(&mut self, v: &Value) {
        let value = |key: Field| v[key.name()].as_bool();
        self.modified_enter = value(Field::SendShortcut).unwrap_or(self.modified_enter);
        self.compact_tools = value(Field::CompactTools).unwrap_or(self.compact_tools);
        self.model = value(Field::Model).unwrap_or(self.model);
        self.context = value(Field::Context).unwrap_or(self.context);
        self.agents = value(Field::Agents).unwrap_or(self.agents);
        self.quota = value(Field::Quota).unwrap_or(self.quota);
    }

    pub fn hint(&self, locale: matou_native_core::sessions::InterfaceLocale) -> &'static str {
        if self.modified_enter {
            if cfg!(target_os = "macos") {
                locale.text(
                    "⌘Enter 发送 · Enter 换行",
                    "⌘Enter to send · Enter for a new line",
                )
            } else {
                locale.text(
                    "Ctrl+Enter 发送 · Enter 换行",
                    "Ctrl+Enter to send · Enter for a new line",
                )
            }
        } else {
            locale.text(
                "Enter 发送 · Shift+Enter 换行",
                "Enter to send · Shift+Enter for a new line",
            )
        }
    }
}

#[derive(Clone, Debug)]
pub enum Change {
    Set {
        key: Field,
        enabled: bool,
        project: Option<String>,
    },
    Reset {
        project: Option<String>,
    },
}

#[derive(Clone, Default)]
pub struct Store(Value);
impl Store {
    pub fn load(root: Option<&Path>) -> Self {
        root.and_then(|root| Self::read(root).ok())
            .unwrap_or_default()
    }
    fn read(root: &Path) -> Result<Self> {
        let path = root.join(NAME);
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self(json!({"default":{},"projects":{}})));
            }
            Err(e) => return Err(e.into()),
        };
        let data: Value = serde_json::from_reader(file)?;
        ensure!(
            data["default"].is_object() && data["projects"].is_object(),
            "Invalid conversation preferences"
        );
        Ok(Self(data))
    }
    pub fn effective(&self, project: Option<&str>) -> Preferences {
        let mut result = Preferences::default();
        result.apply(&self.0["default"]);
        if let Some(id) = project {
            result.apply(&self.0["projects"][id]);
        }
        result
    }
    pub fn overridden(&self, id: &str, key: Field) -> bool {
        self.0["projects"][id][key.name()].is_boolean()
    }

    pub fn update(root: Option<&Path>, change: &Change) -> Result<Self> {
        let root = root.context("Missing application data folder")?;
        let mut store = Self::read(root)?;
        let id = match change {
            Change::Set { project, .. } | Change::Reset { project } => project.as_deref(),
        };
        let target = match id {
            None => &mut store.0["default"],
            Some(id) => {
                ensure!(!id.is_empty(), "No workspace selected");
                store.0["projects"]
                    .as_object_mut()
                    .unwrap()
                    .entry(id)
                    .or_insert_with(|| json!({}))
            }
        };
        ensure!(target.is_object(), "Invalid workspace settings");
        match change {
            Change::Set { key, enabled, .. } => target[key.name()] = json!(enabled),
            Change::Reset { .. } => *target = json!({}),
        }
        let mut tmp = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer(&mut tmp, &store.0)?;
        tmp.as_file().sync_all()?;
        tmp.persist(root.join(NAME))?;
        Ok(store)
    }
}

#[derive(Default)]
pub(crate) struct Editor {
    pub store: Store,
    pub project: Option<(String, String)>,
    pub local: bool,
}

impl Editor {
    pub fn render(
        &self,
        skin: &std::sync::Arc<crate::skin_engine::ResolvedSkin>,
        locale: matou_native_core::sessions::InterfaceLocale,
        read_only: bool,
        cx: &mut gpui::Context<crate::settings_shell::SettingsShell>,
    ) -> gpui::Div {
        use crate::settings_shell::SettingsShellEvent;
        use gpui::{prelude::*, *};
        use gpui_component::{
            Disableable, Sizable,
            button::{Button, ButtonVariants},
        };
        // Settings can be the first place a user encounters conversation
        // controls, before any card has mounted the component theme.
        crate::conversation_skin::mount(skin, cx);
        let c = skin.palette.workspace;
        let l = locale;
        let id = self
            .project
            .as_ref()
            .filter(|_| self.local)
            .map(|v| v.0.clone());
        let current = self.store.effective(id.as_deref());
        let mut controls = div().flex().flex_wrap().items_center().gap(px(6.));
        for (n, label) in [
            l.text("全部工作空间", "All workspaces"),
            l.text("仅当前工作空间", "This workspace"),
        ]
        .into_iter()
        .enumerate()
        {
            let local = n == 1;
            if local && self.project.is_none() {
                continue;
            }
            controls = controls.child(
                Button::new(("conversation-pref-scope", n))
                    .small()
                    .when(self.local == local, |b| b.primary())
                    .when(self.local != local, |b| b.ghost())
                    .label(label)
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.conversation_prefs.local = local;
                        cx.notify();
                    })),
            );
        }
        let reset_id = id.clone();
        controls = controls.child(div().flex_1()).child(
            Button::new("conversation-prefs-reset")
                .small()
                .ghost()
                .disabled(read_only)
                .label(if self.local {
                    l.text("恢复继承", "Inherit defaults")
                } else {
                    l.text("恢复默认", "Reset")
                })
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(SettingsShellEvent::ConversationPreferences(Change::Reset {
                        project: reset_id.clone(),
                    }))
                })),
        );
        let mut panel = div()
            .debug_selector(|| "conversation-preference-controls".into())
            .w_full()
            .mt(px(24.))
            .pt(px(18.))
            .border_t_1()
            .border_color(rgba(c.line))
            .flex()
            .flex_col()
            .gap(px(10.))
            .text_size(px(12.))
            .text_color(rgba(c.text))
            .child(
                div()
                    .font_weight(FontWeight(650.))
                    .child(l.text("会话操作与底栏", "Conversation controls and status bar")),
            )
            .child(controls);
        let scope = if let Some((_, name)) = self.project.as_ref().filter(|_| self.local) {
            format!(
                "{} · {name}",
                l.text(
                    "仅覆盖下方修改的项目",
                    "Changes override individual defaults for"
                )
            )
        } else {
            l.text(
                "下方设置只影响会话界面。终端键位保持原样。",
                "These settings affect conversations only. Terminal shortcuts stay unchanged.",
            )
            .to_owned()
        };
        panel = panel.child(div().text_color(rgba(c.muted)).child(scope));
        let mut footer = div().flex().flex_wrap().gap(px(6.)).items_center();
        for (i, key) in Field::ALL.into_iter().enumerate() {
            let value = current.get(key);
            let project = id.clone();
            let inherited = id
                .as_ref()
                .is_some_and(|id| !self.store.overridden(id, key));
            let label = match key {
                Field::SendShortcut => l.text("发送方式", "Send shortcut"),
                Field::CompactTools => l.text("工具过程", "Tool activity"),
                Field::Model => l.text("模型", "Model"),
                Field::Context => l.text("上下文", "Context"),
                Field::Agents => l.text("子任务", "Subtasks"),
                Field::Quota => l.text("账号额度", "Account quota"),
            };
            let slot = |label: String, selected: bool, enabled: bool| {
                let project = project.clone();
                Button::new(("conversation-pref", i * 2 + usize::from(enabled)))
                    .small()
                    .disabled(read_only)
                    .when(selected, |b| b.primary())
                    .when(!selected, |b| b.ghost())
                    .label(label)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(SettingsShellEvent::ConversationPreferences(Change::Set {
                            key,
                            enabled,
                            project: project.clone(),
                        }))
                    }))
            };
            if matches!(key, Field::SendShortcut | Field::CompactTools) {
                let (a, b) = if key == Field::SendShortcut {
                    (
                        "Enter",
                        if cfg!(target_os = "macos") {
                            "⌘Enter"
                        } else {
                            "Ctrl+Enter"
                        },
                    )
                } else {
                    (l.text("默认", "Default"), l.text("精简", "Compact"))
                };
                panel = panel.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .flex_wrap()
                        .child(div().w(px(84.)).child(label))
                        .child(slot(a.to_owned(), !value, false))
                        .child(slot(b.to_owned(), value, true))
                        .when(inherited, |r| {
                            r.child(
                                div()
                                    .text_color(rgba(c.muted))
                                    .child(l.text("继承全局", "Inherited")),
                            )
                        }),
                );
            } else {
                let text = format!(
                    "{}{}{}",
                    if value { "✓ " } else { "" },
                    label,
                    if inherited {
                        l.text(" · 继承", " · Default")
                    } else {
                        ""
                    }
                );
                footer = footer.child(slot(text, false, !value));
            }
        }
        panel
            .child(div().text_color(rgba(c.muted)).child(current.hint(l)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .child(div().w(px(92.)).child(l.text("底栏显示", "Status bar")))
                    .child(footer),
            )
            .child(div().text_color(rgba(c.muted)).child(l.text(
                "精简时可手动展开已完成的工具过程。审批、提问和异常始终显示。",
                "Expand completed tools when needed. Requests and errors always remain visible.",
            )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_explicit_project_fields_override_live_defaults() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = Some(dir.path());
        Store::update(
            root,
            &Change::Set {
                project: Some("first".into()),
                key: Field::Context,
                enabled: false,
            },
        )?;
        Store::update(
            root,
            &Change::Set {
                project: None,
                key: Field::SendShortcut,
                enabled: true,
            },
        )?;
        let config = Store::load(root);
        assert!(!config.effective(Some("first")).context);
        assert!(config.effective(Some("first")).modified_enter);
        assert!(config.effective(Some("other")).context);
        let reset = Store::update(
            root,
            &Change::Reset {
                project: Some("first".into()),
            },
        )?;
        assert_eq!(reset.effective(Some("first")), reset.effective(None));
        Ok(())
    }
}
