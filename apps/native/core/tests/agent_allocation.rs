use anyhow::Result;
use matou_native_core::provider_config::{AgentTarget, ProviderConfigLocale, ProviderConfigStore};
use serde_json::{Value, json};
use tempfile::TempDir;

fn gateway(db: &ProviderConfigStore, source: &str) -> Result<Value> {
    db.upsert(&json!({"cli":source,"name":"gateway","model":"legacy","apiKey":"fixture-private-key","endpoint":"http://127.0.0.1:19100/base",
        "agentCatalogs":{
            "claude-code":{"protocol":"anthropic-messages","endpoint":"http://127.0.0.1:19100/messages","models":[{"id":"one","contextWindow":512000}]},
            "codex":{"protocol":"openai-responses","endpoint":"http://127.0.0.1:19100/v1","models":[{"id":"one","contextWindow":512000}],"searchEndpoint":"http://127.0.0.1:19100/search","searchModels":[{"id":"web","contextWindow":32000}]},
            "antigravity":{"protocol":"gemini","models":[{"id":"one","contextWindow":512000},{"id":"two","contextWindow":512000}]}
        }}))
}
fn target(row: &Value, model: &str) -> Value {
    json!({"source":row["cli"],"providerId":row["id"],"model":model})
}
fn revision(db: &ProviderConfigStore) -> u64 {
    db.snapshot().unwrap()["revision"].as_u64().unwrap()
}

#[test]
fn allocation_drafts_routes_and_bound_search() -> Result<()> {
    let temp = TempDir::new()?;
    let db = ProviderConfigStore::new(temp.path(), ProviderConfigLocale::En);
    let a = gateway(&db, "codex")?;
    let b = gateway(&db, "claude-code")?;
    let native = json!({"target":{"source":"codex-native","providerId":"","model":""}});
    let plan = json!({"rows":[native,{"target":target(&a,"one"),"effort":"low"},{"target":target(&b,"one"),"contextWindow":64000,"effort":"high"}],"defaultIndex":1,"webSearch":target(&a,"web")});
    let rev = revision(&db);
    let snap = db.edit_agent_allocation("codex", true, rev, Some(&plan))?;
    assert_eq!(snap["agentSettings"]["codex"]["allocationDraft"], plan);
    assert!(db.agent_allocation("codex")?.is_none());
    assert!(db.agent_default("codex")?.is_none());
    assert!(db.delete("claude-code", b["id"].as_str().unwrap()).is_err());
    assert!(
        db.edit_agent_allocation("codex", false, rev, Some(&plan))
            .is_err()
    );
    let snap = db.edit_agent_allocation("codex", false, revision(&db), Some(&plan))?;
    assert!(!snap.to_string().contains("fixture-private-key"));
    assert!(snap["agentSettings"]["codex"]["allocationDraft"].is_null());
    assert_eq!(
        db.agent_default("codex")?.unwrap().endpoint,
        "http://127.0.0.1:19100/v1"
    );
    let t: AgentTarget = serde_json::from_value(target(&b, "one"))?;
    let route = db.assigned_route("codex", &t)?;
    assert_eq!(
        (route.context_window, route.effort.as_deref()),
        (Some(64000), Some("high"))
    );
    let search = db.agent_search("codex", None)?.unwrap();
    assert_eq!(search.endpoint, "http://127.0.0.1:19100/search");
    assert!(db.agent_search("codex", Some(&json!({})))?.is_none());
    let binding =
        json!({"agentWebSearch":search.target,"agentWebSearchHash":search.endpoint_hash()});
    assert!(
        db.agent_search("codex", Some(&json!({"agentWebSearch":search.target})))
            .is_err()
    );
    let local = json!({"rows":[native],"defaultIndex":0});
    db.edit_agent_allocation("codex", true, revision(&db), Some(&local))?;
    db.edit_agent_allocation("codex", true, revision(&db), None)?;
    assert_eq!(db.agent_allocation("codex")?, Some(plan));
    db.edit_agent_allocation("codex", false, revision(&db), Some(&local))?;
    assert!(db.agent_default("codex")?.is_none());
    assert!(db.assigned_route("codex", &t).is_err());
    assert!(db.agent_search("codex", None)?.is_none());
    assert!(db.agent_search("codex", Some(&binding))?.is_some());
    // A detached search binding is not an unconfigured native session.
    assert!(db.agent_launch("codex", Some(&binding)).is_err());
    Ok(())
}

