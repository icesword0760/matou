//! Shared connection directory and independent main-session choices.
//! Claude uses the existing assignment, search and compaction editors.
use super::*;

const TABS: [(&str, &str, &str); 4] = [
    ("claude-code", "Claude Code", "anthropic-messages"),
    ("antigravity", "Antigravity", "gemini"),
    ("codex", "Codex", "openai-responses"),
    ("dsh", "DSH", "openai-completions"),
];

#[derive(Default)]
pub(super) struct Panel {
    pub(super) tab: usize,
    sources: SourceDrafts,
    picker: Option<(Field, usize)>,
    bounds: Rc<RefCell<[Option<Bounds<Pixels>>; 7]>>,
    scroll: ScrollHandle,
    buttons: std::collections::HashMap<String, FocusHandle>,
    catalogs: std::collections::HashMap<String, (Entity<RenameInput>, Entity<RenameInput>)>,
    open: Option<String>,
    editing: HashMap<String, Value>,
    submitted: Option<(String, Vec<Value>)>,
    windows: HashMap<&'static str, WindowEdit>,
    error: Option<&'static str>,
}

struct WindowEdit {
    input: Entity<RenameInput>,
    _changes: Subscription,
}

impl WindowEdit {
    fn tokens(&self, cx: &App) -> Option<u64> {
        let field = self.input.read(cx);
        if field.composing() {
            return None;
        }
        field
            .text
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && *n <= i64::MAX as u64)
    }
}

fn window_options(
    agent: &str,
    limit: u64,
    current: Option<u64>,
    l: InterfaceLocale,
) -> Vec<(String, Value)> {
    if agent == "antigravity" {
        let mut options = vec![(l.text("模型默认", "Model default").into(), Value::Null)];
        for (label, n) in [
            ("128K", 128_000),
            ("256K", 256_000),
            ("512K", 512_000),
            ("1M", 1_000_000),
        ] {
            if n <= limit {
                options.push((label.into(), json!(n)));
            }
        }
        return options;
    }
    let native = if agent == "dsh" {
        l.text("型号上限", "Model limit")
    } else {
        l.text("跟随原生", "Native")
    };
    let mut options = vec![(native.to_owned(), Value::Null)];
    for n in [128_000, 512_000] {
        if n < limit {
            options.push((format!("{}K", n / 1000), json!(n)));
        }
    }
    options.push((
        format!(
            "{} · {}",
            l.text("最大可用", "Maximum"),
            format_tokens(limit)
        ),
        json!(limit),
    ));
    if let Some(n) = current
        && !options.iter().any(|(_, v)| *v == n)
    {
        options.push((format!("{} tokens", format_tokens(n)), json!(n)));
    }
    options.push((l.text("自定义…", "Custom…").to_owned(), json!("custom")));
    options
}

fn catalog_change(list: &mut Vec<Value>, original: Option<&Value>, replacement: Value) -> bool {
    if list
        .iter()
        .any(|row| row["id"] == replacement["id"] && Some(row) != original)
    {
        return false;
    }
    if let Some(old) = original {
        let Some(row) = list.iter_mut().find(|row| **row == *old) else {
            return false;
        };
        *row = replacement;
    } else {
        list.push(replacement);
    }
    true
}

fn native_source(agent: &str, l: InterfaceLocale) -> &'static str {
    match agent {
        "antigravity" => l.text(
            "沿用 Antigravity 启动配置",
            "Use Antigravity launch settings",
        ),
        "codex" => l.text("沿用 Codex 启动配置", "Use Codex launch settings"),
        "dsh" => l.text("沿用 DSH 原生配置", "Use native DSH profile"),
        _ => l.text("按角色分配", "Role assignments"),
    }
}

fn saved_source(agent: &str, slots: &Value, rows: &[Value], l: InterfaceLocale) -> String {
    let saved = &slots["default"]["target"];
    if agent == "claude-code" || saved.is_null() || saved["source"] == "agy-native" {
        return native_source(agent, l).into();
    }
    let provider = rows.iter().find(|r| {
        r["id"] == saved["providerId"]
            && r["cli"] == saved["source"]
            && r["agentCatalogs"][agent]["models"]
                .as_array()
                .is_some_and(|ms| ms.iter().any(|m| m["id"] == saved["model"]))
    });
    format!(
        "{} · {}",
        provider
            .and_then(|r| r["name"].as_str())
            .unwrap_or(l.text("配置不可用", "Unavailable")),
        saved["model"].as_str().unwrap_or("—")
    )
}

fn group() -> Div {
    div().flex().items_center().flex_wrap().gap(px(6.))
}
fn field_box(input: Entity<RenameInput>, color: u32) -> Div {
    div()
        .flex()
        .items_center()
        .min_w(px(118.))
        .flex_1()
        .h(px(32.))
        .px(px(8.))
        .border_1()
        .border_color(rgba(color))
        .rounded(px(6.))
        .child(input)
}

impl SettingsShell {
    pub(super) fn agent_channels(&self) -> Vec<Value> {
        let mut rows = Vec::new();
        if self.agents.tab == 0 {
            rows.extend(
                self.providers
                    .providers()
                    .iter()
                    .filter(|r| r["builtIn"] == true || r["kind"] == "subscription")
                    .cloned(),
            );
        }
        rows.extend(self.providers.shared.iter().cloned());
        rows
    }

