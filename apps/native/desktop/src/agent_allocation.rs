use super::*;

pub(super) fn native_target(agent: &str) -> Value {
    let source = match agent {
        "antigravity" => "agy-native",
        "codex" => "codex-native",
        _ => "dsh-native",
    };
    json!({"source":source,"providerId":"","model":""})
}

// Older snapshots have only the projected choice. Keep auxiliary routes outside the rows.
pub(super) fn allocation_for(agent: &str, slots: &Value) -> Value {
    for (key, legacy) in [("allocationDraft", "draft"), ("allocation", "default")] {
        let plan = &slots[key];
        if plan["rows"].as_array().is_some_and(|v| !v.is_empty()) {
            return plan.clone();
        }
        let choice = &slots[legacy];
        if choice["target"].is_object() {
            let mut row = json!({"target":choice["target"]});
            for field in ["effort", "contextWindow"] {
                if !choice[field].is_null() {
                    row[field] = choice[field].clone();
                }
            }
            let mut a = json!({"rows":[row],"defaultIndex":0});
            for field in AUX {
                if !choice[field].is_null() {
                    a[field] = choice[field].clone();
                }
            }
            return a;
        }
    }
    json!({"rows":[{"target":native_target(agent)}],"defaultIndex":0})
}
const AUX: [&str; 4] = [
    "compaction",
    "compactionEffort",
    "webSearch",
    "webSearchEffort",
];
pub(super) fn projected(plan: &Value) -> Value {
    let mut choice = plan["rows"][default_row(plan)].clone();
    for k in ["compaction", "compactionEffort"] {
        if !plan[k].is_null() {
            choice[k] = plan[k].clone();
        }
    }
    choice
}
pub(super) fn default_row(plan: &Value) -> usize {
    plan["defaultIndex"].as_u64().unwrap_or(0) as usize
}
pub(super) fn append_target(a: &mut Value, target: Value) -> bool {
    let rows = a["rows"].as_array_mut().unwrap();
    if rows.iter().any(|r| r["target"] == target) {
        return false;
    }
    rows.push(json!({"target":target}));
    true
}
pub(super) fn remove_row(a: &mut Value, index: usize) {
    let d = default_row(a);
    let rows = a["rows"].as_array_mut().unwrap();
    if rows.len() <= 1 || index >= rows.len() {
        return;
    }
    rows.remove(index);
    a["defaultIndex"] = json!(if index == d {
        0
    } else if index < d {
        d - 1
    } else {
        d
    });
}
pub(super) fn references(plan: &Value, source: &str, id: &str) -> bool {
    let used = |target: &Value| target["source"] == source && target["providerId"] == id;
    ["target", "compaction", "webSearch"]
        .iter()
        .any(|k| used(&plan[k]))
        || plan["rows"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| used(&r["target"])))
}
pub(super) fn row_key(agent: &str, index: usize) -> String {
    if index == 0 {
        agent.into()
    } else {
        format!("{agent}/{index}")
    }
}
pub(super) fn belongs(key: &str, agent: &str) -> bool {
    key.split('/').next() == Some(agent)
}