#[test]
fn endpoints_are_origin_scoped_and_invalid_rows_are_atomic() -> Result<()> {
    let temp = TempDir::new()?;
    let db = ProviderConfigStore::new(temp.path(), ProviderConfigLocale::En);
    let a = gateway(&db, "claude-code")?;
    let rev = revision(&db);
    for key in ["endpoint", "searchEndpoint"] {
        let mut catalog = a["agentCatalogs"]["codex"].clone();
        catalog[key] = json!("http://127.0.0.1:19101/other");
        assert!(db.patch_agent_catalog(&json!({"cli":"claude-code","id":a["id"],"revision":rev,"agentCatalogs":{"codex":catalog}})).is_err());
    }
    let row = json!({"target":target(&a,"one")});
    for bad in [
        json!({"rows":[row,row],"defaultIndex":0}),
        json!({"rows":[row],"defaultIndex":2}),
        json!({"rows":[row,{"target":target(&a,"web")}],"defaultIndex":0}),
        json!({"rows":[row],"defaultIndex":0,"apiKey":"ignored"}),
        json!({"rows":[row],"defaultIndex":0,"webSearch":target(&a,"one")}),
    ] {
        assert!(
            db.edit_agent_allocation("codex", false, rev, Some(&bad))
                .is_err()
        );
    }
    assert_eq!(revision(&db), rev);
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn agy_nondefault_window_is_declared_and_pinned() -> Result<()> {
    let temp = TempDir::new()?;
    let home = temp.path();
    let root = home.join("data");
    let db = ProviderConfigStore::new(&root, ProviderConfigLocale::En).with_agy_profile(home);
    let a = gateway(&db, "codex")?;
    let mut plan = json!({"rows":[{"target":target(&a,"one"),"contextWindow":256000},{"target":target(&a,"two"),"contextWindow":128000}],"defaultIndex":0});
    db.edit_agent_allocation("antigravity", false, revision(&db), Some(&plan))?;
    let windows = db.agy_catalog(home, true)?;
    assert_eq!((windows["one"], windows["two"]), (256000, 128000));
    let sql = rusqlite::Connection::open(root.join("matou.sqlite"))?;
    sql.execute_batch(
        "CREATE TABLE provider_bindings(provider TEXT,resume_state TEXT,metadata_json TEXT)",
    )?;
    sql.execute(
        "INSERT INTO provider_bindings VALUES('antigravity','ready',?)",
        [json!({"agentWindows":{"two":128000}}).to_string()],
    )?;
    plan["rows"][1]["contextWindow"] = json!(256000);
    assert!(
        db.edit_agent_allocation("antigravity", false, revision(&db), Some(&plan))
            .is_err()
    );
    assert_eq!(db.agy_catalog(home, false)?, windows);
    Ok(())
}

#[test]
fn dsh_search_only_catalog_is_separate_and_protected() -> Result<()> {
    let tmp = TempDir::new()?;
    let db = ProviderConfigStore::new(tmp.path(), ProviderConfigLocale::En);
    let primary = gateway(&db, "codex")?;
    let web = gateway(&db, "claude-code")?;
    let patch = |row: &Value, catalog: &Value| {
        db.patch_agent_catalog(&json!({"cli":row["cli"],"id":row["id"],"revision":revision(&db),"agentCatalogs":{"dsh":catalog}}))
    };
    let main =
        json!({"protocol":"openai-completions","models":[{"id":"main","contextWindow":64000}]});
    patch(&primary, &main)?;
    let search = json!({"protocol":"openai-completions","models":[],"searchEndpoint":"http://127.0.0.1:19100/messages","searchModels":[{"id":"web","contextWindow":32000}]});
    patch(&web, &search)?;
    let plan = json!({"rows":[{"target":target(&primary,"main"),"contextWindow":64000}],"defaultIndex":0,"webSearch":target(&web,"web")});
    db.edit_agent_allocation("dsh", false, revision(&db), Some(&plan))?;
    assert!(db.edit_agent_choice("dsh", false, None).is_err());
    assert!(
        db.delete("claude-code", web["id"].as_str().unwrap())
            .is_err()
    );
    assert_eq!(
        db.agent_search("dsh", None)?.unwrap().endpoint,
        "http://127.0.0.1:19100/messages"
    );
    assert!(
        db.resolve_agent("dsh", &serde_json::from_value(target(&web, "web"))?)
            .is_err()
    );
    let mut smaller = main.clone();
    smaller["models"][0]["contextWindow"] = json!(32000);
    assert!(patch(&primary, &smaller).is_err());
    let mut cleared = search.clone();
    cleared["searchModels"] = json!([]);
    assert!(patch(&web, &cleared).is_err());
    let mut wrong = search.clone();
    wrong["searchProtocol"] = json!("openai-completions");
    assert!(patch(&web, &wrong).is_err());
    Ok(())
}

#[test]
fn active_shared_claude_provider_cannot_lose_its_catalog() -> Result<()> {
    let tmp = TempDir::new()?;
    let db = ProviderConfigStore::new(tmp.path(), ProviderConfigLocale::En);
    let a = gateway(&db, "codex")?;
    let id = a["id"].as_str().unwrap();
    let reference = matou_native_core::provider_config::claude_reference("codex", id);
    db.save_claude_allocation(&reference, false, || Ok(()))?;
    assert!(db.delete("codex", id).is_err());
    assert!(db.patch_agent_catalog(&json!({"cli":"codex","id":id,"revision":revision(&db),"agentCatalogs":{"claude-code":{"protocol":"anthropic-messages","models":[]}}})).is_err());
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn agy_duplicate_windows_and_native_exceptions() -> Result<()> {
    let tmp = TempDir::new()?;
    let db = ProviderConfigStore::new(tmp.path(), ProviderConfigLocale::En);
    let a = gateway(&db, "codex")?;
    let b = gateway(&db, "claude-code")?;
    let mut plan = json!({"rows":[{"target":{"source":"agy-native","providerId":"","model":""}},{"target":target(&a,"one"),"contextWindow":128000},{"target":target(&b,"one"),"contextWindow":256000}],"defaultIndex":0,"compaction":target(&a,"two")});
    assert!(
        db.edit_agent_allocation("antigravity", false, revision(&db), Some(&plan))
            .is_err()
    );
    plan["rows"][2]["contextWindow"] = json!(128000);
    db.edit_agent_allocation("antigravity", false, revision(&db), Some(&plan))?;
    assert!(db.agent_default("antigravity")?.is_none());
    assert_eq!(db.agy_summary(None)?.unwrap().target.model, "two");
    assert!(db.agy_auto_compaction(&serde_json::from_value(target(&a, "two"))?)?);
    Ok(())
}

#[test]
fn search_requires_a_key_destination_not_a_subscription_service() -> Result<()> {
    let tmp = TempDir::new()?;
    let db = ProviderConfigStore::new(tmp.path(), ProviderConfigLocale::En);
    let primary = gateway(&db, "codex")?;
    for host in [
        "api.deepseek.com",
        "chatgpt.com",
        "sub.claude.ai.",
        "auth.openai.com",
        "accounts.google.com",
        "daily-cloudcode-pa.googleapis.com",
        "oauth2.googleapis.com",
    ] {
        let row=db.upsert(&json!({"cli":"claude-code","name":"test","model":"legacy","endpoint":format!("https://{host}/v1"),"apiKey":"fixture-private-key"}))?;
        let result=db.patch_agent_catalog(&json!({"cli":"claude-code","id":row["id"],"revision":revision(&db),"agentCatalogs":{"codex":{"protocol":"openai-responses","models":[],"searchModels":[{"id":"web","contextWindow":64000}]}}}));
        if host == "api.deepseek.com" {
            result?;
            let plan = json!({"rows":[{"target":target(&primary,"one")}],"defaultIndex":0,"webSearch":target(&row,"web")});
            db.edit_agent_allocation("codex", false, revision(&db), Some(&plan))?;
            assert_eq!(
                db.agent_search("codex", None)?.unwrap().endpoint,
                "https://api.deepseek.com/v1"
            );
        } else {
            assert!(result.is_err(), "{host}");
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn claude_connection_edit_also_checks_shared_agy_profile() -> Result<()> {
    let tmp = TempDir::new()?;
    let home = tmp.path();
    let root = home.join("data");
    let db = ProviderConfigStore::new(&root, ProviderConfigLocale::En).with_agy_profile(home);
    gateway(&db, "codex")?;
    let rev = revision(&db);
    let mut sql = rusqlite::Connection::open_in_memory()?;
    sql.execute_batch(
        "CREATE TABLE preferences(key TEXT PRIMARY KEY, value_json TEXT, updated_at INTEGER)",
    )?;
    let conflicting = json!({"cli":"claude-code","name":"second","model":"legacy","apiKey":"fixture-private-key","endpoint":"http://127.0.0.1:19100/base","contextWindowMode":"512k","agentCatalogs":{"antigravity":{"protocol":"gemini","models":[{"id":"one","contextWindow":256000}]}}});
    assert!(
        db.upsert_with_context_window(&mut sql, &conflicting, 1)
            .is_err()
    );
    assert_eq!(revision(&db), rev);
    assert_eq!(
        sql.query_row("SELECT count(*) FROM preferences", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[test]
fn original_claude_connection_needs_no_second_catalog_for_four_tiers() -> Result<()> {
    let temp = TempDir::new()?;
    let db = ProviderConfigStore::new(temp.path(), ProviderConfigLocale::En);
    let row = db.upsert(
        &json!({"cli":"claude-code","name":"Direct","model":"direct-main",
        "apiKey":"fixture-key", "endpoint":"https://example.invalid/anthropic",
        "modelMetadata":[{"id":"direct-main","contextWindow":128000},{"id":"unknown-capacity"}]}),
    )?;
    let target: AgentTarget = serde_json::from_value(target(&row, "direct-main"))?;
    let menu = db.agent_model_menu("claude-code", &Value::Null)?;
    assert_eq!(menu["groups"][0]["models"][0]["id"], "direct-main");
    assert_eq!(db.resolve_agent("claude-code", &target)?.capacity, 128000);
    assert_eq!(db.resolve_agent("codex", &target)?.upstream_protocol.as_deref(),Some("anthropic-messages"));
    let no_window = AgentTarget {
        model: "unknown-capacity".into(),
        ..target
    };
    assert!(db.resolve_agent("claude-code", &no_window).is_err());
    Ok(())
}

#[test]
fn explicit_chat_catalog_is_shared_but_never_implies_web_search() -> Result<()> {
    let temp = TempDir::new()?;
    let db = ProviderConfigStore::new(temp.path(), ProviderConfigLocale::En);
    let shared = db.upsert(&json!({"cli":"codex","name":"Chat only","model":"chat-one",
        "endpoint":"https://example.invalid", "apiKey":"fixture-chat-key",
        "agentCatalogs":{"dsh":{"protocol":"openai-completions","endpoint":"https://example.invalid/v1",
          "models":[{"id":"chat-one","contextWindow":256000}]}}}))?;
    let t: AgentTarget = serde_json::from_value(target(&shared, "chat-one"))?;
    for agent in ["codex", "antigravity", "claude-code", "dsh"] {
        let route = db.resolve_agent(agent, &t)?;
        assert_eq!(route.endpoint, "https://example.invalid/v1");
        assert_eq!(route.capacity, 256000);
        assert_eq!(
            db.agent_model_menu(agent, &Value::Null)?["groups"][0]["models"][0]["id"],
            "chat-one"
        );
        if agent == "claude-code" {
            continue;
        }
        let mut plan = json!({"defaultIndex":0,"rows":[{"target":t}],"webSearch":t});
        assert!(
            db.edit_agent_allocation(agent, false, revision(&db), Some(&plan))
                .is_err()
        );
        plan.as_object_mut().unwrap().remove("webSearch");
        db.edit_agent_allocation(agent, false, revision(&db), Some(&plan))?;
        let saved = db.agent_default(agent)?.unwrap().binding();
        assert_eq!(saved["agentViaChat"] == true, agent != "dsh");
        assert!(db.agent_launch(agent, Some(&saved))?.is_some());
    }
    assert_eq!(db.agy_catalog(temp.path(), false)?["chat-one"], 256000);
    assert!(!db.snapshot()?.to_string().contains("fixture-chat-key"));
    Ok(())
}

#[test]
fn explicit_native_catalog_wins_without_reinterpreting_existing_chat_bindings() -> Result<()> {
    let temp = TempDir::new()?;
    let db = ProviderConfigStore::new(temp.path(), ProviderConfigLocale::En);
    let catalog =
        json!({"models":[{"id":"item","contextWindow":128000}],"protocol":"openai-completions"});
    let shared = db.upsert(
        &json!({"cli":"codex","name":"Chat","model":"item","apiKey":"fixture",
        "endpoint":"https://example.invalid/v1","agentCatalogs":{"dsh":catalog}}),
    )?;
    let t: AgentTarget = serde_json::from_value(target(&shared, "item"))?;
    let via = db.resolve_agent("codex", &t)?.binding();
    assert_eq!(via["agentViaChat"], true);
    db.patch_agent_catalog(
        &json!({"cli":"codex","id":shared["id"],"revision":revision(&db),
        "agentCatalogs":{"codex":{"protocol":"openai-responses","models":catalog["models"]}}}),
    )?;
    assert!(db.agent_launch("codex", Some(&via)).is_err());
    assert!(db.resolve_agent("codex", &t)?.binding()["agentViaChat"].is_null());
    Ok(())
}

#[test]
fn separate_search_does_not_displace_translated_main_models() -> Result<()> {
    let tmp = TempDir::new()?;
    let db = ProviderConfigStore::new(tmp.path(), ProviderConfigLocale::En);
    let row=db.upsert(&json!({"cli":"codex","name":"Api","model":"main", "apiKey":"local-demo",
        "endpoint":"https://example.invalid/v1","agentCatalogs":{
            "dsh":{"protocol":"openai-completions","models":[{"id":"main","contextWindow":128000}]},
            "codex":{"protocol":"openai-responses","models":[],"searchModels":[{"id":"web","contextWindow":128000}],"searchEndpoint":"https://example.invalid/services"}
        }}))?;
    let a = json!({"rows":[{"target":target(&row,"main")}],"defaultIndex":0,"webSearch":target(&row,"web")});
    db.edit_agent_allocation("codex", false, revision(&db), Some(&a))?;
    let main = db.agent_default("codex")?.unwrap();
    let web = db.agent_search("codex", None)?.unwrap();
    assert!(main.via_chat && !web.via_chat);
    assert_eq!(web.endpoint, "https://example.invalid/services");
    assert!(
        db.resolve_agent("codex", &serde_json::from_value(target(&row, "web"))?)
            .is_err()
    );
    Ok(())
}

#[test]
fn declared_search_follows_native_protocol_without_manual_registration() -> Result<()> {
    let temp = TempDir::new()?;
    let db = ProviderConfigStore::new(temp.path(), ProviderConfigLocale::En);
    let row = db.upsert(&json!({"cli":"codex","name":"demo","apiKey":"fixture","model":"main",
        "endpoint":"https://example.invalid/v1",
        "modelMetadata":[{"id":"web","contextWindow":32000,"webSearch":true},{"id":"main","contextWindow":64000,"webSearch":false}],
        "agentCatalogs":{"codex":{"protocol":"openai-responses","models":[{"id":"main","contextWindow":64000},{"id":"web","contextWindow":32000}]}}
    }))?;
    let mut plan = json!({"rows":[{"target":target(&row,"main")}],"defaultIndex":0,"webSearch":target(&row,"web")});
    db.edit_agent_allocation("codex",false,revision(&db),Some(&plan))?;
    let search = db.agent_search("codex",None)?.unwrap();
    assert_eq!(search.endpoint,"https://example.invalid/v1");
    assert_eq!(search.capacity,32000);
    plan["webSearch"] = target(&row,"main");
    assert!(db.edit_agent_allocation("codex",false,revision(&db),Some(&plan)).is_err());
    Ok(())
}

#[test]
fn dedicated_search_needs_only_a_shared_provider_and_never_changes_chat() -> Result<()> {
    let dir=TempDir::new()?;
    let db=ProviderConfigStore::new(dir.path(),ProviderConfigLocale::En);
    let main=gateway(&db,"codex")?;
    for (base,url) in [
        ("https://api.moonshot.cn/anthropic","https://api.moonshot.cn/v1/tools/search"),
        ("https://open.bigmodel.cn/api/anthropic","https://open.bigmodel.cn/api/paas/v4/web_search"),
        ("https://api.minimax.cn/v1","https://api.minimax.cn/v1/coding_plan/search"),
    ] {
        let row=db.upsert(&json!({"cli":"claude-code","name":base,"endpoint":base,"apiKey":"fixture-only","model":"demo"}))?;
        let search=json!({"providerId":row["id"],"model":"web-search","effort":"follow"});
        let assignment=matou_native_core::provider_launch::validate_claude_web_search(dir.path(),&search,&Default::default(),&Vec::new)?;
        assert_eq!(assignment.model,"web-search");
        for agent in ["codex","antigravity","dsh"] {
            let cat=matou_native_core::provider_config::search_catalog(&row,agent).unwrap();
            assert_eq!(cat["endpoint"],url);
            assert_eq!(cat["service"],true);
        }
        let mut plan=json!({"rows":[{"target":target(&main,"one")}],"defaultIndex":0,"webSearch":target(&row,"web-search")});
        db.edit_agent_allocation("codex",false,revision(&db),Some(&plan))?;
        assert_eq!(db.agent_search("codex",None)?.unwrap().endpoint,url);
        assert_eq!(db.agent_default("codex")?.unwrap().target.model,"one");
        plan["webSearchEffort"]=json!("high");
        assert!(db.edit_agent_allocation("codex",false,revision(&db),Some(&plan)).is_err());
    }
    Ok(())
}

#[test]
fn effort_selection_round_trips_without_touching_the_allocation() -> Result<()> {
    use matou_native_core::provider_config::effort_options;
    let temp = TempDir::new()?;
    let db = ProviderConfigStore::new(temp.path(), ProviderConfigLocale::En);
    let model = "deepseek-flash";
    let row=db.upsert(&json!({"cli":"claude-code","name":"fixture","model":model,"apiKey":"fixture","endpoint":"https://api.deepseek.com/anthropic",
        "modelMetadata":[{"id":model,"contextWindow":1048576,"supportedEfforts":["minimal","medium","high","xhigh","ultra"]}]}))?;
    let expected = ["none", "low", "high", "max"];
    assert_eq!(
        effort_options(&row, "claude-code", model),
        Some(expected.to_vec())
    );
    for agent in ["codex", "dsh", "antigravity"] {
        let plan = json!({"rows":[{"target":target(&row,model),"effort":"none"}],"defaultIndex":0});
        db.edit_agent_allocation(agent, false, revision(&db), Some(&plan))?;
        let route = db.agent_default(agent)?.unwrap();
        assert!(route.thinking_switch);
        let mut card = route.binding();
        assert_eq!(db.session_efforts(agent, &card)?, expected);
        for value in expected {
            card["agentEffort"] = json!(value);
            assert_eq!(
                db.agent_launch(agent, Some(&card))?
                    .unwrap()
                    .effort
                    .as_deref(),
                Some(value)
            );
        }
        card["agentEffort"] = Value::Null;
        assert!(
            db.agent_launch(agent, Some(&card))?
                .unwrap()
                .effort
                .is_none()
        );
        assert_eq!(
            db.agent_default(agent)?.unwrap().effort.as_deref(),
            Some("none")
        );
    }
    Ok(())
}

#[test]
fn custom_catalog_has_no_name_fallback_or_unknown_wire_values() {
    use matou_native_core::provider_config::effort_options;
    let model = "deepseek-flash";
    let mut row =
        json!({"endpoint":"https://api.deepseek.com/custom","modelMetadata":[{"id":model}]});
    assert_eq!(effort_options(&row, "dsh", model), None);
    row["modelMetadata"][0]["supportedEfforts"] = json!(["max", "medium", "future", "high"]);
    assert_eq!(
        effort_options(&row, "dsh", model),
        Some(vec!["medium", "high", "max"])
    );
    assert_eq!(
        effort_options(&row, "codex", model),
        Some(vec!["medium", "high"])
    );
    assert_eq!(effort_options(&row, "antigravity", model), Some(vec![]));
    row["endpoint"] = json!("https://api.deepseek.com/v1");
    row["modelMetadata"][0]["supportedEfforts"] = json!([]);
    assert_eq!(effort_options(&row, "dsh", model), Some(vec![]));
}

#[test]
fn switches_do_not_reintroduce_unsupported_effort_levels() {
    use matou_native_core::provider_config::effort_options;
    let mut row = json!({"endpoint":"https://api.anthropic.com","modelMetadata":[
        {"id":"claude-opus-4-6","capabilities":{"effort":{"supported":true,"low":{"supported":true},"high":{"supported":true},"max":{"supported":false}},"thinking":{"supported":true,"types":{"disabled":{"supported":false}}}}},
        {"id":"other","capabilities":{"effort":{"supported":false},"thinking":{"supported":true,"types":{"disabled":{"supported":true},"enabled":{"supported":true}}}}}
    ]});
    assert_eq!(
        effort_options(&row, "claude-code", "claude-opus-4-6"),
        Some(vec!["low", "high"])
    );
    row["endpoint"] = json!("https://example.org/anthropic");
    assert_eq!(
        effort_options(&row, "claude-code", "other"),
        Some(vec!["none", "enabled"])
    );
    for (endpoint, model, expected) in [
        (
            "https://open.bigmodel.cn/api/anthropic",
            "glm-4.7",
            vec!["none", "enabled"],
        ),
        (
            "https://api.minimax.cn/anthropic",
            "MiniMax-M3",
            vec!["none", "enabled"],
        ),
        ("https://open.bigmodel.cn/api/anthropic", "glm-5.4", vec!["high"]),
    ] {
        let r =
            json!({"endpoint":endpoint,"modelMetadata":[{"id":model,"supportedEfforts":["high"]}]});
        assert_eq!(effort_options(&r, "claude-code", model), Some(expected));
    }
}

#[test]
fn manual_legacy_level_is_readable_but_not_evidence_for_a_menu() -> Result<()> {
    let temp = TempDir::new()?;
    let db = ProviderConfigStore::new(temp.path(), ProviderConfigLocale::En);
    let provider = gateway(&db, "codex")?;
    let plan =
        json!({"rows":[{"target":target(&provider,"one"),"effort":"high"}],"defaultIndex":0});
    db.edit_agent_allocation("codex", false, revision(&db), Some(&plan))?;
    let route = db.agent_default("codex")?.unwrap();
    assert_eq!(route.effort.as_deref(), Some("high"));
    assert!(db.session_efforts("codex", &route.binding())?.is_empty());
    Ok(())
}

#[test]
fn chat_compaction_honors_the_same_declared_switch_as_primary() -> Result<()> {
    let temp = TempDir::new()?;
    let db = ProviderConfigStore::new(temp.path(), ProviderConfigLocale::En);
    let model="deepseek-flash";
    let provider=db.upsert(&json!({"cli":"claude-code","name":"sample","model":model,"apiKey":"fixture","endpoint":"https://api.deepseek.com/anthropic",
        "modelMetadata":[{"id":model,"contextWindow":1048576,"supportedEfforts":["low","high","max"]}]}))?;
    for agent in ["codex","antigravity"] {
        if agent=="antigravity" && !ProviderConfigStore::AGY_MANAGED {continue;}
        for level in ["none","low","high","max"] {
            let row=target(&provider,model);
            let plan=json!({"rows":[{"target":row,"effort":"high"}],"defaultIndex":0,"compaction":row,"compactionEffort":level});
            db.edit_agent_allocation(agent,false,revision(&db),Some(&plan))?;
            let route=db.agent_default(agent)?.unwrap();
            assert_eq!(route.effort.as_deref(),Some("high"));
            assert_eq!(route.compaction.unwrap().effort.as_deref(),Some(level));
        }
    }
    Ok(())
}

#[test]
fn provider_specific_levels_and_forced_thinking_are_not_family_guesses() {
    use matou_native_core::provider_config::effort_options;
    for (url,id,levels) in [
        ("https://platform.invalid","kimi-k3",None),
        ("https://api.moonshot.cn/v1","kimi-k3",Some(vec!["low","high","max"])),
        ("https://api.moonshot.cn/v1","kimi-k2.6",Some(vec!["none","enabled"])),
        ("https://api.minimax.cn/v1","MiniMax-M3.1-Flash",Some(vec!["low","medium","high","xhigh","max"])),
        ("https://api.openai.com/v1","gpt-5.5",Some(vec!["none","low","medium","high","xhigh"])),
        ("https://api.openai.com/v1","gpt-5.3-codex",Some(vec!["low","medium","high","xhigh"])),
        ("https://api.anthropic.com","claude-opus-5-5",Some(vec!["low","medium","high","xhigh","max"])),
        ("https://api.anthropic.com","claude-haiku-5-5",Some(vec!["none","low","medium","high","xhigh","max"])),
    ] {assert_eq!(effort_options(&json!({"endpoint":url}),"claude-code",id),levels,"{url} {id}");}
    for (url,id) in [("https://open.bigmodel.cn/api/anthropic","glm-5.4"),("https://api.moonshot.cn/anthropic","kimi-k2.7-code")] {
        let mut row=json!({"endpoint":url});
        assert_eq!(effort_options(&row,"claude-code",id),Some(vec![]));
        row["modelMetadata"]=json!([{"id":id,"supportedEfforts":["none","high","enabled"]}]);
        assert_eq!(effort_options(&row,"claude-code",id),Some(vec!["high"]));
    }
}