    pub(super) fn agent_references(&self, source: &str, id: &str) -> Vec<&'static str> {
        TABS.iter()
            .filter_map(|&(key, label, _)| {
                let used = if key == "claude-code" {
                    let reference =
                        matou_native_core::provider_config::claude_reference(source, id);
                    self.assignments
                        .references_provider(&reference, &self.providers)
                        || self.compaction.draft.as_ref().is_some_and(|draft| {
                            let value = draft.input();
                            value["mode"] == "custom" && value["providerId"] == reference
                        })
                } else {
                    self.agents.sources.0.get(key).is_some_and(|staged| {
                        staged["source"] == source && staged["providerId"] == id
                    }) || ["default", "draft"].iter().any(|slot| {
                        ["target", "compaction"].iter().any(|field| {
                            let target = &self.providers.agents[key][slot][field];
                            target["source"] == source && target["providerId"] == id
                        })
                    })
                };
                used.then_some(label)
            })
            .collect()
    }

    fn agent_button(
        &mut self,
        key: String,
        label: String,
        selected: bool,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let color = self.skin.palette.workspace;
        let focus = self
            .agents
            .buttons
            .entry(key.clone())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let button = div()
            .debug_selector(|| key.clone())
            .id(SharedString::from(key))
            .flex()
            .px(px(10.))
            .py(px(6.))
            .rounded(px(6.))
            .border_1()
            .border_color(rgba(if selected { color.accent } else { color.line }))
            .bg(rgba(color.panel))
            .text_size(px(12.))
            .text_color(rgba(if selected { color.accent } else { color.text }))
            .hover(move |s| s.border_color(rgba(color.accent)))
            .child(label);
        if self.busy() || self.providers.loading() {
            return button.opacity(0.6);
        }
        wire_button(
            button,
            &focus,
            6.,
            true,
            move |this, _, cx| {
                this.agents.error = None;
                action(this, cx);
                cx.notify();
            },
            cx,
        )
    }

    pub(super) fn agent_tabs(&mut self, cx: &mut Context<Self>) -> Div {
        let mut row = group().mt(px(16.));
        for (i, (agent, name, _)) in TABS.into_iter().enumerate() {
            let dirty = if i == 0 {
                self.assignments.dirty()
                    || self
                        .compaction
                        .draft
                        .as_ref()
                        .zip(self.providers.compaction())
                        .is_some_and(|(draft, saved)| draft.is_dirty(saved))
            } else {
                self.providers.agents[agent]["draft"].is_object()
                    || self.agents.sources.0.contains_key(agent)
                    || self.agents.windows.get(agent).is_some_and(|edit| {
                        let slots = &self.providers.agents[agent];
                        let active = if slots["draft"].is_object() {
                            "draft"
                        } else {
                            "default"
                        };
                        edit.tokens(cx)
                            .is_none_or(|n| slots[active]["contextWindow"] != n)
                    })
            };
            let label = if dirty {
                format!("{name}  •")
            } else {
                name.into()
            };
            row = row.child(self.agent_button(
                format!("agent-tab-{agent}"),
                label,
                i == self.agents.tab,
                move |this, _| {
                    this.agents.tab = i;
                    this.agents.picker = None;
                    this.agents.open = None;
                },
                cx,
            ));
        }
        row
    }

    pub(super) fn agent_models(
        &mut self,
        bar: &mut Option<Div>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.locale;
        let colors = self.skin.palette.workspace;
        let (agent, name, protocol) = TABS[self.agents.tab];
        let slots = self.providers.agents[agent].clone();
        let dirty = slots["draft"].is_object();
        let current = &slots[if dirty { "draft" } else { "default" }];
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .mt(px(14.))
            .text_size(px(12.))
            .text_color(rgba(colors.text));
        let scope=match agent{
            "claude-code"=>locale.text("Anthropic 官方账号沿用本机登录。底栏切换会更改本机默认账号。","Anthropic uses the device login. Switching in the footer changes the device default."),
            "antigravity"=>locale.text("Google 官方订阅由 Antigravity 管理。原启动配置也可能使用网关，不能据此确认订阅。","Antigravity manages Google subscriptions. Native settings may also use a gateway."),
            "codex"=>locale.text("ChatGPT 登录由 Codex 管理。原启动配置也可能指定其他供应商。","Codex manages ChatGPT login. Its launch settings may specify another provider."),
            _=>locale.text("DSH 沿用本机启动配置和插件。此处不切换本机配置文件。","DSH uses its local profile and plugins. This page does not change the local profile."),
        };
        body = body
            .child(
                div()
                    .text_color(rgba(colors.muted))
                    .whitespace_normal()
                    .child(scope),
            )
            .child(div().font_weight(FontWeight::SEMIBOLD).child(format!(
                "{} · {}",
                locale.text("新会话默认", "New session default"),
                saved_source(agent, &slots, &self.providers.shared, locale)
            )));
        let source_choice = self.agents.sources.selected(agent, current);
        if source_choice == source_of(current) {
            self.agents.sources.0.remove(agent);
        }
        let staged = self.agents.sources.0.contains_key(agent);
        let reset = staged && source_choice.is_null();
        let mut sources = vec![(native_source(agent, locale).to_owned(), Value::Null)];
        let mut model_choices = vec![];
        let mut capacity = None;
        for row in self.providers.shared.clone() {
            let source = row["cli"].as_str().unwrap_or_default();
            let id = row["id"].as_str().unwrap_or_default();
            let key = format!("{agent}/{source}/{id}");
            let provider = row["name"].as_str().unwrap_or(id);
            let refs = self.agent_references(source, id);
            let usage = if refs.is_empty() {
                String::new()
            } else {
                format!(" · {} {}", locale.text("引用", "Used by"), refs.join(" / "))
            };
            let open = self.agents.open.as_ref() == Some(&key);
            let toggle = key.clone();
            let heading = group()
                .justify_between()
                .child(format!("{provider}{usage}"))
                .child(self.agent_button(
                    format!("catalog-{key}"),
                    format!("{} · {protocol}", locale.text("编辑型号", "Edit models")),
                    open,
                    move |this, _| {
                        this.agents.open = (!open).then(|| toggle.clone());
                    },
                    cx,
                ));
            body = body.child(heading);
            let models = row["agentCatalogs"][agent]["models"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if self
                .agents
                .submitted
                .as_ref()
                .is_some_and(|(k, _)| k == &key)
                && !self.providers.saving()
            {
                if let Some((_, expected)) = self.agents.submitted.take()
                    && expected == models
                {
                    self.agents.editing.remove(&key);
                    self.agents.catalogs.remove(&key);
                }
            }
            if open {
                let (model, window) = self
                    .agents
                    .catalogs
                    .entry(key.clone())
                    .or_insert_with(|| {
                        (
                            input_entity("", locale.text("模型 ID", "Model ID"), cx),
                            input_entity("", locale.text("最大窗口（tokens）", "Max tokens"), cx),
                        )
                    })
                    .clone();
                let mut editor = group()
                    .child(field_box(model.clone(), colors.line))
                    .child(field_box(window.clone(), colors.line));
                let input = json!({"cli":source,"id":id,"agentCatalogs":{agent:{"protocol":protocol,"models":models}}});
                let add = input.clone();
                let original = self.agents.editing.get(&key).cloned();
                let edit_key = key.clone();
                if original.is_some() {
                    let cancel = key.clone();
                    editor = editor.child(self.agent_button(
                        format!("cancel-edit-{key}"),
                        locale.text("取消编辑", "Cancel edit").into(),
                        false,
                        move |this, _| {
                            this.agents.editing.remove(&cancel);
                            this.agents.catalogs.remove(&cancel);
                        },
                        cx,
                    ));
                }
                editor = editor.child(
                    self.agent_button(
                        format!("add-{key}"),
                        if original.is_some() {
                            locale.text("保存型号修改", "Save model changes")
                        } else {
                            locale.text("确认协议并添加型号", "Confirm protocol and add model")
                        }
                        .into(),
                        false,
                        move |this, cx| {
                            let model = model.read(cx).text.trim().to_owned();
                            let limit = window
                                .read(cx)
                                .text
                                .trim()
                                .parse::<u64>()
                                .ok()
                                .filter(|v| *v > 0);
                            let Some(limit) = limit.filter(|_| !model.is_empty()) else {
                                this.agents.error = Some(locale.text(
                                    "填写模型 ID 和有效窗口。",
                                    "Enter a model ID and a positive token limit.",
                                ));
                                return;
                            };
                            let mut patch = add.clone();
                            let list = patch["agentCatalogs"][agent]["models"]
                                .as_array_mut()
                                .unwrap();
                            if !catalog_change(
                                list,
                                original.as_ref(),
                                json!({"id":model,"contextWindow":limit}),
                            ) {
                                this.agents.error = Some(locale.text(
                                    "型号已存在或原记录已变更，请重新选择编辑。",
                                    "Duplicate or changed model. Select the row again.",
                                ));
                                return;
                            }
                            this.agents.submitted = Some((edit_key.clone(), list.clone()));
                            this.providers.edit_catalog(locale, patch);
                        },
                        cx,
                    ),
                );
                body = body.child(editor);
                for (i, item) in models.iter().enumerate() {
                    let edit = key.clone();
                    let row = item.clone();
                    let mut remove = input.clone();
                    remove["agentCatalogs"][agent]["models"]
                        .as_array_mut()
                        .unwrap()
                        .remove(i);
                    body = body.child(
                        group()
                            .child(format!(
                                "{} · {} tokens",
                                item["id"].as_str().unwrap_or_default(),
                                item["contextWindow"]
                            ))
                            .child(self.agent_button(
                                format!("edit-{key}-{i}"),
                                locale.text("编辑", "Edit").into(),
                                false,
                                move |this, cx| {
                                    let model = input_entity(
                                        row["id"].as_str().unwrap_or_default(),
                                        "ID",
                                        cx,
                                    );
                                    let limit = input_entity(
                                        row["contextWindow"].to_string(),
                                        "tokens",
                                        cx,
                                    );
                                    this.agents.catalogs.insert(edit.clone(), (model, limit));
                                    this.agents.editing.insert(edit.clone(), row.clone());
                                },
                                cx,
                            ))
                            .child(self.agent_button(
                                format!("remove-{key}-{i}"),
                                locale.text("移除型号", "Remove model").into(),
                                false,
                                move |this, _| this.providers.edit_catalog(locale, remove.clone()),
                                cx,
                            )),
                    );
                }
            }
            if self.agents.tab == 0 || models.is_empty() {
                continue;
            }
            let channel = json!({"source":source,"providerId":id});
            sources.push((
                format!(
                    "{provider} · {}",
                    row["endpoint"].as_str().unwrap_or_default()
                ),
                channel.clone(),
            ));
            if channel != source_choice {
                continue;
            }
            for item in &models {
                let target = json!({"source":source,"providerId":id,"model":item["id"]});
                if current["target"] == target {
                    capacity = item["contextWindow"].as_u64();
                }
                model_choices.push((item["id"].as_str().unwrap_or_default().to_owned(), target));
            }
        }
        if let Some(error) = self.agents.error {
            body = body.child(
                div()
                    .text_color(rgba(EditorColors::new(&self.skin).error_text))
                    .child(error),
            );
        }
        if self.agents.tab == 0 {
            return body;
        }
        let levels = |model: &Value| {
            let mut values = vec![(locale.text("跟随原生", "Native").to_owned(), Value::Null)];
            values.extend(
                matou_native_core::provider_config::antigravity_efforts(
                    model.as_str().unwrap_or_default(),
                )
                .iter()
                .map(|level| (level.to_string(), json!(level))),
            );
            values
        };
        body = body
            .child(
                div()
                    .mt(px(8.))
                    .font_weight(FontWeight(650.))
                    .child(locale.text("模型分配", "Model allocation")),
            )
            .child(
                group()
                    .child(self.agent_picker(
                        Field::Source,
                        locale.text("供应商 / 账号", "Provider / account"),
                        sources,
                        source_choice.clone(),
                        window,
                        cx,
                    ))
                    .when(!source_choice.is_null(), |row| {
                        row.child(self.agent_picker(
                            Field::Model,
                            locale.text("主模型", "Main model"),
                            model_choices,
                            current["target"].clone(),
                            window,
                            cx,
                        ))
                    })
                    .when(agent == "antigravity" && capacity.is_some(), |row| {
                        row.child(self.agent_picker(Field::Effort,locale.text("推理强度","Reasoning"),
                            levels(&current["target"]["model"]),current["effort"].clone(),window,cx))
                        .when(cfg!(target_os="macos"),|row|row.child(self.agent_picker(Field::Window,locale.text("上下文窗口","Context window"),
                            window_options(agent,capacity.unwrap(),None,locale),current["contextWindow"].clone(),window,cx)))
                    })
                    .when(agent=="antigravity" && source_choice.is_null(), |row| row.child(div().flex_1().debug_selector(||"agy-managed-window".into()).child(
                        locale.text("官方订阅窗口由 Google 管理。指定压缩需先核实官方登录、原会话和容量。","Google manages subscription windows. Compaction requires verified login, history and capacity.")))),
            );
        let mut pending = current.clone();
        let mut valid_window = true;
        if staged && !reset {
            body = body.child(locale.text(
                "请选择该来源的主模型，再保存分配。",
                "Choose a model from this source before saving.",
            ));
        } else if current.is_null() || reset || (agent == "antigravity" && source_choice.is_null())
        {
            body=body.child(locale.text("沿用原启动配置。添加第三方型号前请确认该端协议和窗口。","Using existing launch settings. Confirm protocol and capacity before adding models."));
        } else if capacity.is_none() {
            body = body.child(locale.text(
                "已选型号不可用，请重新选择。",
                "Selected model unavailable. Choose another model.",
            ));
        } else if agent != "antigravity" {
            let levels: &[&str] = if agent == "codex" {
                &["", "none", "minimal", "low", "medium", "high", "xhigh"]
            } else {
                &["", "low", "medium", "high"]
            };
            let options = levels
                .iter()
                .map(|level| {
                    if level.is_empty() {
                        (locale.text("跟随原生", "Native").to_owned(), Value::Null)
                    } else {
                        (level.to_string(), json!(level))
                    }
                })
                .collect();
            let effort = self.agent_picker(
                Field::Effort,
                locale.text("推理强度", "Reasoning"),
                options,
                current["effort"].clone(),
                window,
                cx,
            );
            let limit = capacity.unwrap();
            let saved = current["contextWindow"].as_u64();
            let selected = if self.agents.windows.contains_key(agent) {
                json!("custom")
            } else {
                json!(saved)
            };
            let picker = self.agent_picker(
                Field::Window,
                locale.text("上下文窗口", "Context window"),
                window_options(agent, limit, saved, locale),
                selected,
                window,
                cx,
            );
            body = body.child(group().items_end().child(effort).child(picker));
            if let Some(edit) = self.agents.windows.get(agent) {
                body = body.child(
                    group()
                        .child(locale.text("自定义窗口（tokens）", "Custom window (tokens)"))
                        .child(
                            field_box(edit.input.clone(), colors.line)
                                .debug_selector(|| "agent-window-input".into()),
                        )
                        .child(format!("≤ {}", format_tokens(limit))),
                );
                if let Some(tokens) = edit.tokens(cx).filter(|n| *n <= limit) {
                    pending["contextWindow"] = json!(tokens);
                } else {
                    valid_window = false;
                    body = body.child(
                        div()
                            .debug_selector(|| "agent-window-invalid".into())
                            .text_color(rgba(EditorColors::new(&self.skin).error_text))
                            .child(locale.text(
                                "窗口必须为正数且不超过型号上限。",
                                "Enter a positive window within model capacity.",
                            )),
                    );
                }
            }
        }
        if agent == "antigravity"
            && (capacity.is_some() || source_choice.is_null())
            && cfg!(target_os = "macos")
        {
            let summary = &current["compaction"];
            let mut sources = vec![(
                locale.text("跟随当前", "Follow current").to_string(),
                Value::Null,
            )];
            let mut models = Vec::new();
            let mut selected = Value::Null;
            for row in &self.providers.shared {
                let Some(items) = row["agentCatalogs"][agent]["models"]
                    .as_array()
                    .filter(|x| !x.is_empty())
                else {
                    continue;
                };
                let target =
                    |m: &Value| json!({"source":row["cli"],"providerId":row["id"],"model":m["id"]});
                sources.push((
                    row["name"].as_str().unwrap_or("—").into(),
                    target(&items[0]),
                ));
                if row["cli"] == summary["source"] && row["id"] == summary["providerId"] {
                    selected = target(&items[0]);
                    models.extend(
                        items
                            .iter()
                            .map(|m| (m["id"].as_str().unwrap_or("—").to_owned(), target(m))),
                    );
                }
            }
            body = body.child(div().mt(px(8.)).font_weight(FontWeight::SEMIBOLD)
                .child(locale.text("对话压缩","Compaction")))
                .child(locale.text("仅手动压缩使用指定模型，自动压缩仍用当前模型。","Only manual compaction uses this model. Automatic compaction uses the current model."))
                .child(group().child(self.agent_picker(Field::SummarySource,locale.text("压缩供应商","Summary provider"),sources,selected,window,cx))
                .when(summary.is_object(), |row| row
                    .child(self.agent_picker(Field::Summary,locale.text("压缩模型","Summary model"),models,summary.clone(),window,cx))
                    .child(self.agent_picker(Field::SummaryEffort,locale.text("推理强度","Reasoning"),levels(&summary["model"]),current["compactionEffort"].clone(),window,cx))));
        } else if agent == "dsh" && capacity.is_some() {
            body = body.child(self.dsh_summary_choices(current, window, cx));
        } else {
            body = body.child(
                div()
                    .text_color(rgba(colors.muted))
                    .child(if agent == "dsh" {
                        locale.text(
                            "选择已接入的主模型后，可检查独立压缩支持。",
                            "Choose a managed main model to check separate compaction support.",
                        )
                    } else {
                        locale.text(
                            "对话压缩跟随原生，暂不支持指定压缩模型。",
                            "Native compaction. A separate compaction model is unavailable.",
                        )
                    }),
            );
        }
        let changed = dirty || staged || !valid_window || pending != *current;
        let status = if self.providers.saving() {
            locale.text("正在保存…", "Saving…")
        } else if changed {
            locale.text("未保存", "Unsaved")
        } else {
            locale.text("已保存", "Saved")
        };
        let mut actions = group().child(div().flex_1().child(format!(
            "{name} · {status} · {}",
            locale.text("仅新会话生效", "New sessions only")
        )));
        let discard = locale.text("放弃修改", "Discard");
        let save = locale.text("保存分配", "Save allocation");
        let disabled = |label: &'static str| {
            div()
                .px(px(10.))
                .py(px(6.))
                .border_1()
                .rounded(px(6.))
                .border_color(rgba(colors.line))
                .opacity(0.55)
                .text_color(rgba(colors.muted))
                .child(label)
        };
        actions = if changed {
            actions.child(self.agent_button(
                format!("discard-{agent}"),
                discard.into(),
                false,
                move |this, _| {
                    this.agents.sources.0.remove(agent);
                    this.agents.windows.remove(agent);
                    if dirty {
                        this.providers.edit_choice(locale, agent, true, Value::Null);
                    }
                },
                cx,
            ))
        } else {
            actions.child(disabled(discard))
        };
        actions = if reset
            || (changed
                && valid_window
                && (capacity.is_some() || (agent == "antigravity" && source_choice.is_null())))
        {
            let choice = if reset && agent == "antigravity" && pending["compaction"].is_object() {
                native_summary(&pending)
            } else if reset {
                Value::Null
            } else {
                pending
            };
            actions.child(self.agent_button(
                format!("save-{agent}"),
                save.into(),
                true,
                move |this, _| {
                    if reset {
                        this.agents.windows.remove(agent);
                    }
                    this.providers
                        .edit_choice(locale, agent, false, choice.clone());
                },
                cx,
            ))
        } else {
            actions.child(disabled(save))
        };
        *bar = Some(actions);
        body
    }

    fn dsh_summary_choices(
        &mut self,
        current: &Value,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.locale;
        let mut native = current.clone();
        native["compaction"] = Value::Null;
        let mut controls = group().child(locale.text("对话压缩", "Compaction"));
        controls = controls.child(self.agent_button(
            "dsh-summary-native".into(),
            locale.text("跟随原生", "Native").into(),
            current["compaction"].is_null(),
            move |this, _| {
                this.providers
                    .edit_choice(locale, "dsh", true, native.clone());
            },
            cx,
        ));
        let mut body = div().flex().flex_col().gap(px(7.));
        if self.providers.dsh_checked.as_ref() != Some(current) {
            let choice = current.clone();
            let summary = &choice["compaction"];
            if summary.is_object() {
                let name = self
                    .providers
                    .shared
                    .iter()
                    .find(|row| {
                        row["cli"] == summary["source"] && row["id"] == summary["providerId"]
                    })
                    .and_then(|row| row["name"].as_str())
                    .unwrap_or("—");
                controls = controls.child(format!(
                    "{} · {}",
                    name,
                    summary["model"].as_str().unwrap_or("—")
                ));
            }
            return body.child(
                controls.child(
                    self.agent_button(
                        "check-dsh-summary".into(),
                        locale
                            .text("检查并选择压缩模型", "Check and choose compaction model")
                            .into(),
                        false,
                        move |this, _| this.providers.check_dsh(locale, choice.clone()),
                        cx,
                    ),
                ),
            );
        }
        body=body.child(div().text_color(rgba(self.skin.palette.workspace.muted)).child(locale.text(
            "保存后，自动或手动压缩可能把已发送的历史、工具记录和附件交给所选供应商，并产生费用。未发送的草稿不会发出。",
            "After saving, automatic or manual compaction may send history, tool records and attachments to the selected provider and incur charges. Unsent drafts stay local.")));
        let mut choices = vec![(locale.text("跟随原生", "Native").to_owned(), Value::Null)];
        for row in &self.providers.shared {
            for model in row["agentCatalogs"]["dsh"]["models"]
                .as_array()
                .into_iter()
                .flatten()
            {
                choices.push((
                    format!(
                        "{} · {} · {}",
                        row["name"].as_str().unwrap_or_default(),
                        model["id"].as_str().unwrap_or_default(),
                        row["endpoint"].as_str().unwrap_or_default()
                    ),
                    json!({"source":row["cli"],"providerId":row["id"],"model":model["id"]}),
                ));
            }
        }
        body.child(self.agent_picker(
            Field::Summary,
            locale.text("对话压缩模型", "Compaction model"),
            choices,
            current["compaction"].clone(),
            window,
            cx,
        ))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Source,
    Model,
    Effort,
    Summary,
    Window,
    SummarySource,
    SummaryEffort,
}