impl SettingsShell {
    pub(super) fn search_row_for_agent(
        &mut self,
        agent: &str,
        plan: &Value,
        enabled: bool,
        levels: &impl Fn(&Value) -> Vec<(String, Value)>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let l = self.locale;
        let selected = &plan["webSearch"];
        let follow = l.text("沿用原生搜索", "Native search");
        let empty = l.text("未指定", "Unassigned");
        let mut sources = vec![(follow.to_owned(), Value::Null)];
        let mut models = vec![];
        let mut source = Value::Null;
        let mut messages_search = false;
        let mut dedicated = None;
        let primary_sources = main_sources(agent, &self.providers);
        for p in primary_sources.iter() {
            let is_sub = matches!(
                p["cli"].as_str(),
                Some(CODEX_SUBSCRIPTION | ANTIGRAVITY_SUBSCRIPTION)
            );
            let cat = if is_sub {
                None
            } else {
                let Some(cat) = matou_native_core::provider_config::search_catalog(p, agent) else {
                    continue;
                };
                Some(cat)
            };
            let items = if let Some(cat) = &cat {
                cat["models"].as_array()
            } else {
                p["agentCatalogs"][agent]["models"].as_array()
            };
            let Some(items) = items.filter(|ms| !ms.is_empty()) else {
                continue;
            };
            let target =
                |m: &Value| json!({"source":p["cli"],"providerId":p["id"],"model":m["id"]});
            let title = channel_name(p, &primary_sources);
            let label = if is_sub {
                format!("{title} · {}", route_badge(p, agent, l))
            } else {
                title
            };
            sources.push((label, target(&items[0])));
            if selected["source"] == p["cli"] && selected["providerId"] == p["id"] {
                dedicated = cat.as_ref().and_then(|c| {
                    c["endpoint"]
                        .as_str()
                        .and_then(matou_native_core::provider_config::SearchService::at)
                });
                messages_search = cat.as_ref().is_some_and(|c| {
                    c["endpoint"] == matou_native_core::provider_config::DEEPSEEK_SEARCH
                });
                source = target(&items[0]);
                models.extend(
                    items
                        .iter()
                        .map(|m| (m["id"].as_str().unwrap_or_default().to_owned(), target(m))),
                );
            }
        }
        let st = l.text("供应商 / 账号", "Provider / account");
        let mt = l.text("搜索模型", "Search model");
        let et = l.text("推理强度", "Reasoning");
        let available = sources.len() > 1;
        let src = if selected.is_object() || enabled && available {
            self.agent_picker(Field::SearchSource, st, sources, source, window, cx)
        } else {
            self.inactive_field(st, follow)
        };
        let selected_available = models.iter().any(|(_, value)| value == selected);
        let model = if dedicated.is_some() && selected_available {
            self.inactive_field(mt,l.text("无需选择模型","No model required"))
        } else if !models.is_empty() {
            self.agent_picker(Field::SearchModel, mt, models, selected.clone(), window, cx)
        } else {
            self.inactive_field(mt, selected["model"].as_str().unwrap_or(empty))
        };
        let opts = levels(selected);
        let effort = if agent == "dsh" || messages_search || dedicated.is_some() {
            self.inactive_field(et, l.text("不支持调整", "Not adjustable"))
        } else if selected.is_object() && opts.len() > 1 {
            self.agent_picker(
                Field::SearchEffort,
                et,
                opts,
                plan["webSearchEffort"].clone(),
                window,
                cx,
            )
        } else {
            self.inactive_field(
                et,
                if selected.is_object() {
                    l.text("模型默认", "Model default")
                } else {
                    empty
                },
            )
        };
        let hint = if selected.is_object() && !selected_available {
            l.text("当前搜索模型不可用，请重新选择或沿用原生搜索。", "Search model unavailable. Choose another model or native search.")
        } else if dedicated == Some(matou_native_core::provider_config::SearchService::MiniMax) {
            l.text("只发送搜索词。需要 MiniMax 搜索权限，可能产生费用。","Only the query is sent. MiniMax search access required. Charges may apply.")
        } else if dedicated.is_some() {
            l.text("使用供应商的独立搜索服务，只发送搜索词，可能产生费用。","Only the query is sent to this provider’s search service. Charges may apply.")
        } else if messages_search {
            l.text("DeepSeek 搜索使用独立接口，不调整推理强度。搜索内容会发送给 DeepSeek，可能产生费用。","DeepSeek search uses a separate API without adjustable reasoning. Queries go to DeepSeek and may incur charges.")
        } else if selected.is_object() {
            l.text("仅搜索时使用，切换主模型不改变此配置。搜索内容会发送给指定供应商，可能产生费用。","Only for search. The selected provider receives search content and may charge fees.")
        } else if !enabled {
            l.text(
                "本机默认使用原生搜索。选择第三方默认模型后可独立指定。",
                "Choose a managed default to configure independent search.",
            )
        } else if !available {
            l.text("暂未发现支持网页搜索的兼容模型，将沿用原生搜索。可在供应商中点「获取模型」刷新。","No compatible search models found. Using native search. Refresh the provider model list.")
        } else {
            l.text(
                "未指定时沿用原生搜索，搜索型号不必加入底栏。",
                "Search defaults to native and does not require a footer entry.",
            )
        };
        div()
            .debug_selector(|| "agent-search".into())
            .flex()
            .flex_col()
            .gap(px(6.))
            .pt(px(10.))
            .border_t_1()
            .border_color(rgba(self.skin.palette.workspace.line))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(l.text("网页搜索", "Web search")),
                    )
                    .child(src)
                    .child(model)
                    .child(effort),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgba(self.skin.palette.workspace.muted))
                    .child(hint),
            )
    }

    pub(super) fn stage_plan(&mut self, agent: &str, mut plan: Value) {
        let rows = plan["rows"].as_array().unwrap();
        let target = &rows[default_row(&plan)]["target"];
        if target == &native_target(agent)
            && (agent != "codex" && plan["webSearch"].is_object()
                || agent != "antigravity" && plan["compaction"].is_object())
        {
            self.agents.error = Some(self.locale.text(
                "请先改回原生搜索和受支持的压缩方式，再使用本机默认。",
                "Restore native search and supported compaction before using a local default.",
            ));
            return;
        }
        for (i, row) in rows.iter().enumerate() {
            if rows[..i].iter().any(|r| r["target"] == row["target"]) {
                self.agents.error = Some(self.locale.text(
                    "同一供应商下的型号重复，请换一个型号。",
                    "Choose a different model from this provider.",
                ));
                return;
            }
        }
        for k in AUX {
            if plan[k].is_null() {
                plan.as_object_mut().unwrap().remove(k);
            }
        }
        self.providers
            .edit_allocation(self.locale, agent, true, Some(plan));
    }
    pub(super) fn allocation_actions(
        &mut self,
        agent: &'static str,
        plan: &Value,
        i: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let l = self.locale;
        let mut tools = group().justify_between().flex_nowrap().min_h(px(32.));
        let active = i == default_row(plan);
        if active {
            tools = tools.child(
                div()
                    .text_color(rgba(self.skin.palette.workspace.accent))
                    .child(l.text("✓ 默认", "✓ Default")),
            );
        } else {
            tools = tools.child(self.agent_button(
                format!("default-{agent}-{i}"),
                l.text("设为默认", "Set default").into(),
                false,
                move |s, _| {
                    let mut next = allocation_for(agent, &s.providers.agents[agent]);
                    next["defaultIndex"] = json!(i);
                    s.stage_plan(agent, next)
                },
                cx,
            ));
        }
        if plan["rows"].as_array().unwrap().len() > 1 {
            let target = plan["rows"][i]["target"].clone();
            tools = tools.child(self.agent_button(
                format!("remove-{agent}-{i}"),
                l.text("删除", "Remove").into(),
                false,
                move |s, _| {
                    if s.agents
                        .windows
                        .keys()
                        .chain(s.agents.sources.0.keys())
                        .any(|k| belongs(k, agent) && *k != row_key(agent, i))
                    {
                        s.agents.error = Some(l.text(
                            "请先完成其他行的编辑。",
                            "Finish editing the other rows first.",
                        ));
                        return;
                    }
                    s.agents.model_dialog = Some(ModelDialog::Remove(i, target.clone()));
                },
                cx,
            ));
        }
        tools
    }
    pub(crate) fn add_model(&mut self, agent: &str, protocol: &str, prefer: Option<&Value>) {
        let plan = allocation_for(agent, &self.providers.agents[agent]);
        let primary_sources = main_sources(agent, &self.providers);
        let free = free_targets(&plan, &primary_sources, agent, protocol);
        let first = prefer
            .and_then(|p| {
                free.iter().find(|r| {
                    r["target"]["source"] == p["cli"] && r["target"]["providerId"] == p["id"] && r["target"]["model"] == p["model"]
                })
            })
            .or_else(|| free.first());
        if let Some(first) = first {
            self.agents.model_dialog = Some(ModelDialog::Add(first.clone(), false));
        } else {
            self.agents.error = Some(self.locale.text(
                "没有未分配的型号，请先编辑供应商，添加兼容型号。",
                "Edit a provider to add another compatible model first.",
            ));
        }
    }
    pub(crate) fn allocation_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let dialog = self.agents.model_dialog.clone()?;
        let (agent, name, protocol) = TABS[self.agents.tab];
        let l = self.locale;
        let plan = allocation_for(agent, &self.providers.agents[agent]);
        let mut card = self
            .model_card()
            .p(px(20.))
            .gap(px(12.))
            .w(px(460.).min(window.viewport_size().width - px(28.)));
        let remove = matches!(dialog, ModelDialog::Remove(..));
        let mut valid = true;
        match dialog {
            ModelDialog::Remove(_, t) => {
                let model = t["model"]
                    .as_str()
                    .filter(|m| !m.is_empty())
                    .unwrap_or(native_source(agent, l));
                let hint = l.text("不会删除供应商或关闭已有会话。移除默认项后，第一行成为默认。","The connection and existing sessions stay. Removing the default promotes the first row.");
                card = card
                    .child(l.text("从模型分配中移除？", "Remove from allocation?"))
                    .child(format!("{name} · {model}"))
                    .child(hint);
            }
            ModelDialog::Add(r, checked) => {
                let primary_sources = main_sources(agent, &self.providers);
                let free = free_targets(&plan, &primary_sources, agent, protocol);
                let target = &r["target"];
                let mut sources = vec![];
                let mut models = vec![];
                let mut selected = Value::Null;
                let mut limit = None;
                for item in free {
                    let t = &item["target"];
                    let src = source_of(&item);
                    if !sources
                        .iter()
                        .any(|(_, v): &(String, Value)| source_of(v) == src)
                    {
                        let label = primary_sources
                            .iter()
                            .find(|p| p["id"] == t["providerId"] && p["cli"] == t["source"])
                            .map(|p| format!("{} · {}", channel_name(p, &primary_sources), route_badge(p, agent, l)))
                            .unwrap_or_else(|| native_source(agent, l).into());
                        sources.push((label, item.clone()));
                    }
                    if src == source_of(&r) {
                        if selected.is_null() {
                            selected = item.clone();
                        }
                        if target == t {
                            limit = primary_sources
                                .iter()
                                .find(|p| p["id"] == t["providerId"] && p["cli"] == t["source"])
                                .and_then(|p| catalog_models(p, agent, protocol))
                                .and_then(|ms| ms.iter().find(|m| m["id"] == t["model"]))
                                .and_then(|m| m["contextWindow"].as_u64());
                        }
                        models.push((
                            t["model"].as_str().unwrap_or_default().to_owned(),
                            item.clone(),
                        ));
                    }
                }
                let add_efforts = targeted_efforts(agent, target, &primary_sources, l);
                let chosen = models
                    .iter()
                    .find(|(_, v)| v["target"] == *target)
                    .map(|(_, v)| v.clone());
                valid = chosen.is_some();
                card = card
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(14.))
                            .child(l.text("添加模型", "Add model")),
                    )
                    .child(format!(
                        "{name} · {}",
                        l.text(
                            "供应商可以重复选择，添加后请保存分配。",
                            "Providers can repeat. Save the allocation after adding."
                        )
                    ))
                    .child(self.agent_picker(
                        Field::AddSource,
                        l.text("供应商 / 账号", "Provider / account"),
                        sources,
                        selected,
                        window,
                        cx,
                    ));
                let mt = l.text("模型", "Model");
                if let Some(n) = limit {
                    card = card.child(self.agent_picker(
                        Field::AddModel,
                        mt,
                        models,
                        chosen.unwrap(),
                        window,
                        cx,
                    ));
                    let et = l.text("推理强度", "Reasoning");
                    let opts = add_efforts;
                    let effort = if opts.len() > 1 {
                        self.agent_picker(
                            Field::AddEffort,
                            et,
                            opts,
                            r["effort"].clone(),
                            window,
                            cx,
                        )
                    } else {
                        self.inactive_field(et, &opts[0].0)
                    };
                    let wt = l.text("上下文窗口", "Context window");
                    let mut options = window_options(agent, n, None, l);
                    options.retain(|(_, v)| v != "custom");
                    let win = if agent == "antigravity" && !matou_native_core::provider_config::ProviderConfigStore::AGY_MANAGED {
                        self.inactive_field(wt, l.text("暂不支持", "Unavailable"))
                    } else {
                        self.agent_picker(
                            Field::AddWindow,
                            wt,
                            options,
                            r["contextWindow"].clone(),
                            window,
                            cx,
                        )
                    };
                    card = card.child(div().flex().gap(px(12.)).child(effort).child(win));
                } else {
                    card = card.child(self.inactive_field(mt, native_source(agent, l)));
                }
                card = card.child(self.agent_button(
                    "new-default".into(),
                    format!(
                        "{} {}",
                        if checked { "☑" } else { "☐" },
                        l.text("设为新会话默认模型", "Default for new sessions")
                    ),
                    checked,
                    |s, _| {
                        if let Some(ModelDialog::Add(_, v)) = &mut s.agents.model_dialog {
                            *v = !*v;
                        }
                    },
                    cx,
                ));
            }
        }
        let mut actions = group().justify_end().child(self.agent_button(
            "model-cancel".into(),
            l.text("取消", "Cancel").into(),
            false,
            |s, _| s.agents.model_dialog = None,
            cx,
        ));
        if valid {
            actions = actions.child(
                self.agent_button(
                    "model-confirm".into(),
                    if remove {
                        l.text("确认删除", "Remove")
                    } else {
                        l.text("添加", "Add")
                    }
                    .into(),
                    true,
                    move |s, _| {
                        let mut a = allocation_for(agent, &s.providers.agents[agent]);
                        match s.agents.model_dialog.clone() {
                            Some(ModelDialog::Remove(i, t)) if a["rows"][i]["target"] == t => {
                                remove_row(&mut a, i);
                                s.agents.sources.0.remove(&row_key(agent, i));
                                s.agents.windows.remove(&row_key(agent, i));
                            }
                            Some(ModelDialog::Add(r, default)) => {
                                if !append_target(&mut a, r["target"].clone()) {
                                    return;
                                }
                                let i = a["rows"].as_array().unwrap().len() - 1;
                                a["rows"][i] = r;
                                if default {
                                    a["defaultIndex"] = json!(i);
                                }
                            }
                            _ => return,
                        }
                        s.stage_plan(agent, a);
                        if s.agents.error.is_none() {
                            s.agents.model_dialog = None;
                        }
                    },
                    cx,
                ),
            );
        }
        if let Some(e) = self.agents.error {
            card = card.child(e);
        }
        let cancel = &self.agents.buttons["model-cancel"];
        if !self.model_focus_keys().iter().any(|k| {
            self.agents
                .buttons
                .get(k)
                .is_some_and(|f| f.is_focused(window))
        }) {
            window.focus(cancel);
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(rgba(0x21130755))
                .flex()
                .items_center()
                .justify_center()
                .child(card.child(actions)),
        )
    }
    pub(super) fn model_focus_keys(&self) -> Vec<String> {
        let mut keys = vec![];
        if let Some(ModelDialog::Add(r, _)) = &self.agents.model_dialog {
            let agent = TABS[self.agents.tab].0;
            for f in [
                Field::AddSource,
                Field::AddModel,
                Field::AddEffort,
                Field::AddWindow,
            ] {
                if f != Field::AddSource && source_of(r).is_null()
                    || f == Field::AddEffort
                        && targeted_efforts(agent, &r["target"], &main_sources(agent, &self.providers), self.locale).len() == 1
                    || f == Field::AddWindow && agent == "antigravity" && !matou_native_core::provider_config::ProviderConfigStore::AGY_MANAGED
                {
                    continue;
                }
                keys.push(format!("agent-select-{}-{}", self.agents.tab, f as usize));
            }
            keys.push("new-default".into());
        }
        keys.extend(["model-cancel".to_owned(), "model-confirm".to_owned()]);
        keys
    }
}
#[derive(Clone)]
pub(super) enum ModelDialog {
    Add(Value, bool),
    Remove(usize, Value),
}
fn free_targets(plan: &Value, shared: &[Value], agent: &str, protocol: &str) -> Vec<Value> {
    let mut out = vec![];
    let mut add = |r: Value| {
        if !plan["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["target"] == r["target"])
        {
            out.push(r);
        }
    };
    for p in shared {
        if let Some(items) = catalog_models(p, agent, protocol) {
            for m in items {
                let mut row =
                    json!({"target":{"source":p["cli"],"providerId":p["id"],"model":m["id"]}});
                if agent != "antigravity" {
                    row["contextWindow"] = m["contextWindow"].clone();
                } else if matou_native_core::provider_config::ProviderConfigStore::AGY_MANAGED {
                    row["contextWindow"] = json!(
                        [128000_u64, 256000, 512000, 1000000]
                            .into_iter()
                            .filter(|n| *n <= m["contextWindow"].as_u64().unwrap_or(0))
                            .max()
                    );
                }
                add(row);
            }
        }
    }
    add(json!({"target":native_target(agent)}));
    out
}
pub(super) fn set_catalog_fields(
    cat: &mut Value,
    agent: &str,
    main: &str,
    search: &str,
    item: Option<Value>,
) {
    cat["endpoint"] = json!(main.trim());
    if agent != "claude-code" {
        cat["searchEndpoint"] = json!(search.trim());
        if let Some(m) = item {
            cat["searchModels"] = json!([m]);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::{
        Value, allocation_for, append_target, json, native_target, references, remove_row,
    };
    #[test]
    fn allocation_rows_keep_identity_and_auxiliary_routes() {
        let mut a = allocation_for(
            "codex",
            &json!({"default":{"target":{"source":"codex","providerId":"p","model":"one"},"effort":"medium","webSearch":{"source":"codex","providerId":"s","model":"find"}}}),
        );
        let mut t = a["rows"][0]["target"].clone();
        assert!(!append_target(&mut a, t.clone()));
        t["model"] = json!("two");
        assert!(append_target(&mut a, t.clone()));
        a["defaultIndex"] = json!(1);
        assert!(references(&a, "codex", "s"));
        assert!(references(&a, "codex", "p"));
        remove_row(&mut a, 0);
        assert_eq!(a["defaultIndex"], 0);
        assert_eq!(a["rows"][0]["target"], t);
        assert_eq!(a["webSearch"]["model"], "find");
        remove_row(&mut a, 0);
        assert_eq!(a["rows"].as_array().unwrap().len(), 1);
    }
    #[test]
    fn allocation_native_and_draft_are_distinct() {
        for agent in ["antigravity", "codex", "dsh"] {
            let mut a = allocation_for(agent, &Value::Null);
            assert!(!append_target(&mut a, native_target(agent)));
            assert_eq!(
                allocation_for(agent, &json!({"allocationDraft":a,"allocation":{}})),
                a
            );
        }
    }

    #[test]
    fn adding_is_explicit_and_skips_existing_models() {
        let mut a = allocation_for("codex", &Value::Null);
        let shared = [
            json!({"id":"g","cli":"codex","agentCatalogs":{"codex":{"protocol":"openai-responses","models":[{"id":"one","contextWindow":500},{"id":"two","contextWindow":600}]}}}),
        ];
        let available = super::free_targets(&a, &shared, "codex", "openai-responses");
        assert_eq!(available.len(), 2);
        assert_eq!(a["rows"].as_array().unwrap().len(), 1);
        assert!(append_target(&mut a, available[0]["target"].clone()));
        assert_eq!(
            super::free_targets(&a, &shared, "codex", "openai-responses")[0]["target"]["model"],
            "two"
        );
    }
    #[test]
    fn search_catalog_never_leaks_into_claude() {
        let mut cat = json!({"models":[]});
        super::set_catalog_fields(
            &mut cat,
            "claude-code",
            "https://example.test/v1",
            "https://example.test/s",
            Some(json!({"id":"find","contextWindow":300})),
        );
        assert!(cat.get("searchEndpoint").is_none());
        assert!(cat.get("searchModels").is_none());
        assert_eq!(cat["endpoint"], "https://example.test/v1");
    }
}