#[derive(Default)]
struct SourceDrafts(std::collections::HashMap<&'static str, Value>);

impl SourceDrafts {
    fn select(&mut self, agent: &'static str, value: Value, current: &Value) {
        if source_of(current) == value {
            self.0.remove(agent);
        } else {
            self.0.insert(agent, value);
        }
    }
    fn selected(&self, agent: &str, current: &Value) -> Value {
        self.0
            .get(agent)
            .cloned()
            .unwrap_or_else(|| source_of(current))
    }
}

fn native_summary(current: &Value) -> Value {
    json!({"target":{"source":"agy-native","providerId":"","model":""},"compaction":current["compaction"],"compactionEffort":current["compactionEffort"]})
}

fn source_of(choice: &Value) -> Value {
    let target = &choice["target"];
    if target.is_object() && target["source"] != "agy-native" {
        json!({"source":target["source"],"providerId":target["providerId"]})
    } else {
        Value::Null
    }
}

impl SettingsShell {
    pub(super) fn close_agent_picker(&mut self, cx: &mut Context<Self>) -> bool {
        if self.agents.picker.take().is_none() {
            return false;
        }
        cx.notify();
        true
    }

    fn choose_agent_option(&mut self, field: Field, value: Value, cx: &mut Context<Self>) {
        self.close_agent_picker(cx);
        if self.busy() || self.providers.loading() {
            return;
        }
        let agent = TABS[self.agents.tab].0;
        let slots = &self.providers.agents[agent];
        let current = &slots[if slots["draft"].is_object() {
            "draft"
        } else {
            "default"
        }];
        self.agents.error = None;
        if field == Field::Window {
            if value == "custom" {
                self.agents.windows.entry(agent).or_insert_with(|| {
                    let input = input_entity(
                        current["contextWindow"]
                            .as_u64()
                            .map(|n| n.to_string())
                            .unwrap_or_default(),
                        "tokens",
                        cx,
                    );
                    let changes =
                        cx.subscribe(&input, |_, _, _: &RenameInputEvent, cx| cx.notify());
                    WindowEdit {
                        input,
                        _changes: changes,
                    }
                });
                return;
            }
            self.agents.windows.remove(agent);
        }
        let mut draft = if agent == "antigravity"
            && self.agents.sources.selected(agent, current).is_null()
            && matches!(
                field,
                Field::Summary | Field::SummarySource | Field::SummaryEffort
            ) {
            native_summary(current)
        } else {
            current.clone()
        };
        if agent == "antigravity" {
            if field == Field::Model && value != current["target"] {
                draft["contextWindow"] = Value::Null;
            }
            if matches!(field, Field::Summary | Field::SummarySource) {
                draft["compactionEffort"] = Value::Null;
            }
        }
        if field == Field::Model
            && let Some(edit) = self.agents.windows.get(agent)
        {
            let Some(n) = edit.tokens(cx) else {
                self.agents.error = Some(self.locale.text(
                    "请先填写有效窗口，或放弃修改。",
                    "Enter a valid window or discard changes first.",
                ));
                return;
            };
            draft["contextWindow"] = json!(n);
        }
        if field == Field::Model
            && let Some(n) = draft["contextWindow"].as_u64()
        {
            let limit = self
                .providers
                .shared
                .iter()
                .find(|row| row["cli"] == value["source"] && row["id"] == value["providerId"])
                .and_then(|row| row["agentCatalogs"][agent]["models"].as_array())
                .and_then(|models| models.iter().find(|m| m["id"] == value["model"]))
                .and_then(|m| m["contextWindow"].as_u64());
            if limit.is_some_and(|limit| n > limit) {
                self.agents.error=Some(self.locale.text("原窗口超过所选型号的上限。请先在原型号下调小窗口，再选择新型号。","The existing window exceeds the new model limit. Reduce it on the original model first."));
                return;
            }
        }
        if field == Field::Source {
            self.agents.sources.select(agent, value, current);
            return;
        }
        let key = match field {
            Field::Window => "contextWindow",
            Field::Model => "target",
            Field::Effort => "effort",
            Field::Summary | Field::SummarySource => "compaction",
            Field::SummaryEffort => "compactionEffort",
            Field::Source => unreachable!(),
        };
        if draft[key] == value {
            return;
        }
        if agent == "antigravity"
            && field == Field::Model
            && matou_native_core::provider_config::antigravity_efforts(
                value["model"].as_str().unwrap_or_default(),
            )
            .is_empty()
        {
            draft["effort"] = Value::Null;
        }
        draft[key] = value;
        self.providers.edit_choice(self.locale, agent, true, draft);
    }

    fn agent_picker(
        &mut self,
        field: Field,
        title: &'static str,
        options: Vec<(String, Value)>,
        selected: Value,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = EditorColors::new(&self.skin);
        let index = field as usize;
        let key = format!("agent-select-{}-{index}", self.agents.tab);
        let focus = self
            .agents
            .buttons
            .entry(key.clone())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let current = options.iter().position(|(_, v)| v == &selected);
        let active = self
            .agents
            .picker
            .filter(|(f, _)| *f == field)
            .map(|(_, i)| i);
        let label = current
            .map(|i| options[i].0.clone())
            .unwrap_or_else(|| self.locale.text("请选择", "Select").into());
        let bounds = self.agents.bounds.clone();
        let mut trigger = div()
            .debug_selector(|| key.clone())
            .id(SharedString::from(key))
            .relative()
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(32.))
            .px(px(9.))
            .rounded(px(7.))
            .border_1()
            .border_color(rgba(if active.is_some() || focus.is_focused(window) {
                colors.focus
            } else {
                colors.input_line
            }))
            .bg(rgba(colors.input_background))
            .text_color(rgba(colors.label))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(label),
            )
            .child(icon("chevron-down", 12., colors.muted >> 8))
            .child(
                canvas(
                    |_, _, _| (),
                    move |painted, _, _, _| {
                        bounds.borrow_mut()[index] = Some(painted);
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            );
        let mut container = div()
            .min_w(px(140.))
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(title);
        if self.busy() || self.providers.loading() || options.is_empty() {
            return container.child(trigger.opacity(0.6));
        }
        let len = options.len();
        let values = options.iter().map(|(_, v)| v.clone()).collect::<Vec<_>>();
        let mouse_focus = focus.clone();
        let open = move |this: &mut Self, cx: &mut Context<Self>| {
            let i = current.unwrap_or(0);
            this.agents.picker = Some((field, i));
            this.agents.scroll.scroll_to_item(i);
            cx.notify();
        };
        trigger = trigger
            .track_focus(&focus)
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    window.focus(&mouse_focus);
                    open(this, cx);
                    cx.stop_propagation();
                }),
            )
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                let key = event.keystroke.key.as_str();
                if key == "tab" || key == "escape" {
                    this.close_agent_picker(cx);
                    return;
                }
                if !matches!(key, "up" | "down" | "enter" | "space")
                    || event.keystroke.modifiers.modified()
                {
                    return;
                }
                cx.stop_propagation();
                let Some((_, i)) = this.agents.picker.filter(|(f, _)| *f == field) else {
                    open(this, cx);
                    return;
                };
                if key == "enter" || key == "space" {
                    if let Some(v) = values.get(i) {
                        this.choose_agent_option(field, v.clone(), cx);
                    }
                } else {
                    let next = if key == "up" {
                        (i + len - 1) % len
                    } else {
                        (i + 1) % len
                    };
                    this.agents.picker = Some((field, next));
                    this.agents.scroll.scroll_to_item(next);
                    cx.notify();
                }
            }));
        container = container.child(trigger);
        let (Some(active), Some(bounds)) = (active, self.agents.bounds.borrow()[index]) else {
            return container;
        };
        let viewport = window.viewport_size();
        let backdrop = deferred(
            anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("agent-select-backdrop")
                    .w(viewport.width)
                    .h(viewport.height)
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.close_agent_picker(cx);
                            cx.stop_propagation();
                        }),
                    )
                    .on_scroll_wheel(|_, _, cx| cx.stop_propagation()),
            ),
        )
        .with_priority(100);
        let mut menu = div()
            .id("agent-options")
            .w(bounds
                .size
                .width
                .max(px(238.))
                .min(viewport.width - px(16.)))
            .max_h(px(270.).min(viewport.height - px(16.)))
            .p(px(4.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgba(colors.line))
            .bg(rgba(colors.panel))
            .shadow(vec![settings_menu_shadow(&self.skin)])
            .overflow_y_scroll()
            .track_scroll(&self.agents.scroll)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation());
        let accent = self.skin.palette.workspace.accent;
        for (i, (name, value)) in options.into_iter().enumerate() {
            menu = menu.child(
                div()
                    .id(("agent-choice", i))
                    .debug_selector(|| format!("agent-choice-{index}-{i}"))
                    .cursor_pointer()
                    .rounded(px(5.))
                    .p(px(8.))
                    .whitespace_normal()
                    .text_color(rgba(if Some(i) == current {
                        accent
                    } else {
                        colors.label
                    }))
                    .when(i == active, |s| s.bg(rgba(colors.input_background)))
                    .hover(move |s| s.text_color(rgba(accent)))
                    .child(format!(
                        "{}  {name}",
                        if Some(i) == current { "✓" } else { "  " }
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.choose_agent_option(field, value.clone(), cx);
                        cx.stop_propagation();
                    })),
            );
        }
        container.child(backdrop).child(
            deferred(
                anchored()
                    .position(point(bounds.left(), bounds.bottom() + px(4.)))
                    .snap_to_window_with_margin(px(8.))
                    .child(menu),
            )
            .with_priority(101),
        )
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::{Command, RuntimeCommands, SettingsShell, SourceDrafts, Value, json};
    use gpui::{Modifiers, TestAppContext, px, size};
    use matou_native_runtime::protocol::{ProviderSettingsReply, ProviderSettingsResult};
    #[test]
    fn editing_model_keeps_other_rows_and_saved_default_separate_from_draft() {
        let mut models = vec![
            json!({"id":"one","contextWindow":2000}),
            json!({"id":"two","contextWindow":3000}),
        ];
        let original = models[0].clone();
        assert!(!super::catalog_change(
            &mut models,
            Some(&original),
            json!({"id":"two","contextWindow":4000})
        ));
        assert!(super::catalog_change(
            &mut models,
            Some(&original),
            json!({"id":"one","contextWindow":4000})
        ));
        assert!(!super::catalog_change(
            &mut models,
            Some(&original),
            json!({"id":"stale","contextWindow":1})
        ));
        assert_eq!(models[1]["contextWindow"], 3000);
        let rows = [
            json!({"cli":"codex","id":"p","name":"Shared","agentCatalogs":{"codex":{"models":models}}}),
        ];
        let slots = json!({"default":{"target":{"source":"codex","providerId":"p","model":"one"}},"draft":{"target":{"source":"codex","providerId":"p","model":"two"}}});
        assert_eq!(
            super::saved_source("codex", &slots, &rows, super::InterfaceLocale::Chinese),
            "Shared · one"
        );
    }

    #[test]
    fn catalog_row_retries_without_losing_input_and_reopens_from_disk() {
        use matou_native_core::provider_config::{ProviderConfigLocale, ProviderConfigStore};
        let root = std::env::temp_dir().join(format!("agent-row-{}", uuid::Uuid::new_v4()));
        let store = ProviderConfigStore::new(&root, ProviderConfigLocale::En);
        let row=store.upsert(&json!({"cli":"codex","name":"Local","model":"existing","endpoint":"https://fixture.invalid","apiKey":"only-for-test",
            "agentCatalogs":{"codex":{"protocol":"openai-responses","models":[{"id":"one","contextWindow":8000}]},
            "dsh":{"protocol":"openai-completions","models":[{"id":"other","contextWindow":3000}]}}})).unwrap();
        let key = format!("codex/codex/{}", row["id"].as_str().unwrap());
        let mut app = TestAppContext::single();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (view, cx) = app.add_window_view(|window, cx| SettingsShell::new(commands, window, cx));
        let request = drain()
            .into_iter()
            .find_map(|cmd| {
                if let Command::GetProviderSettings { request_id } = cmd {
                    Some(request_id)
                } else {
                    None
                }
            })
            .unwrap();
        cx.simulate_resize(size(px(1200.), px(950.)));
        let reply = |cx: &mut gpui::VisualTestContext, request_id, result| {
            cx.update(|window, app| {
                view.update(app, |s, cx| {
                    s.agents.tab = 2;
                    s.agents.open = Some(key.clone());
                    s.receive(ProviderSettingsReply { request_id, result }, window, cx);
                });
                window.refresh();
                window.draw(app).clear();
            });
        };
        reply(
            cx,
            request,
            ProviderSettingsResult::Snapshot(store.snapshot().unwrap()),
        );
        let click = |cx: &mut gpui::VisualTestContext, id: String| {
            let bounds = cx.debug_bounds(Box::leak(id.into_boxed_str())).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.update(|window, app| {
                window.refresh();
                window.draw(app).clear();
            });
        };
        click(cx, format!("edit-{key}-0"));
        cx.update(|_, app| {
            let (model, limit) = view.read(app).agents.catalogs[&key].clone();
            assert_eq!(model.read(app).text, "one");
            assert_eq!(limit.read(app).text, "8000");
            limit.update(app, |field, cx| field.replace_document("9000", cx));
        });
        drain();
        for first in [true, false] {
            click(cx, format!("add-{key}"));
            let sent = drain();
            let [Command::SaveProvider { request_id, input }] = sent.as_slice() else {
                panic!("expected one catalog edit")
            };
            assert!(!input.to_string().contains("only-for-test"));
            assert_eq!(
                input["agentCatalogs"]["codex"]["models"][0]["contextWindow"],
                9000
            );
            if first {
                reply(
                    cx,
                    *request_id,
                    ProviderSettingsResult::Error("fixture".into()),
                );
                cx.update(|_, app| {
                    assert_eq!(
                        view.read(app).agents.catalogs[&key].1.read(app).text,
                        "9000"
                    )
                });
            } else {
                reply(
                    cx,
                    *request_id,
                    ProviderSettingsResult::Snapshot(store.patch_agent_catalog(input).unwrap()),
                );
            }
        }
        let reopened = ProviderConfigStore::new(&root, ProviderConfigLocale::En)
            .snapshot()
            .unwrap();
        let saved = reopened["providers"]["codex"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == row["id"])
            .unwrap();
        assert_eq!(
            saved["agentCatalogs"]["codex"]["models"][0]["contextWindow"],
            9000
        );
        assert_eq!(saved["agentCatalogs"]["dsh"]["models"][0]["id"], "other");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn selecting_a_source_neither_picks_a_model_nor_changes_other_tabs() {
        let mut drafts = SourceDrafts::default();
        let original = json!({"target":{"source":"codex","providerId":"a","model":"first"}});
        let b = json!({"source":"codex","providerId":"b"});
        drafts.select("codex", b.clone(), &original);
        drafts.select("dsh", Value::Null, &original);
        assert_eq!(drafts.selected("codex", &original), b);
        assert_eq!(drafts.selected("dsh", &original), Value::Null);
        drafts.select(
            "codex",
            json!({"source":"codex","providerId":"a"}),
            &original,
        );
        assert!(!drafts.0.contains_key("codex"));
        assert!(drafts.0.contains_key("dsh"));
    }
    #[test]
    fn managed_neon_offers_only_verified_levels() {
        let mut app = TestAppContext::single();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (view, cx) = app.add_window_view(|window, cx| SettingsShell::new(commands, window, cx));
        let request = drain()
            .into_iter()
            .find_map(|cmd| {
                if let Command::GetProviderSettings { request_id } = cmd {
                    Some(request_id)
                } else {
                    None
                }
            })
            .unwrap();
        use matou_native_core::provider_config::{ProviderConfigLocale, ProviderConfigStore};
        let root = std::env::temp_dir().join(format!("neon-{}", uuid::Uuid::new_v4()));
        let store = ProviderConfigStore::new(&root, ProviderConfigLocale::En);
        let row = store.upsert(&json!({"cli":"codex","name":"Local","model":"existing","endpoint":"https://fixture.invalid","apiKey":"only-for-test",
            "agentCatalogs":{"antigravity":{"protocol":"gemini","models":[{"id":"gemini-4-neon","contextWindow":128000},{"id":"alternate","contextWindow":256000}]}}})).unwrap();
        let initial = serde_json::from_value(
            json!({"target":{"providerId":row["id"],"source":"codex","model":"gemini-4-neon"}}),
        )
        .unwrap();
        let snapshot = store
            .edit_agent_choice("antigravity", false, Some(&initial))
            .unwrap();
        cx.simulate_resize(size(px(1200.), px(950.)));
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                s.receive(
                    ProviderSettingsReply {
                        request_id: request,
                        result: ProviderSettingsResult::Snapshot(snapshot.clone()),
                    },
                    window,
                    cx,
                )
            });
            window.refresh();
            window.draw(app).clear();
        });
        // GPUI animations use std::time::Instant even under TestAppContext.
        std::thread::sleep(std::time::Duration::from_millis(
            super::SETTINGS_ANIMATION_MS + 10,
        ));
        cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear();
        });
        macro_rules! click {
            ($selector:literal) => {{
                let rect = cx.debug_bounds($selector).expect($selector);
                cx.simulate_click(rect.center(), Modifiers::none());
                cx.update(|window, app| {
                    window.refresh();
                    window.draw(app).clear();
                });
            }};
        }
        drain();
        click!("agent-tab-antigravity");
        if cfg!(target_os = "macos") {
            click!("agent-select-1-4");
            assert!(cx.debug_bounds("agent-choice-4-1").is_some());
            assert!(cx.debug_bounds("agent-choice-4-2").is_none());
            macro_rules! receive_draft {
                () => {{
                    let sent = drain();
                    let [
                        Command::SaveAgentChoice {
                            agent,
                            draft: true,
                            choice: Some(choice),
                            request_id,
                        },
                    ] = sent.as_slice()
                    else {
                        panic!("expected draft")
                    };
                    assert_eq!(agent, "antigravity");
                    let snapshot = store.edit_agent_choice(agent, true, Some(choice)).unwrap();
                    cx.update(|window, app| {
                        view.update(app, |s, cx| {
                            s.receive(
                                ProviderSettingsReply {
                                    request_id: *request_id,
                                    result: ProviderSettingsResult::Snapshot(snapshot),
                                },
                                window,
                                cx,
                            )
                        });
                        window.refresh();
                        window.draw(app).clear();
                    });
                }};
            }
            click!("agent-choice-4-1");
            receive_draft!();
            click!("agent-select-1-5");
            click!("agent-choice-5-1");
            receive_draft!();
            click!("agent-select-1-6");
            click!("agent-choice-6-1");
            receive_draft!();
        } else {
            assert!(cx.debug_bounds("agent-select-1-4").is_none());
            assert!(cx.debug_bounds("agent-select-1-5").is_none());
        }
        click!("agent-select-1-2");
        assert!(cx.debug_bounds("agent-choice-2-4").is_none());
        click!("agent-choice-2-2");
        let sent = drain();
        let [
            Command::SaveAgentChoice {
                agent,
                draft: true,
                choice: Some(choice),
                request_id,
            },
        ] = sent.as_slice()
        else {
            panic!("expected a single Neon draft")
        };
        assert_eq!(agent, "antigravity");
        assert_eq!(choice.effort.as_deref(), Some("medium"));
        assert_eq!(choice.target.model, "gemini-4-neon");
        assert_eq!(
            choice.context_window,
            cfg!(target_os = "macos").then_some(128000)
        );
        assert_eq!(
            choice.compaction_effort.as_deref(),
            cfg!(target_os = "macos").then_some("low")
        );
        let snapshot = store.edit_agent_choice(agent, true, Some(choice)).unwrap();
        assert!(
            store
                .agent_default(agent)
                .unwrap()
                .unwrap()
                .effort
                .is_none()
        );
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                s.receive(
                    ProviderSettingsReply {
                        request_id: *request_id,
                        result: ProviderSettingsResult::Snapshot(snapshot),
                    },
                    window,
                    cx,
                )
            });
            window.refresh();
            window.draw(app).clear();
        });
        click!("save-antigravity");
        let sent = drain();
        let [
            Command::SaveAgentChoice {
                agent,
                draft: false,
                choice: Some(saved),
                ..
            },
        ] = sent.as_slice()
        else {
            panic!("expected a single explicit save")
        };
        assert_eq!(saved, choice);
        let snapshot = store.edit_agent_choice(agent, false, Some(saved)).unwrap();
        let Command::SaveAgentChoice { request_id, .. } = &sent[0] else {
            unreachable!()
        };
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                s.receive(
                    ProviderSettingsReply {
                        request_id: *request_id,
                        result: ProviderSettingsResult::Snapshot(snapshot),
                    },
                    window,
                    cx,
                )
            });
            window.refresh();
            window.draw(app).clear();
        });
        click!("agent-select-1-0");
        click!("agent-choice-0-0");
        cx.update(|_, app| {
            assert_eq!(
                view.read(app).agents.sources.0.get("antigravity"),
                Some(&Value::Null)
            )
        });
        assert!(cx.debug_bounds("agy-managed-window").is_some());
        if cfg!(target_os = "macos") {
            assert!(cx.debug_bounds("agent-select-1-5").is_some());
        }
        click!("discard-antigravity");
        cx.update(|_, app| assert!(!view.read(app).agents.sources.0.contains_key("antigravity")));
        assert!(drain().is_empty());
        assert_eq!(
            cx.debug_bounds("agent-select-1-4").is_some(),
            cfg!(target_os = "macos")
        );
        click!("agent-select-1-1");
        click!("agent-choice-1-1");
        let edited = drain();
        let [
            Command::SaveAgentChoice {
                draft: true,
                choice: Some(other),
                request_id: draft_id,
                ..
            },
        ] = edited.as_slice()
        else {
            panic!("expected alternate model draft")
        };
        assert_eq!(other.target.model, "alternate");
        assert_eq!(other.context_window, None);
        assert_eq!(other.compaction, choice.compaction);
        assert_eq!(other.compaction_effort, choice.compaction_effort);
        let reopened = ProviderConfigStore::new(&root, ProviderConfigLocale::En);
        let route = reopened.agent_default("antigravity").unwrap().unwrap();
        assert_eq!(route.effort.as_deref(), Some("medium"));
        assert_eq!(route.target, choice.target);
        assert_eq!(route.context_window, choice.context_window);
        assert_eq!(
            route.compaction.and_then(|r| r.effort),
            choice.compaction_effort
        );
        assert!(reopened.agent_default("codex").unwrap().is_none());
        if cfg!(target_os = "macos") {
            let snapshot = store
                .edit_agent_choice("antigravity", true, Some(other))
                .unwrap();
            cx.update(|window, app| {
                view.update(app, |s, cx| {
                    s.receive(
                        ProviderSettingsReply {
                            request_id: *draft_id,
                            result: ProviderSettingsResult::Snapshot(snapshot),
                        },
                        window,
                        cx,
                    )
                });
                window.refresh();
                window.draw(app).clear();
            });
            click!("agent-select-1-0");
            click!("agent-choice-0-0");
            click!("save-antigravity");
            let saved = drain();
            let [
                Command::SaveAgentChoice {
                    draft: false,
                    choice: Some(native),
                    ..
                },
            ] = saved.as_slice()
            else {
                panic!("expected native default with summary")
            };
            assert_eq!(native.target.source, "agy-native");
            assert_eq!(native.context_window, None);
            assert_eq!(native.compaction, choice.compaction);
            reopened
                .edit_agent_choice("antigravity", false, Some(native))
                .unwrap();
            assert!(store.agent_default("antigravity").unwrap().is_none());
            assert_eq!(
                store.agy_summary(None).unwrap().unwrap().target,
                choice.compaction.clone().unwrap()
            );
            assert!(store.delete("codex", row["id"].as_str().unwrap()).is_err());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tabs_keep_pending_source_and_only_save_the_selected_model() {
        let mut app = TestAppContext::single();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (view, cx) = app.add_window_view(|window, cx| SettingsShell::new(commands, window, cx));
        let request = drain()
            .into_iter()
            .find_map(|cmd| {
                if let Command::GetProviderSettings { request_id } = cmd {
                    Some(request_id)
                } else {
                    None
                }
            })
            .unwrap();
        let mut snapshot = json!({"providers":{"claude-code":[],"codex":[{"cli":"codex","id":"gateway","name":"Local","endpoint":"http://localhost","agentCatalogs":{"codex":{"protocol":"openai-responses","models":[{"id":"first","contextWindow":8192},{"id":"second","contextWindow":16384}]}}}]}});
        cx.simulate_resize(size(px(1200.), px(950.)));
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                s.receive(
                    ProviderSettingsReply {
                        request_id: request,
                        result: ProviderSettingsResult::Snapshot(snapshot.clone()),
                    },
                    window,
                    cx,
                )
            });
            window.refresh();
            window.draw(app).clear();
        });
        // GPUI animations use std::time::Instant even under TestAppContext.
        std::thread::sleep(std::time::Duration::from_millis(
            super::SETTINGS_ANIMATION_MS + 10,
        ));
        cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear();
        });
        macro_rules! click {
            ($selector:literal) => {{
                let rect = cx.debug_bounds($selector).expect($selector);
                cx.simulate_click(rect.center(), Modifiers::none());
                cx.update(|window, app| {
                    window.refresh();
                    window.draw(app).clear();
                });
            }};
        }
        drain();
        click!("agent-tab-codex");
        let bar = cx.debug_bounds("agent-actions").unwrap();
        assert!(bar.bottom() <= px(950.) && bar.top() > px(820.), "{bar:?}");
        click!("agent-select-2-0");
        click!("agent-choice-0-1");
        click!("agent-tab-dsh");
        cx.update(|window, app| {
            assert_eq!(view.read(app).agents.tab, 3);
            assert_eq!(
                view.read(app).agent_references("codex", "gateway"),
                vec!["Codex"]
            );
            view.update(app, |s, cx| {
                s.set_skin(super::resolve_builtin_skin(super::AppTheme::Dark, 1), cx)
            });
            window.refresh();
            window.draw(app).clear();
        });
        click!("agent-tab-antigravity");
        cx.update(|_, app| assert_eq!(view.read(app).agents.tab, 1));
        click!("agent-tab-claude-code");
        cx.update(|_, app| assert_eq!(view.read(app).agents.tab, 0));
        click!("agent-tab-codex");
        cx.update(|_, app| {
            assert_eq!(
                view.read(app).agents.sources.0["codex"]["providerId"],
                "gateway"
            )
        });
        assert!(drain().is_empty());
        click!("agent-select-2-1");
        click!("agent-choice-1-1");
        let sent = drain();
        let [
            Command::SaveAgentChoice {
                request_id,
                agent,
                draft: true,
                choice: Some(choice),
            },
        ] = sent.as_slice()
        else {
            panic!("expected only a draft")
        };
        assert_eq!(agent, "codex");
        assert_eq!(choice.target.model, "second");
        snapshot["agentSettings"]["codex"]["draft"] = json!(choice);
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                s.receive(
                    ProviderSettingsReply {
                        request_id: *request_id,
                        result: ProviderSettingsResult::Snapshot(snapshot.clone()),
                    },
                    window,
                    cx,
                )
            });
            window.refresh();
            window.draw(app).clear();
        });
        assert_eq!(cx.debug_bounds("agent-actions").unwrap(), bar);
        click!("save-codex");
        let sent = drain();
        let [
            Command::SaveAgentChoice {
                agent,
                draft: false,
                choice: Some(saved),
                request_id,
            },
        ] = sent.as_slice()
        else {
            panic!("expected explicit save")
        };
        assert_eq!(agent, "codex");
        assert_eq!(saved, choice);
        snapshot["agentSettings"]["codex"] = json!({"default":saved});
        cx.update(|window, app| {
            view.update(app, |s, cx| {
                s.receive(
                    ProviderSettingsReply {
                        request_id: *request_id,
                        result: ProviderSettingsResult::Snapshot(snapshot),
                    },
                    window,
                    cx,
                )
            });
            window.refresh();
            window.draw(app).clear();
        });
        click!("agent-select-2-4");
        click!("agent-choice-4-2");
        let edit_window = |text: &str, cx: &mut gpui::VisualTestContext| {
            cx.update(|window, app| {
                let input = view.read(app).agents.windows["codex"].input.clone();
                input.update(app, |input, cx| input.replace_document(text, cx));
                window.refresh();
                window.draw(app).clear();
            });
        };
        edit_window("16385", cx);
        assert!(cx.debug_bounds("agent-window-invalid").is_some());
        assert!(drain().is_empty());
        edit_window("12000", cx);
        click!("agent-tab-dsh");
        click!("agent-tab-codex");
        assert!(drain().is_empty());
        click!("save-codex");
        let sent = drain();
        let [
            Command::SaveAgentChoice {
                agent,
                draft: false,
                choice: Some(window),
                ..
            },
        ] = sent.as_slice()
        else {
            panic!("expected a single window save")
        };
        assert_eq!(agent, "codex");
        assert_eq!(window.context_window, Some(12000));
        assert_eq!(window.target, saved.target);
    }

    #[test]
    fn window_presets_respect_model_limit_and_keep_an_existing_custom_value() {
        for cap in [1_000_000, 1_048_576] {
            let options =
                super::window_options("antigravity", cap, None, super::InterfaceLocale::Chinese);
            assert_eq!(options.last().unwrap(), &("1M".into(), json!(1_000_000)));
        }
        let choices = super::window_options(
            "codex",
            200_000,
            Some(96_000),
            super::InterfaceLocale::Chinese,
        );
        let values = choices.into_iter().map(|(_, v)| v).collect::<Vec<_>>();
        assert_eq!(
            json!(values),
            json!([null, 128000, 200000, 96000, "custom"])
        );
    }
}
