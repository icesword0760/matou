use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, UNIX_EPOCH},
};

use anyhow::Result;
use matou_native_core::provider_config::{ProviderConfigLocale, ProviderConfigStore};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use uuid::Uuid;

const CLAUDE: &str = "claude-code";
const CODEX: &str = "codex";
const OFFICIAL: &str = "anthropic-official";
const FILE: &str = "provider-config.json";
const TEMP: &str = "provider-config.json.tmp";
const SAMPLE: &[u8] =
    include_bytes!("fixtures/provider-config-reference.json");
const API_ID: &str = "6c3e5c40-5795-4fdf-968e-a3de83097aa6";
const SUB_ID: &str = "ee8a641e-f247-48ed-9ad1-3d175c8693d9";
const KEY: &str = "SYNTHETIC-FIXTURE-ONLY";
const OTHER_KEY: &str = "SYNTHETIC-ROTATED-ONLY";
const CREDENTIAL: &str = "fixture-only.json";

fn temp() -> TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

fn root(temp: &TempDir) -> PathBuf {
    temp.path().join("isolated").join("data")
}

fn store(root: &Path) -> ProviderConfigStore {
    ProviderConfigStore::new(root, ProviderConfigLocale::ZhCn)
}

fn file(root: &Path) -> Vec<u8> {
    fs::read(root.join(FILE)).unwrap()
}

fn state(root: &Path) -> Value {
    serde_json::from_slice(&file(root)).unwrap()
}

fn edit_disk(root: &Path, value: &Value) -> Result<()> {
    fs::create_dir_all(root)?;
    fs::write(root.join(FILE), serde_json::to_vec(value)?)?;
    Ok(())
}

fn api() -> Value {
    json!({
        "cli": CLAUDE,
        "name": "Test provider",
        "endpoint": "https://example.invalid/base",
        "model": "demo-a"
    })
}

fn subscription(provider: &str) -> Value {
    json!({
        "name": "  订阅示例  ",
        "modelMapping": {
            "opus": "demo-sub",
            "sonnet": "demo-sub",
            "haiku": "demo-sub"
        },
        "effortMapping": { "opus": "follow" },
        "subscription": {
            "provider": provider,
            "credentialRef": { "name": CREDENTIAL },
            "account": { "status": "ready", "plan": "Fixture", "reason": "discard" },
            "modelMetadata": [{
                "id": "demo-sub", "displayName": "示例订阅模型", "contextWindow": 272000,
                "maxContextWindow": 512000, "supportedEfforts": ["high"],
                "maxOutputTokens": 4096, "resolvedModel": "discard"
            }]
        }
    })
}

fn assert_redacted(text: &str) {
    for sensitive in [KEY, OTHER_KEY, CREDENTIAL] {
        assert!(!text.contains(sensitive), "a synthetic credential leaked");
    }
}

fn assert_public(value: &Value) {
    let text = value.to_string();
    assert_redacted(&text);
    assert!(!text.contains("\"apiKey\""));
    assert!(!text.contains("\"credentialRef\""));
}

fn assert_revision(store: &ProviderConfigStore, revision: u64) -> Result<()> {
    assert_eq!(store.snapshot()?["revision"].as_u64(), Some(revision));
    Ok(())
}

fn rejected_without_write(root: &Path, result: Result<Value>, expected: &str, before: &[u8]) {
    let error = result.expect_err("mutation should fail");
    assert_redacted(&format!("{error:?}"));
    assert_eq!(error.to_string(), expected);
    assert!(file(root) == before, "failed write changed the file");
    assert!(!root.join(TEMP).exists());
}

#[test]
fn replays_the_frozen_writer_sample_byte_for_byte() -> Result<()> {
    let temp = temp();
    let root = root(&temp);
    let ids = Mutex::new([API_ID, SUB_ID].into_iter());
    let store = ProviderConfigStore::with_sources(
        &root,
        ProviderConfigLocale::ZhCn,
        move || Uuid::parse_str(ids.lock().unwrap().next().unwrap()).unwrap(),
        || UNIX_EPOCH + Duration::from_secs(946_684_800),
    );

    let seed = store.snapshot()?;
    assert_eq!(seed["revision"], 1);
    assert_eq!(seed["providers"][CLAUDE][0]["model"], "CLI 默认");
    assert!(!root.exists());

    let created = store.upsert(&json!({
        "cli": CLAUDE,
        "name": "  隔离示例  ",
        "endpoint": " HTTPS://EXAMPLE.INVALID:443/base/ ",
        "model": " demo-a ",
        "apiKey": format!(" {KEY} "),
        "modelMapping": { "opus": " demo-a ", "haiku": " demo-z " },
        "effortMapping": { "opus": "high", "sonnet": "follow" },
        "modelMetadata": [
            { "id": "demo-z" }, { "id": "demo-a" },
            { "id": "demo-a", "displayName": "示例模型", "contextWindow": 200000,
              "maxContextWindow": 1000000, "maxOutputTokens": 4096,
              "supportedEfforts": ["high", "follow", "high", "low"], "extra": "discard" },
            { "id": "demo-a", "displayName": "later" }
        ]
    }))?;
    assert_eq!(created["id"], API_ID);
    assert_public(&created);
    assert_revision(&store, 2)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&root)?.permissions().mode() & 0o777, 0o700);
        assert_eq!(
            fs::metadata(root.parent().unwrap())?.permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(root.join(FILE))?.permissions().mode() & 0o777,
            0o600
        );
    }
    let mut external = state(&root);
    external["legacyRoot"] = json!({ "untouched": true });
    external["providers"][CLAUDE][1]["legacyProvider"] = json!({ "keep": 7 });
    external["activeProviderIds"][CLAUDE] = json!("missing-active");
    external["policies"] = json!({
        "legacyPolicy": "retained",
        "antigravityRiskAcceptedAt": "2000-01-01T00:00:00.000Z"
    });
    edit_disk(&root, &external)?;
    let before_read = file(&root);
    assert_eq!(store.snapshot()?["activeProviderIds"][CLAUDE], OFFICIAL);
    assert!(file(&root) == before_read);

    let edited = store.upsert(&json!({
        "cli": CLAUDE, "id": API_ID, "name": "隔离示例（编辑）",
        "endpoint": "https://example.invalid/base", "model": "demo-a", "apiKey": "  "
    }))?;
    assert_eq!(edited["hasApiKey"], true);
    assert_revision(&store, 3)?;
    store.confirm_antigravity_risk()?;
    assert_revision(&store, 4)?;
    let adopted = store.adopt_subscription(&subscription("codex"))?;
    assert_eq!(adopted["id"], SUB_ID);
    assert_public(&adopted);
    assert_revision(&store, 5)?;
    let activated = store.set_active(CLAUDE, API_ID)?;
    assert_public(&activated);
    assert_eq!(activated["revision"], 6);

    let bytes = file(&root);
    assert_eq!(bytes.len(), 2728);
    assert_eq!(
        format!("{:x}", Sha256::digest(&bytes)),
        "8819ecaf2b472e340a058b18ac26c33fede14a218e0f17b4c0b21cc7fb2b7aa5"
    );
    assert!(
        bytes == SAMPLE,
        "native bytes differ from the frozen sample"
    );
    assert!(bytes.starts_with(b"{\n  \"version\": 1,\n") && bytes.ends_with(b"\n}\n"));
    assert!(!bytes.contains(&b'\r'));
    assert!(!root.join(TEMP).exists());
    Ok(())
}

#[test]
fn edits_the_frozen_file_in_place_and_preserves_other_cli_and_nested_legacy_data() -> Result<()> {
    let temp = temp();
    let root = root(&temp);
    fs::create_dir_all(&root)?;
    fs::write(root.join(FILE), SAMPLE)?;
    let store = store(&root);
    let read = store.snapshot()?;
    assert_public(&read);
    assert_eq!(read["revision"], 6);
    let mut before = state(&root);
    // Intentionally insert non-index keys ahead of integer-index keys at several depths.
    before["providers"]["future-cli"] = json!({ "z": [{ "b": 1, "10": 2, "2": 3 }] });
    before["activeProviderIds"]["future-cli"] = json!("future-id");
    before["providers"][CLAUDE][1]["legacyProvider"]["nested"] = json!({ "z": -0.0, "4294967295": 1e21, "01": 1e-7, "10": 1e-6, "2": 1.0, "4294967294": 9007199254740993_u64 });
    before["legacyRoot"]["precise"] = json!([-3.597847523160892e-242, 2.547114365375239e-8]);
    before["providers"][CLAUDE][2]["subscription"]["legacy"] = json!({ "keep": [true] });
    before["providers"][CLAUDE][2]["subscription"]["account"]["apiKey"] = json!(KEY);
    before["providers"][CLAUDE][2]["subscription"]["modelMetadata"][0]["credentialRef"] =
        json!(CREDENTIAL);
    edit_disk(&root, &before)?;
    let mut input = api();
    input["id"] = json!(API_ID);
    store.upsert(&input)?;

    let reread = ProviderConfigStore::new(&root, ProviderConfigLocale::En).snapshot()?;
    assert_public(&reread);
    assert_eq!(reread["revision"], 7);
    assert_eq!(reread["activeProviderIds"]["future-cli"], "future-id");
    assert_eq!(reread["providers"][CODEX][0]["name"], "OpenAI 官方");
    let after = state(&root);
    for (left, right) in [
        (&after["legacyRoot"], &before["legacyRoot"]),
        (&after["policies"], &before["policies"]),
        (&after["activeProviderIds"], &before["activeProviderIds"]),
        (
            &after["providers"]["future-cli"],
            &before["providers"]["future-cli"],
        ),
        (&after["providers"][CODEX], &before["providers"][CODEX]),
        (
            &after["providers"][CLAUDE][2],
            &before["providers"][CLAUDE][2],
        ),
    ] {
        assert!(left == right, "untouched configuration was modified");
    }
    assert_eq!(after["providers"][CLAUDE][1]["legacyProvider"]["keep"], 7);
    let written = String::from_utf8(file(&root))?;
    let numeric = "\"nested\": {\n            \"2\": 1,\n            \"10\": 0.000001,\n            \"4294967294\": 9007199254740992,\n            \"z\": 0,\n            \"4294967295\": 1e+21,\n            \"01\": 1e-7";
    assert!(
        written.contains(numeric),
        "integer index order or number format differs"
    );
    assert!(written.contains("\"2\": 3,\n          \"10\": 2,\n          \"b\": 1"));
    Ok(())
}

#[test]
fn endpoint_sentinel_and_key_rules_keep_failures_off_disk() -> Result<()> {
    let temp = temp();
    let root = root(&temp);
    let store = store(&root);
    for (endpoint, expected) in [
        (
            " HTTPS://EXAMPLE.INVALID:443/base/ ",
            "https://example.invalid/base",
        ),
        (
            "http://example.invalid:080/a//",
            "http://example.invalid/a/",
        ),
        (
            "https://example.invalid:8443/?q=/",
            "https://example.invalid:8443/?q=",
        ),
        (
            "https://example.invalid/path/#fragment/",
            "https://example.invalid/path/#fragment",
        ),
        (
            "https://example.invalid/?q= 'x'#a b",
            "https://example.invalid/?q=%20%27x%27#a%20b",
        ),
        (
            "https://BÜCHER.invalid\\a\\..\\b/",
            "https://xn--bcher-kva.invalid/b",
        ),
        ("https://127.1:443/%2E/path", "https://127.0.0.1/path"),
        ("https://:@example.invalid", "https://example.invalid"),
    ] {
        let view = store.upsert(&json!({
            "kind": "api-key", "cli": CLAUDE, "name": "\u{feff} Test \u{feff}",
            "endpoint": endpoint, "model": " __cli_default__ ", "ignored": true
        }))?;
        assert_eq!(view["name"], "Test");
        assert_eq!(view["model"], "CLI 默认");
        assert_eq!(view["endpoint"], expected);
        assert_eq!(view["hasApiKey"], false);
        assert!(view.get("kind").is_none());
        let disk = state(&root);
        let last = disk["providers"][CLAUDE]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert_eq!(last["model"], "");
        assert!(last.get("kind").is_none() && last.get("ignored").is_none());
    }

    let mut input = api();
    input["apiKey"] = json!(format!(" {KEY} "));
    let created = store.upsert(&input)?;
    input["id"] = created["id"].clone();
    input["apiKey"] = json!("  ");
    input["endpoint"] = json!(" HTTPS://EXAMPLE.INVALID:443/base/ ");
    assert_public(&store.upsert(&input)?);
    assert!(
        state(&root)["providers"][CLAUDE]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["apiKey"]
            == KEY
    );
    let before = file(&root);
    input["endpoint"] = json!("https://example.invalid/updated");
    rejected_without_write(
        &root,
        store.upsert(&input),
        "Endpoint changed: enter the API key for the new service",
        &before,
    );
    for key in [
        format!("{KEY} x"),
        format!("{KEY}中"),
        format!("{KEY}\u{7f}"),
        format!("{KEY}\nx"),
    ] {
        input["apiKey"] = json!(key);
        rejected_without_write(
            &root,
            store.upsert(&input),
            "API Key contains invalid characters",
            &before,
        );
    }
    input["apiKey"] = json!(OTHER_KEY);
    assert_public(&store.upsert(&input)?);
    assert!(
        state(&root)["providers"][CLAUDE]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["apiKey"]
            == OTHER_KEY
    );

    let before = file(&root);
    for endpoint in [
        "ftp://example.invalid".to_owned(),
        "/relative".into(),
        format!("https://{KEY}:secret@example.invalid"),
        format!("https://:{KEY}@example.invalid"),
    ] {
        input["endpoint"] = json!(endpoint);
        rejected_without_write(
            &root,
            store.upsert(&input),
            "API 地址需要使用有效的 HTTP 或 HTTPS 地址",
            &before,
        );
    }
    input["endpoint"] = json!("https://example.invalid");
    input["model"] = json!("   ");
    rejected_without_write(&root, store.upsert(&input), "默认模型不能为空", &before);
    input["name"] = json!("\u{feff}");
    rejected_without_write(&root, store.upsert(&input), "供应商名称不能为空", &before);
    Ok(())
}

#[test]
fn fable_mappings_round_trip_and_clear_for_api_and_subscription() -> Result<()> {
    let temp = temp();
    let root = root(&temp);
    let config = store(&root);
    let mut api = api();
    api["apiKey"] = json!(KEY);
    api["modelMapping"] = json!({"opus": "old-opus", "sonnet": "old-sonnet", "haiku": "old-haiku"});
    let legacy_api = config.upsert(&api)?;
    let mut subscription_input = subscription("codex");
    subscription_input["subscription"]["modelMetadata"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "fable-special", "supportedEfforts": ["low"]}));
    let legacy_subscription = config.adopt_subscription(&subscription_input)?;
    assert!(legacy_api["modelMapping"].get("fable").is_none());
    assert!(legacy_subscription["modelMapping"].get("fable").is_none());

    api["id"] = legacy_api["id"].clone();
    api["modelMapping"]["fable"] = json!(" fable-special ");
    api["effortMapping"] = json!({"fable": "xhigh"});
    let mut edit = json!({
        "id": legacy_subscription["id"], "cli": CLAUDE, "kind": "subscription",
        "name": "Existing subscription", "modelMapping": legacy_subscription["modelMapping"],
        "effortMapping": {"fable": "high"}
    });
    edit["modelMapping"]["fable"] = json!("fable-special");
    assert!(config.upsert(&edit).is_err());
    edit["effortMapping"]["fable"] = json!("low");
    for (input, effort) in [(&mut api, "xhigh"), (&mut edit, "low")] {
        let saved = config.upsert(input)?;
        let disk = state(&root);
        let stored = disk["providers"][CLAUDE]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == saved["id"])
            .unwrap();
        for row in [&saved, stored] {
            assert_eq!(row["modelMapping"]["fable"], "fable-special");
            assert_eq!(row["effortMapping"]["fable"], effort);
        }
        input["modelMapping"]["fable"] = json!("");
        input["effortMapping"] = json!({});
        let cleared = config.upsert(input)?;
        assert!(cleared["modelMapping"].get("fable").is_none());
        assert!(cleared["effortMapping"].get("fable").is_none());
    }
    Ok(())
}

#[test]
fn minimax_metadata_fills_missing_windows_on_save_and_snapshot() -> Result<()> {
    let temp = temp();
    let root = root(&temp);
    let store = store(&root);
    let mut input = api();
    input["apiKey"] = json!(KEY);
    input["modelMetadata"] = json!([
        {"id": "MiniMax-M3", "displayName": "MiniMax M3"},
        {"id": "MiniMax-M2.7", "contextWindow": 196_000},
        {"id": "MiniMax-Text-01"}
    ]);
    let view = store.upsert(&input)?;
    let expected = json!([
        {"id": "MiniMax-M2.7", "contextWindow": 196_000},
        {"id": "MiniMax-M3", "displayName": "MiniMax M3", "contextWindow": 1_000_000},
        {"id": "MiniMax-Text-01"}
    ]);
    assert_eq!(view["modelMetadata"], expected);

    let mut legacy = state(&root);
    let rows = legacy["providers"][CLAUDE].as_array_mut().unwrap();
    let provider = rows.iter_mut().find(|row| row["id"] == view["id"]).unwrap();
    provider["modelMetadata"] = input["modelMetadata"].clone();
    edit_disk(&root, &legacy)?;
    let before = file(&root);
    let snapshot = store.snapshot()?;
    let rows = snapshot["providers"][CLAUDE].as_array().unwrap();
    let provider = rows.iter().find(|row| row["id"] == view["id"]).unwrap();
    assert_eq!(provider["modelMetadata"], expected);
    assert_eq!(file(&root), before);
    Ok(())
}

#[test]
fn model_directory_and_role_settings_follow_whitelists_and_replacement_rules() -> Result<()> {
    let temp = temp();
    let root = root(&temp);
    let store = store(&root);
    let mut input = api();
    input["apiKey"] = json!(KEY);
    input["modelMapping"] = json!({ "haiku": "  z  ", "unknown": "discard", "opus": "a" });
    input["reasoningEffort"] = json!("max");
    input["effortMapping"] = json!({ "haiku": "follow", "opus": "xhigh" });
    input["modelMetadata"] = json!([
        {"id": "z"}, {"id": "a"}, {"id": "a", "displayName": " detail ",
            "contextWindow": 9007199254740991_u64, "maxContextWindow": 3.0, "maxOutputTokens": 0,
            "supportedEfforts": ["max", "follow", "low", "max", 1], "extra": KEY},
        {"id": "a", "maxOutputTokens": 10}, {"id": "invalid\u{85}"},
        {"id": " token ", "displayName": "bad\u{9f}", "contextWindow": 9007199254740992_u64,
            "maxContextWindow": -4, "maxOutputTokens": 3.4},
        {"id": "   "}, {"id": "𐀀"}, {"id": "\u{e000}"}, {"id": "😀".repeat(121)}, null
    ]);
    let view = store.upsert(&input)?;
    assert_public(&view);
    let metadata = json!([
        {"id": " token "},
        {"id": "a", "displayName": " detail ", "contextWindow": 9007199254740991_u64,
            "maxContextWindow": 3, "supportedEfforts": ["max", "low"]},
        {"id": "z"}, {"id": "𐀀"}, {"id": "\u{e000}"}
    ]);
    assert_eq!(view["modelMetadata"], metadata);
    assert_eq!(
        view["modelMapping"],
        json!({ "opus": "a", "sonnet": "", "haiku": "z" })
    );
    assert_eq!(view["reasoningEffort"], "max");
    assert_eq!(
        view["effortMapping"],
        json!({ "haiku": "follow", "opus": "xhigh" })
    );
    input = api();
    input["id"] = view["id"].clone();
    assert_eq!(store.upsert(&input)?["modelMetadata"], metadata);
    input["modelMetadata"] = json!(false);
    assert_eq!(store.upsert(&input)?["modelMetadata"], metadata);
    input["apiKey"] = json!(OTHER_KEY);
    assert!(store.upsert(&input)?.get("modelMetadata").is_none());
    input["modelMetadata"] = json!([]);
    assert_eq!(store.upsert(&input)?["modelMetadata"], json!([]));
    input["modelMetadata"] = json!([{"id":"fresh"}]);
    input["modelMapping"] = json!({});
    input["effortMapping"] = json!({});
    let view = store.upsert(&input)?;
    assert_eq!(view["modelMetadata"], json!([{"id":"fresh"}]));
    assert_eq!(
        view["modelMapping"],
        json!({"opus":"", "sonnet":"", "haiku":""})
    );
    assert_eq!(view["effortMapping"], json!({}));
    input["modelMetadata"] = Value::Array(
        (0..1510)
            .rev()
            .map(|id| json!({"id": format!("{id:04}")}))
            .collect(),
    );
    let view = store.upsert(&input)?;
    let limited = view["modelMetadata"].as_array().unwrap();
    assert_eq!(limited.len(), 1500);
    assert_eq!(limited[0]["id"], "0000");
    assert_eq!(limited[1499]["id"], "1499");
    let before = file(&root);
    for (key, bad, expected) in [
        ("reasoningEffort", json!("HIGH"), "Invalid reasoning effort"),
        (
            "effortMapping",
            json!({"wrong":"max"}),
            "Invalid role reasoning effort",
        ),
        (
            "effortMapping",
            json!({"opus":"default"}),
            "Invalid role reasoning effort",
        ),
        ("effortMapping", json!([]), "Invalid role reasoning effort"),
        (
            "effortMapping",
            json!(null),
            "Invalid role reasoning effort",
        ),
        (
            "modelMapping",
            json!({"opus": null}),
            "Invalid model mapping",
        ),
    ] {
        let mut invalid = api();
        invalid[key] = bad;
        rejected_without_write(&root, store.upsert(&invalid), expected, &before);
    }
    Ok(())
}

#[test]
fn reads_fallback_and_repairs_v1_only_in_memory_until_mutation() -> Result<()> {
    let temp = temp();
    let root = root(&temp);
    let store = ProviderConfigStore::new(&root, ProviderConfigLocale::En);
    fs::create_dir_all(&root)?;
    for value in [
        json!("legacy"),
        json!({}),
        json!({"version": "1", "providers": {}, "activeProviderIds": {}}),
        json!({"version": 2, "revision": 40, "providers": {}, "activeProviderIds": {}}),
        json!({"version": 1, "providers": false, "activeProviderIds": {}}),
        json!({"version": 1, "providers": {}, "activeProviderIds": ""}),
    ] {
        edit_disk(&root, &value)?;
        let original = file(&root);
        let view = store.snapshot()?;
        assert_eq!(view["revision"], 1);
        assert_eq!(view["providers"][CODEX][0]["name"], "OpenAI (official)");
        assert!(file(&root) == original);
    }
    let from_default = store.set_active(CODEX, "openai-official")?;
    assert_eq!(from_default["revision"], 2);
    assert_eq!(state(&root)["version"], 1);

    let row = json!({ "id": "same", "cli": CLAUDE, "name": "Original", "endpoint": "https://example.invalid", "model": "", "modelMetadata": {"legacy": true} });
    let mut twin = row.clone();
    twin["name"] = json!("Second row");
    twin["modelMetadata"] = json!([{"id": "b", "discard": true}, {"id": "a"}]);
    let legacy = json!({
        "version": 1.0, "revision": 14, "legacyRoot": ["preserve"],
        "providers": { CLAUDE: [row, twin], CODEX: [] },
        "activeProviderIds": { CLAUDE: "gone", CODEX: "gone" },
        "policies": { "untouched": {"x": 1} }
    });
    edit_disk(&root, &legacy)?;
    let original = file(&root);
    let view = store.snapshot()?;
    assert_eq!(view["revision"], 14);
    assert_eq!(
        view["activeProviderIds"],
        json!({CLAUDE: "same", CODEX: "openai-official"})
    );
    assert!(view["providers"][CLAUDE][0].get("modelMetadata").is_none());
    assert_eq!(
        view["providers"][CLAUDE][1]["modelMetadata"],
        json!([{"id":"a"},{"id":"b"}])
    );
    assert!(file(&root) == original);
    let mut input = api();
    input["id"] = json!("same");
    store.upsert(&input)?;
    let disk = state(&root);
    assert_eq!(disk["revision"], 15);
    assert_eq!(disk["legacyRoot"], legacy["legacyRoot"]);
    assert_eq!(disk["policies"], legacy["policies"]);
    assert_eq!(disk["providers"][CLAUDE].as_array().unwrap().len(), 2);
    assert_eq!(disk["providers"][CLAUDE][0]["name"], "Test provider");
    assert_eq!(disk["providers"][CLAUDE][1]["name"], "Second row");
    assert!(disk["providers"][CLAUDE][0].get("modelMetadata").is_none());
    Ok(())
}

#[test]
fn increments_same_active_and_enforces_delete_order_and_subscription_boundary() -> Result<()> {
    let temp = temp();
    let root = root(&temp);
    let store = store(&root);

    let first = store.set_active(CLAUDE, OFFICIAL)?;
    assert_eq!(first["revision"], 2);
    let mut official = api();
    official["id"] = json!(OFFICIAL);
    official["apiKey"] = json!(KEY);
    let edited = store.upsert(&official)?;
    assert_public(&edited);
    assert_eq!(edited["id"], OFFICIAL);
    assert_eq!(edited["name"], "Test provider");
    assert_eq!(edited["endpoint"], "https://example.invalid/base");
    assert_eq!(edited["builtIn"], true);
    assert_revision(&store, 3)?;
    let before = file(&root);
    rejected_without_write(
        &root,
        store.delete(CLAUDE, "missing"),
        "供应商配置不存在",
        &before,
    );
    rejected_without_write(
        &root,
        store.delete(CLAUDE, OFFICIAL),
        "使用中的供应商需要先切换后再删除",
        &before,
    );
    rejected_without_write(
        &root,
        store.set_active(CLAUDE, "missing"),
        "供应商配置不存在",
        &before,
    );
    rejected_without_write(
        &root,
        store.upsert(&json!({"kind":"subscription"})),
        "Subscription requires a completed sign-in",
        &before,
    );
    official["id"] = json!("ANTHROPIC-OFFICIAL");
    rejected_without_write(&root, store.upsert(&official), "供应商配置不存在", &before);
    official["id"] = json!(OFFICIAL);
    official["cli"] = json!(CODEX);
    rejected_without_write(&root, store.upsert(&official), "供应商配置不存在", &before);
    assert_revision(&store, 3)?;

    let api_view = store.upsert(&api())?;
    let api_id = api_view["id"].as_str().unwrap();
    assert_eq!(
        Uuid::parse_str(api_id)?.get_version(),
        Some(uuid::Version::Random)
    );
    let adopted = store.adopt_subscription(&subscription("codex"))?;
    let sub_id = adopted["id"].as_str().unwrap();
    assert_eq!(store.set_active(CLAUDE, api_id)?["revision"], 6);
    assert_eq!(store.set_active(CLAUDE, api_id)?["revision"], 7);
    let before = file(&root);
    rejected_without_write(
        &root,
        store.delete(CLAUDE, OFFICIAL),
        "官方供应商配置保留为默认入口",
        &before,
    );
    rejected_without_write(
        &root,
        store.delete(CLAUDE, api_id),
        "使用中的供应商需要先切换后再删除",
        &before,
    );
    let mut input = api();
    input["id"] = json!(sub_id);
    rejected_without_write(
        &root,
        store.upsert(&input),
        "Cannot change a subscription into an API key provider",
        &before,
    );
    assert_eq!(store.delete(CLAUDE, sub_id)?["revision"], 8);
    assert_eq!(store.set_active(CLAUDE, OFFICIAL)?["revision"], 9);
    assert_eq!(store.delete(CLAUDE, api_id)?["revision"], 10);
    assert_revision(&store, 10)?;
    Ok(())
}

#[test]
fn context_mode_save_keeps_other_preferences_and_rolls_back_both_writes() -> Result<()> {
    let temp = temp();
    let root = root(&temp);
    let store = store(&root);
    let mut db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch(
        "PRAGMA foreign_keys = ON;
         CREATE TABLE preferences (key TEXT PRIMARY KEY, value_json TEXT NOT NULL, updated_at INTEGER);
         CREATE TABLE parent (id INTEGER PRIMARY KEY);
         CREATE TABLE child (id INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED);",
    )?;
    let prior_preferences = json!({
        "contextWindows": {"another-provider": "default"},
        "compaction": {"mode": "follow", "effort": "follow"},
        "claudeRoleAssignments": {},
        "otherField": true,
    });
    db.execute(
        "INSERT INTO preferences VALUES ('agent.modelPreferences', ?, 1)",
        [prior_preferences.to_string()],
    )?;
    let prefs = |db: &rusqlite::Connection| -> Result<Value> {
        let raw: String = db.query_row(
            "SELECT value_json FROM preferences WHERE key = 'agent.modelPreferences'",
            [],
            |row| row.get(0),
        )?;
        Ok(serde_json::from_str(&raw)?)
    };
    let mut input = api();
    input["contextWindowMode"] = json!("512k");

    db.execute_batch(
        "CREATE TRIGGER reject_commit AFTER UPDATE ON preferences
         BEGIN INSERT INTO child VALUES (1); END;",
    )?;
    assert!(
        store
            .upsert_with_context_window(&mut db, &input, 2)
            .is_err()
    );
    assert!(!root.join(FILE).exists());
    assert_eq!(prefs(&db)?, prior_preferences);
    let existing = store.upsert(&api())?;
    let before = file(&root);
    input["id"] = existing["id"].clone();
    input["name"] = json!("Draft");
    assert!(
        store
            .upsert_with_context_window(&mut db, &input, 2)
            .is_err()
    );
    assert_eq!(file(&root), before);
    assert_eq!(prefs(&db)?, prior_preferences);
    db.execute_batch("DROP TRIGGER reject_commit")?;

    fs::create_dir(root.join(TEMP))?;
    assert!(
        store
            .upsert_with_context_window(&mut db, &input, 2)
            .is_err()
    );
    assert_eq!(file(&root), before);
    assert_eq!(prefs(&db)?, prior_preferences);
    fs::remove_dir(root.join(TEMP))?;

    let result = store.upsert_with_context_window(&mut db, &input, 2)?;
    assert_eq!(result["contextWindowMode"], "512k");
    assert_eq!(result["name"], "Draft");
    let mut expected = prior_preferences;
    expected["contextWindows"][existing["id"].as_str().unwrap()] = json!("512k");
    assert_eq!(prefs(&db)?, expected);
    assert!(state(&root)["providers"][CLAUDE][1]["contextWindowMode"].is_null());
    Ok(())
}

#[test]
fn old_revision_values_follow_javascript_addition_without_read_repair() -> Result<()> {
    let temp = temp();
    let root = root(&temp);
    let store = store(&root);
    for (initial, next) in [
        (None, Value::Null),
        (Some(Value::Null), json!(1)),
        (Some(json!("45")), json!("451")),
        (Some(json!(true)), json!(2)),
        (Some(json!(false)), json!(1)),
        (Some(json!(2.5)), json!(3.5)),
        (
            Some(json!([2, null, {"legacy":true}])),
            json!("2,,[object Object]1"),
        ),
        (Some(json!({"legacy":true})), json!("[object Object]1")),
        (
            Some(json!(9007199254740992_u64)),
            json!(9007199254740992_u64),
        ),
    ] {
        let mut document = json!({"version": 1, "providers": {}, "activeProviderIds": {}});
        if let Some(revision) = &initial {
            document["revision"] = revision.clone();
        }
        edit_disk(&root, &document)?;
        assert_eq!(store.snapshot()?.get("revision"), initial.as_ref());
        assert_eq!(store.set_active(CLAUDE, OFFICIAL)?["revision"], next);
        assert_eq!(state(&root)["revision"], next);
    }
    Ok(())
}

#[test]
fn subscription_adoption_preserves_identity_and_policy_and_filters_new_fields() -> Result<()> {
    let temp = temp();
    let root = root(&temp);
    let times = AtomicUsize::new(0);
    let store = ProviderConfigStore::with_sources(
        &root,
        ProviderConfigLocale::ZhCn,
        Uuid::new_v4,
        move || {
            assert_eq!(times.fetch_add(1, Ordering::Relaxed), 0);
            UNIX_EPOCH + Duration::from_millis(951_827_696_789)
        },
    );
    let mut input = subscription("antigravity");
    assert_eq!(
        store.adopt_subscription(&input).unwrap_err().to_string(),
        "Antigravity risk confirmation is required"
    );
    assert!(!root.exists());
    store.confirm_antigravity_risk()?;
    assert_eq!(
        state(&root)["policies"]["antigravityRiskAcceptedAt"],
        "2000-02-29T12:34:56.789Z"
    );
    store.confirm_antigravity_risk()?;
    assert_revision(&store, 3)?;
    let new = store.adopt_subscription(&input)?;
    assert_public(&new);
    assert_eq!(new["kind"], "subscription");
    assert_eq!(new["model"], "demo-sub");
    assert!(
        !new["subscription"]["account"]
            .as_object()
            .unwrap()
            .contains_key("reason")
    );
    assert!(
        !new["subscription"]["modelMetadata"][0]
            .as_object()
            .unwrap()
            .contains_key("resolvedModel")
    );
    assert_eq!(store.snapshot()?["activeProviderIds"][CLAUDE], OFFICIAL);
    let mut external = state(&root);
    external["providers"][CLAUDE][1]["legacyRow"] = json!(true);
    external["providers"][CLAUDE][1]["subscription"]["legacySibling"] = json!({"preserve":true});
    external["providers"][CLAUDE][1]["apiKey"] = json!(KEY);
    edit_disk(&root, &external)?;
    let before = file(&root);

    input["id"] = json!("different");
    rejected_without_write(
        &root,
        store.adopt_subscription(&input),
        "Subscription identity does not match",
        &before,
    );
    input["id"] = new["id"].clone();
    input["subscription"]["credentialRef"]["name"] = json!(format!("../{CREDENTIAL}"));
    rejected_without_write(
        &root,
        store.adopt_subscription(&input),
        "Invalid credential reference",
        &before,
    );
    input["subscription"]["credentialRef"]["name"] = json!(CREDENTIAL);
    input["modelMapping"]["sonnet"] = json!("unlisted");
    rejected_without_write(
        &root,
        store.adopt_subscription(&input),
        "Selected model is not available",
        &before,
    );
    input["modelMapping"]["sonnet"] = json!("demo-sub");
    input["name"] = json!(" Renewed ");
    input["subscription"]["credentialRef"]["authIndex"] = json!("mock-index");
    let changed = store.adopt_subscription(&input)?;
    assert_public(&changed);
    assert_eq!(new["id"], changed["id"]);
    assert_eq!(changed["name"], "Renewed");
    assert_eq!(changed["hasApiKey"], false);
    let disk = state(&root);
    assert_eq!(disk["revision"], 5);
    assert_eq!(disk["providers"][CLAUDE][1]["legacyRow"], true);
    assert_eq!(
        disk["providers"][CLAUDE][1]["subscription"]["legacySibling"],
        json!({"preserve": true})
    );
    assert_eq!(
        disk["providers"][CLAUDE][1]["subscription"]["credentialRef"]["authIndex"],
        "mock-index"
    );
    assert!(disk["providers"][CLAUDE][1].get("apiKey").is_none());
    Ok(())
}

#[test]
fn malformed_json_null_and_io_errors_do_not_cover_saved_data() -> Result<()> {
    let temp = temp();
    let root = root(&temp);
    let store = store(&root);
    fs::create_dir_all(&root)?;
    let path = root.join(FILE);
    for (contents, expected) in [
        (
            format!("{{\"{KEY}\""),
            "Invalid provider configuration JSON",
        ),
        ("null".into(), "Provider configuration is null"),
        ("\u{feff}{}".into(), "Invalid provider configuration JSON"),
        (
            r#"{"version":1,"activeProviderIds":{},"providers":{"claude-code":[null]}}"#.into(),
            "Invalid provider configuration row",
        ),
    ] {
        fs::write(&path, &contents)?;
        assert_eq!(store.snapshot().unwrap_err().to_string(), expected);
        rejected_without_write(&root, store.upsert(&api()), expected, contents.as_bytes());
    }
    fs::remove_file(&path)?;
    fs::create_dir(&path)?;
    assert!(store.upsert(&api()).is_err());
    assert!(path.is_dir() && !root.join(TEMP).exists());
    fs::remove_dir(&path)?;

    store.upsert(&api())?;
    let before = file(&root);
    let temporary = root.join(TEMP);
    fs::create_dir(&temporary)?;
    let sentinel = temporary.join("keep");
    fs::write(&sentinel, b"untouched")?;
    let error = store.upsert(&api()).unwrap_err();
    assert_redacted(&format!("{error:?}"));
    assert_eq!(error.to_string(), "Could not write provider configuration");
    assert!(file(&root) == before);
    assert_eq!(fs::read(&sentinel)?, b"untouched");
    fs::remove_dir_all(&temporary)?;
    fs::write(&temporary, b"abandoned scratch bytes")?;
    store.upsert(&api())?;
    assert!(!temporary.exists());
    assert_revision(&store, 3)?;
    Ok(())
}

#[test]
fn same_instance_serializes_writes_and_recovers_from_rejected_calls() -> Result<()> {
    let temp = temp();
    let root = root(&temp);
    let store = store(&root);
    std::thread::scope(|scope| {
        for index in 0..8 {
            let store = &store;
            scope.spawn(move || {
                let mut input = api();
                input["name"] = json!(format!("row-{index}"));
                store.upsert(&input).unwrap();
            });
        }
        let store = &store;
        scope.spawn(move || assert!(store.upsert(&json!({"kind":"subscription"})).is_err()));
    });
    let view = store.snapshot()?;
    assert_eq!(view["revision"], 9);
    let rows = view["providers"][CLAUDE].as_array().unwrap();
    assert_eq!(rows.len(), 9);
    assert!(!root.join(TEMP).exists());
    Ok(())
}

#[test]
fn shared_agent_row_keeps_four_choices_and_protects_references() -> Result<()> {
    use matou_native_core::provider_config::{AgentChoice, AgentTarget};
    let dir = temp();
    let root = root(&dir);
    let clients = [
        ("claude-code", "anthropic-messages"),
        ("antigravity", "gemini"),
        ("codex", "openai-responses"),
        ("dsh", "openai-completions"),
    ];
    let mut input = json!({"cli":"codex","name":"Shared","model":"legacy","endpoint":"https://example.invalid/v1","apiKey":"isolated-test-key"});
    for (agent, protocol) in clients {
        input["agentCatalogs"][agent] =
            json!({"protocol":protocol,"models":[{"id":agent,"contextWindow":64000}]});
    }
    let saved = store(&root).upsert(&input)?;
    let id = saved["id"].as_str().unwrap();
    let choice = |agent: &str| AgentChoice {
        target: AgentTarget {
            source: "codex".into(),
            provider_id: id.into(),
            model: agent.into(),
        },
        effort: None,
        context_window: None,
        compaction_effort: None,
        compact_at: None,
        compaction: None,
    };
    for (i, (agent, _)) in clients.iter().enumerate() {
        store(&root).save_agent_choice(agent, false, Some(&choice(agent)))?;
        let mut draft = choice(agent);
        draft.context_window = Some(10000 + i as u64);
        draft.compact_at = Some(70 + i as u8);
        store(&root).save_agent_choice(agent, true, Some(&draft))?;
    }
    let mut persisted = state(&root);
    persisted["agentSettings"]["codex"]["draft"]["future"] = "private-field".into();
    persisted["agentSettings"]["antigravity"]["default"]["future"] = true.into();
    persisted["legacyExtra"] = json!([1, 2, 3]);
    edit_disk(&root, &persisted)?;
    let snapshot = store(&root).snapshot()?;
    for (i, (agent, _)) in clients.iter().enumerate() {
        assert_eq!(
            store(&root).agent_default(agent)?.unwrap().target,
            choice(agent).target
        );
        assert_eq!(
            snapshot["agentSettings"][agent]["draft"]["contextWindow"],
            10000 + i
        );
    }
    assert!(!snapshot.to_string().contains("isolated-test-key"));
    assert!(!snapshot.to_string().contains("private-field"));
    assert_eq!(
        persisted.to_string().matches("isolated-test-key").count(),
        1
    );
    let mut changed = choice("codex");
    changed.effort = Some("high".into());
    store(&root).save_agent_choice("codex", true, Some(&changed))?;
    let edited = state(&root);
    assert_eq!(
        edited["agentSettings"]["codex"]["draft"]["future"],
        "private-field"
    );
    assert_eq!(
        edited["agentSettings"]["antigravity"],
        persisted["agentSettings"]["antigravity"]
    );
    assert_eq!(edited["legacyExtra"], persisted["legacyExtra"]);
    assert_eq!(edited["activeProviderIds"], persisted["activeProviderIds"]);
    assert!(
        store(&root)
            .save_agent_choice("dsh", false, Some(&changed))
            .is_err()
    );
    input["id"] = json!(id);
    input["agentCatalogs"]["codex"]["models"] = json!([]);
    assert!(store(&root).upsert(&input).is_err());
    input["agentCatalogs"] = json!({"antigravity":{"protocol":"openai-responses","models":[]}});
    assert!(store(&root).upsert(&input).is_err());
    input.as_object_mut().unwrap().remove("agentCatalogs");
    input["endpoint"] = json!("https://other.invalid");
    assert!(store(&root).upsert(&input).is_err());
    assert_eq!(state(&root), edited);
    for (agent, _) in clients {
        store(&root).save_agent_choice(agent, false, None)?;
        if agent != "codex" {
            store(&root).save_agent_choice(agent, true, None)?;
        }
    }
    assert!(store(&root).delete("codex", id).is_err());
    store(&root).save_agent_choice("codex", true, None)?;
    input.as_object_mut().unwrap().remove("apiKey");
    assert!(store(&root).upsert(&input).is_err());
    store(&root).delete("codex", id)?;
    Ok(())
}

#[test]
fn shared_catalog_editor_rejects_stale_or_unusable_choices_and_keeps_bindings() -> Result<()> {
    use matou_native_core::provider_config::{AgentChoice, AgentTarget};
    let dir = temp();
    let root = root(&dir);
    let db = store(&root);
    let row = db.upsert(
        &json!({"cli":"claude-code","name":"Shared","apiKey":"test-only",
        "model":"legacy","endpoint":"https://example.invalid/v1"}),
    )?;
    let id = row["id"].as_str().unwrap();
    let mut patch = json!({"cli":"claude-code","id":id,"revision":db.snapshot()?["revision"],
        "agentCatalogs":{"codex":{"protocol":"openai-responses","models":[{"id":"one","contextWindow":8000}]}}});
    let view = db.patch_agent_catalog(&patch)?;
    assert!(!view.to_string().contains("test-only"));
    assert!(db.patch_agent_catalog(&patch).is_err());
    let mut choice = AgentChoice {
        target: AgentTarget {
            source: "claude-code".into(),
            provider_id: id.into(),
            model: "one".into(),
        },
        effort: Some("high".into()),
        context_window: Some(6000),
        compaction_effort: None,
        compact_at: None,
        compaction: None,
    };
    db.edit_agent_choice("codex", true, Some(&choice))?;
    assert!(db.agent_default("codex")?.is_none());
    let saved = db.edit_agent_choice("codex", false, Some(&choice))?;
    assert!(saved["agentSettings"]["codex"]["draft"].is_null());
    let mut binding = db.agent_default("codex")?.unwrap().binding();
    assert!(db.agent_launch("codex", Some(&json!({})))?.is_none());
    assert!(db.agent_launch("dsh", Some(&binding)).is_err());
    patch["revision"] = saved["revision"].clone();
    patch["agentCatalogs"]["codex"]["models"] = json!([]);
    assert!(db.patch_agent_catalog(&patch).is_err());
    choice.compact_at = Some(75);
    assert!(db.edit_agent_choice("codex", true, Some(&choice)).is_err());
    choice.compact_at = None;
    choice.effort = Some("max".into());
    assert!(db.edit_agent_choice("codex", false, Some(&choice)).is_err());
    db.edit_agent_choice("codex", false, None)?;
    assert_eq!(
        db.agent_launch("codex", Some(&binding))?
            .unwrap()
            .context_window,
        Some(6000)
    );
    binding["agentEndpointHash"] = "changed".into();
    assert!(db.agent_launch("codex", Some(&binding)).is_err());
    binding.as_object_mut().unwrap().remove("providerConfigId");
    assert!(db.agent_launch("codex", Some(&binding)).is_err());
    Ok(())
}

#[test]
fn dsh_compaction_rejects_inactive_ambiguous_or_overridden_plugins() -> Result<()> {
    use matou_native_core::provider_config::dsh_summary_config;
    let plugin = "- id: compaction-basic\n  name: '@deepseek-ai/dsh-compaction-basic'\n";
    let apply = |dump: &str| dsh_summary_config(dump, "p1", "a", 128000, "p2", "b", 128000);
    assert_eq!(apply(plugin)?["summarizationModel"], "b");
    assert!(apply("").is_err());
    assert!(apply(&plugin.repeat(2)).is_err());
    assert!(apply(&format!("{plugin}  disabled: true")).is_err());
    assert!(apply(&format!("{plugin}  config: !!js getConfig()")).is_err());
    assert!(apply(&format!("{plugin}  config:\n    modelPolicies:\n      - provider: p1\n        model: a\n        summarizationProvider: p3\n        summarizationModel: c")).is_err());
    assert!(dsh_summary_config(plugin, "p1", "a", 64000, "p2", "b", 128000).is_err());
    Ok(())
}

#[test]
fn agent_menu_separates_original_and_default_and_withholds_invalid_routes() -> Result<()> {
    use matou_native_core::provider_config::{AgentChoice, AgentTarget, claude_reference};
    let dir = temp();
    let root = root(&dir);
    let db = store(&root);
    let mut row = json!({"cli":"codex","name":"Original","model":"legacy",
        "apiKey":"fixture-private","endpoint":"https://original.invalid/v1",
        "agentCatalogs":{"claude-code":{"protocol":"anthropic-messages","models":[{"id":"first","contextWindow":64000}]},
        "antigravity":{"protocol":"gemini","models":[{"id":"managed","contextWindow":32000}]}}});
    let original = db.upsert(&row)?;
    let id = original["id"].as_str().unwrap();
    row["name"] = json!("Next");
    row["endpoint"] = json!("https://next.invalid/v1");
    let next = db.upsert(&row)?;
    let choice = AgentChoice {
        target: AgentTarget {
            source: "codex".into(),
            provider_id: next["id"].as_str().unwrap().into(),
            model: "managed".into(),
        },
        effort: None,
        context_window: None,
        compaction_effort: None,
        compact_at: None,
        compaction: None,
    };
    db.edit_agent_choice("antigravity", false, Some(&choice))?;
    let binding = json!({"providerSource":"codex","providerConfigId":id});
    let menu = db.agent_model_menu("antigravity", &binding)?;
    assert_eq!(menu["currentName"], "Original");
    assert_eq!(menu["defaultName"], "Next");
    assert_eq!(menu["groups"].as_array().unwrap().len(), 2);
    assert!(!menu.to_string().contains("fixture-private"));
    let claude = db.agent_model_menu(
        "claude-code",
        &json!({"providerConfigId":claude_reference("codex",id)}),
    )?;
    assert_eq!(claude["currentName"], "Original");
    assert_eq!(claude["groups"][0]["models"][0]["id"], "first");
    let mut persisted = state(&root);
    let invalid = persisted["providers"]["codex"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|p| p["id"] == next["id"])
        .unwrap();
    invalid["endpoint"] = json!("https://next.invalid/v1?secret=fixture-private");
    edit_disk(&root, &persisted)?;
    let menu = db.agent_model_menu("antigravity", &binding)?;
    let group = menu["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["providerId"] == next["id"])
        .unwrap();
    assert!(group["endpoint"].is_null());
    assert!(group["models"][0]["contextWindow"].is_null());
    assert!(!menu.to_string().contains("fixture-private"));
    Ok(())
}

#[test]
fn codex_summary_is_bound_and_cannot_be_redirected() -> Result<()> {
    use matou_native_core::provider_config::{AgentChoice, AgentTarget};
    let dir = temp();
    let root = root(&dir);
    let db = store(&root);
    let add = |model: &str| -> Result<AgentTarget> {
        let row = db.upsert(&json!({"cli":"codex","name":model,"model":"legacy",
            "apiKey":"synthetic","endpoint":format!("https://{model}.invalid"),
            "agentCatalogs":{"codex":{"protocol":"openai-responses","models":[{"id":model,"contextWindow":256000}]}}}))?;
        Ok(AgentTarget {
            source: "codex".into(),
            provider_id: row["id"].as_str().unwrap().into(),
            model: model.into(),
        })
    };
    let main = add("main")?;
    let summary = add("summary")?;
    let mut choice = AgentChoice {
        target: main,
        effort: None,
        context_window: Some(128000),
        compaction: Some(summary.clone()),
        compaction_effort: Some("low".into()),
        compact_at: None,
    };
    let agent = "codex";
    let direct = db.upsert(&json!({"cli":"codex","name":"Direct","model":"direct-api",
        "apiKey":"synthetic","endpoint":"https://api.openai.com/v1",
        "agentCatalogs":{"codex":{"protocol":"openai-responses","models":[{"id":"direct-api","contextWindow":256000}]}}}))?;
    let mut invalid = choice.clone();
    invalid.compaction = Some(AgentTarget {source:CODEX.into(),provider_id:direct["id"].as_str().unwrap().into(),model:"direct-api".into()});
    assert!(db.edit_agent_choice(agent, false, Some(&invalid)).is_err());
    db.edit_agent_choice(agent, true, Some(&choice))?;
    assert!(db.agent_default(agent)?.is_none());
    assert!(db.delete("codex", &summary.provider_id).is_err());
    db.edit_agent_choice(agent, false, Some(&choice))?;
    let mut binding = store(&root).agent_default(agent)?.unwrap().binding();
    assert!(!binding.to_string().contains("synthetic"));
    let route = db.agent_launch(agent, Some(&binding))?.unwrap();
    let routed = route.compaction.unwrap();
    assert_eq!(routed.target, summary);
    assert_eq!(routed.effort.as_deref(), Some("low"));
    binding["agentCompactionHash"] = json!("changed");
    assert!(db.agent_launch(agent, Some(&binding)).is_err());
    choice.compaction_effort = Some("invalid".into());
    assert!(db.edit_agent_choice(agent, false, Some(&choice)).is_err());
    choice.compaction_effort = None;
    choice.compaction = None;
    db.edit_agent_choice(agent, false, Some(&choice))?;
    assert!(db.agent_default(agent)?.unwrap().compaction.is_none());
    Ok(())
}

#[test]
#[cfg(target_os="macos")]
fn agy_card_window_and_summary_reopen_independently() -> Result<()> {
    use matou_native_core::provider_config::{AgentChoice, AgentTarget};
    let dir = temp();
    let root = root(&dir);
    let db = store(&root);
    let add = |model: &str| -> Result<AgentTarget> {
        let row = db.upsert(&json!({"cli":"codex","name":model,"model":"legacy",
            "apiKey":"synthetic","endpoint":format!("https://{model}.invalid"),
            "agentCatalogs":{"antigravity":{"protocol":"gemini","models":[{"id":model,"contextWindow":256000}]}}}))?;
        Ok(AgentTarget {
            source: "codex".into(),
            provider_id: row["id"].as_str().unwrap().into(),
            model: model.into(),
        })
    };
    let main = add("main")?;
    let summary = add("gemini-4-neon")?;
    let mut choice = AgentChoice {
        target: main,
        effort: None,
        context_window: Some(128000),
        compaction: Some(summary.clone()),
        compaction_effort: Some("low".into()),
        compact_at: None,
    };
    let agent = "antigravity";
    db.edit_agent_choice(agent, true, Some(&choice))?;
    assert!(db.agent_default(agent)?.is_none());
    assert!(db.delete("codex", &summary.provider_id).is_err());
    db.edit_agent_choice(agent, false, Some(&choice))?;
    assert!(db.agy_auto_compaction(&summary)?);
    assert!(!db.agy_auto_compaction(&choice.target)?);
    assert_eq!(db.snapshot()?["agentSettings"][agent]["autoCompaction"], true);
    let mut prior: Value = serde_json::from_slice(&fs::read(root.join(FILE))?)?;
    prior["agentSettings"][agent]["default"].as_object_mut().unwrap().remove("autoCompaction");
    fs::write(root.join(FILE),serde_json::to_vec(&prior)?)?;
    assert!(!store(&root).agy_auto_compaction(&summary)?);
    db.edit_agent_choice(agent, true, Some(&choice))?;
    assert!(!db.agy_auto_compaction(&summary)?);
    db.edit_agent_choice(agent, false, Some(&choice))?;
    assert!(db.agy_auto_compaction(&summary)?);
    let old = store(&root).agent_default(agent)?.unwrap();
    assert_eq!(old.context_window, Some(128000));
    assert_eq!(
        old.compaction.as_ref().unwrap().effort.as_deref(),
        Some("low")
    );
    assert!(db.delete("codex", &summary.provider_id).is_err());
    let binding = old.binding();
    for n in [0, 160000, 512000] {
        choice.context_window = Some(n);
        assert!(db.edit_agent_choice(agent, false, Some(&choice)).is_err());
    }
    choice.context_window = None;
    choice.compaction = None;
    assert!(db.edit_agent_choice(agent, false, Some(&choice)).is_err());
    choice.compaction_effort = None;
    db.edit_agent_choice(agent, false, Some(&choice))?;
    assert!(
        store(&root)
            .agent_default(agent)?
            .unwrap()
            .compaction
            .is_none()
    );
    assert!(!db.agy_auto_compaction(&summary)?);
    let restored = store(&root).agent_launch(agent, Some(&binding))?.unwrap();
    assert_eq!(restored.context_window, Some(128000));
    assert_eq!(restored.compaction.unwrap().target, summary);
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn agy_shared_catalog_merge_is_idempotent_and_conflicts_are_preflighted() -> Result<()> {
    let root = TempDir::new()?;
    let home = root.path().join("home");
    let dir = home.join(".gemini/config");
    fs::create_dir_all(&dir)?;
    let file = dir.join("config.json");
    let db = ProviderConfigStore::new(&root.path().join("data"), ProviderConfigLocale::En)
        .with_agy_profile(&home);
    let add = |name: &str, id: &str, n: u64| {
        db.upsert(&json!({"cli":"codex","name":name,"model":"other",
        "endpoint":"http://127.0.0.1:19001","apiKey":"never-write-this",
        "agentCatalogs":{"antigravity":{"protocol":"gemini","models":[{"id":id,"contextWindow":n}]}}}))
    };
    for bad in [
        "{",
        r#"{"x":{"field":1,"field":2}}"#,
        r#"{"models":{"list":null}}"#,
        r#"{"models":{"list":[{"modelId":"deepseek-chat"}]}}"#,
        r#"{"api_key":"dummy"}"#,
    ] {
        fs::write(&file, bad)?;
        assert!(add("first", "deepseek-chat", 512000).is_err());
        assert_eq!(fs::read_to_string(&file)?, bad);
    }
    let outside = root.path().join("outside");
    fs::rename(&file, &outside)?;
    std::os::unix::fs::symlink(&outside, &file)?;
    assert!(add("first", "deepseek-chat", 512000).is_err());
    fs::remove_file(&file)?;
    add("first", "deepseek-chat", 512000)?;
    add("second", "qwen-plus", 128000)?;
    add("third", "astra-x", 256000)?;
    let extra = add("fourth", "qwen-plus", 128000)?;
    assert!(add("conflict", "qwen-plus", 256000).is_err());
    assert!(!file.exists());
    std::thread::scope(|s| {
        for _ in 0..6 {
            s.spawn(|| assert_eq!(db.agy_catalog(&home, true).unwrap().len(), 3));
        }
    });
    let data = fs::read(&file)?;
    let mut config: Value = serde_json::from_slice(&data)?;
    assert_eq!(config["models"]["list"].as_array().unwrap().len(), 3);
    assert!(!config.to_string().contains("never-write-this"));
    eprintln!("SYNTHETIC_CATALOG={config}");
    // Simulate a crash after publishing the catalog, before finalizing ownership.
    let manifest = root.path().join("data/agy-model-ownership.json");
    let owned: Value = serde_json::from_slice(&fs::read(&manifest)?)?;
    let pending = json!({"pending":{"previous":{},"next":owned,
        "before":format!("{:x}",Sha256::digest(b"{}")),"after":format!("{:x}",Sha256::digest(&data))}});
    fs::write(&manifest, serde_json::to_vec(&pending)?)?;
    fs::write(&file, br#"{"external":true}"#)?;
    assert!(db.agy_catalog(&home, true).is_err());
    assert_eq!(fs::read(&file)?, br#"{"external":true}"#);
    fs::write(&file, &data)?;
    db.agy_catalog(&home, true)?;
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&manifest)?)?,
        owned
    );
    assert_eq!(fs::read(&file)?, data);
    // Interruption before publishing: the old state is still authoritative.
    fs::write(&manifest, serde_json::to_vec(&pending)?)?;
    fs::write(&file, b"{}")?;
    db.agy_catalog(&home, true)?;
    assert_eq!(fs::read(&file)?, data);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&manifest)?)?,
        owned
    );
    db.delete(CODEX, extra["id"].as_str().unwrap())?;
    db.agy_catalog(&home, true)?;
    assert_eq!(fs::read(&file)?, data);
    config["theme"] = json!({"unknown":true});
    config["models"]["list"]
        .as_array_mut()
        .unwrap()
        .push(json!({"modelId":"external","custom":[1,2]}));
    fs::write(&file, serde_json::to_vec(&config)?)?;
    add("fifth", "extra", 64000)?;
    db.agy_catalog(&home, true)?;
    let mut after: Value = serde_json::from_slice(&fs::read(&file)?)?;
    assert_eq!(after["theme"], config["theme"]);
    assert_eq!(after["models"]["list"][0], config["models"]["list"][3]);
    after["models"]["list"][1]["maxTokens"] = json!(1);
    let changed = serde_json::to_vec(&after)?;
    fs::write(&file, &changed)?;
    assert!(db.agy_catalog(&home, true).is_err());
    assert_eq!(fs::read(&file)?, changed);
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn agy_shared_catalog_respects_restorable_bindings_before_save() -> Result<()> {
    let tmp = TempDir::new()?;
    let home = tmp.path();
    let root = home.join("data");
    let store = ProviderConfigStore::new(&root, ProviderConfigLocale::En).with_agy_profile(home);
    let provider=store.upsert(&json!({
        "cli":"codex","name":"Gateway","model":"legacy","endpoint":"http://127.0.0.1:19001","apiKey":"dummy",
        "agentCatalogs":{"antigravity":{"protocol":"gemini","models":[{"id":"a","contextWindow":512000},{"id":"b","contextWindow":256000}]}}
    }))?;
    let id = provider["id"].as_str().unwrap();
    let choice = |model: &str, n: u64| {
        serde_json::from_value(
            json!({"target":{"source":"codex","providerId":id,"model":model},"contextWindow":n}),
        )
        .unwrap()
    };
    store.edit_agent_choice("antigravity", false, Some(&choice("a", 128000)))?;
    store.agy_catalog(home, true)?;
    let sql = rusqlite::Connection::open(root.join("matou.sqlite"))?;
    sql.execute_batch(
        "CREATE TABLE provider_bindings(provider TEXT,resume_state TEXT,metadata_json TEXT)",
    )?;
    sql.execute(
        "INSERT INTO provider_bindings VALUES('antigravity','ready',?)",
        [json!({"agentWindows":{"a":128000}}).to_string()],
    )?;
    let path = home.join(".gemini/config/config.json");
    let before = fs::read(&path)?;
    assert!(
        store
            .edit_agent_choice("antigravity", false, Some(&choice("a", 256000)))
            .is_err()
    );
    assert_eq!(
        store.agent_default("antigravity")?.unwrap().context_window,
        Some(128000)
    );
    assert_eq!(fs::read(&path)?, before);
    store.edit_agent_choice("antigravity", false, Some(&choice("b", 256000)))?;
    let catalog = store.agy_catalog(home, true)?;
    assert_eq!((catalog["a"], catalog["b"]), (128000, 256000));
    store.edit_agent_choice("antigravity", false, None)?;
    assert!(store.delete(CODEX, id).is_err());
    assert_eq!(fs::read(&path)?, before);
    sql.execute("UPDATE provider_bindings SET resume_state='expired'", [])?;
    store.delete(CODEX, id)?;
    assert!(store.agy_catalog(home, true)?.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&path)?)?["models"]["list"],
        json!([])
    );
    Ok(())
}

#[test]
fn codex_subscription_uses_the_confirmed_account_without_an_api_key() -> Result<()> {
    use matou_native_core::provider_config::AgentTarget;
    let dir=temp(); let root=root(&dir); let db=store(&root);
    let mut account=subscription("codex");
    account["subscription"]["credentialRef"]["authIndex"]=json!("test-index");
    account["subscription"]["account"]["email"]=json!("first@example.invalid");
    account["subscription"]["modelMetadata"].as_array_mut().unwrap().push(json!({"id":"gpt-image-1","contextWindow":32000}));
    let row=db.adopt_subscription(&account)?;
    let id=row["id"].as_str().unwrap();
    let t=json!({"source":"codex-subscription","providerId":id,"model":"demo-sub"});
    let target:AgentTarget=serde_json::from_value(t.clone())?;
    let rev=|| db.snapshot().unwrap()["revision"].as_u64().unwrap();
    let plan=json!({"defaultIndex":0,"rows":[{"target":t,"effort":"high","contextWindow":128000}]});
    let snap=db.edit_agent_allocation(CODEX,false,rev(),Some(&plan))?;
    let primary=db.agent_default(CODEX)?.unwrap();
    assert!(primary.api_key.is_empty());
    assert_eq!(primary.capacity,512000);
    let binding=primary.binding();
    let menu=db.agent_model_menu(CODEX,&binding)?;
    assert_eq!(menu["groups"][0]["source"],"codex-subscription");
    assert_eq!(menu["groups"][0]["models"].as_array().unwrap().len(),1);
    assert_eq!(menu["groups"][0]["models"][0]["id"],"demo-sub");
    assert_eq!(menu["groups"][0]["models"][0]["contextWindow"],512000);
    for v in [&menu,&binding,&snap["agentSettings"]] {assert_redacted(&v.to_string());assert!(!v.to_string().contains("test-index"));assert!(!v.to_string().contains("first@example.invalid"));}
    assert!(db.delete(CLAUDE,id).is_err());
    for field in ["webSearch","compaction"] {
        let mut with_sub=plan.clone();
        with_sub[field]=t.clone();
        db.edit_agent_allocation(CODEX,false,rev(),Some(&with_sub))?;
    }
    db.edit_agent_allocation(CODEX,false,rev(),Some(&plan))?;
    let mut bad=plan.clone();bad["rows"][0]["effort"]=json!("low");assert!(db.edit_agent_allocation(CODEX,false,rev(),Some(&bad)).is_err());
    assert!(db.resolve_agent("dsh",&target)?.is_managed_subscription());
    let mut changed=state(&root);changed["providers"][CLAUDE][1]["subscription"]["account"]["email"]=json!("second@example.invalid");edit_disk(&root,&changed)?;
    assert!(db.agent_launch(CODEX,Some(&binding)).is_err());
    Ok(())
}

#[test]
fn managed_subscription_exposes_max_context_window_compaction_and_search_across_agents() -> Result<()> {
    let dir = temp();
    let root = root(&dir);
    let db = store(&root);
    let mut account = subscription("codex");
    account["model"] = json!("gpt-6.3-astra");
    account["modelMapping"] = json!({"opus": "gpt-6.3-astra", "sonnet": "gpt-6.3-astra", "haiku": "gpt-6.3-astra"});
    account["subscription"]["modelMetadata"] = json!([
        {"id": "gpt-6.3-astra", "contextWindow": 272000, "maxContextWindow": 872000, "supportedEfforts": ["low", "medium", "high", "xhigh"]},
        {"id": "gpt-5.6-luna", "contextWindow": 921000, "maxContextWindow": 872000, "supportedEfforts": ["high"]}
    ]);
    let row = db.adopt_subscription(&account)?;
    let id = row["id"].as_str().unwrap();
    let astra = json!({"source": "codex-subscription", "providerId": id, "model": "gpt-6.3-astra"});
    let luna = json!({"source": "codex-subscription", "providerId": id, "model": "gpt-5.6-luna"});
    let rev = || db.snapshot().unwrap()["revision"].as_u64().unwrap();

    // Antigravity accepts exact maxContextWindow (872K), rejects above 872K, keeps 921K unshrunk.
    let agy_plan = json!({
        "defaultIndex": 0,
        "rows": [
            {"target": astra, "effort": "high", "contextWindow": 872000},
            {"target": luna, "effort": "high"}
        ],
        "compaction": astra,
        "compactionEffort": "low",
        "webSearch": astra,
        "webSearchEffort": "medium"
    });
    db.edit_agent_allocation("antigravity", false, rev(), Some(&agy_plan))?;
    let agy_route = db.agent_default("antigravity")?.unwrap();
    assert_eq!(agy_route.capacity, 872000);
    assert_eq!(agy_route.context_window, Some(872000));
    assert_eq!(agy_route.compaction.as_ref().unwrap().target.model, "gpt-6.3-astra");
    assert_eq!(agy_route.compaction.as_ref().unwrap().effort.as_deref(), Some("low"));
    let agy_search = db.agent_search("antigravity", None)?.unwrap();
    assert!(agy_search.is_managed_subscription());
    assert_eq!(agy_search.effort.as_deref(), Some("medium"));
    assert_eq!(db.agy_summary(None)?.unwrap().capacity, 872000);
    let agy_menu = db.agent_model_menu("antigravity", &Value::Null)?;
    let luna_item = agy_menu["groups"][0]["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "gpt-5.6-luna")
        .unwrap();
    assert_eq!(luna_item["contextWindow"], 921000);

    let mut too_large = agy_plan.clone();
    too_large["rows"][0]["contextWindow"] = json!(872001);
    assert!(db.edit_agent_allocation("antigravity", false, rev(), Some(&too_large)).is_err());

    // Codex and DSH accept managed subscription for primary, compaction, and web search.
    let codex_plan = json!({
        "defaultIndex": 0,
        "rows": [{"target": astra, "contextWindow": 872000}],
        "compaction": astra,
        "compactionEffort": "low",
        "webSearch": astra,
        "webSearchEffort": "low"
    });
    db.edit_agent_allocation(CODEX, false, rev(), Some(&codex_plan))?;
    assert_eq!(db.agent_default(CODEX)?.unwrap().compaction.unwrap().capacity, 872000);
    assert_eq!(db.agent_search(CODEX, None)?.unwrap().effort.as_deref(), Some("low"));

    let dsh_plan = json!({
        "defaultIndex": 0,
        "rows": [{"target": astra, "contextWindow": 872000}],
        "compaction": astra,
        "webSearch": astra
    });
    db.edit_agent_allocation("dsh", false, rev(), Some(&dsh_plan))?;
    assert_eq!(db.agent_default("dsh")?.unwrap().capacity, 872000);
    assert!(db.agent_search("dsh", None)?.unwrap().is_managed_subscription());
    let mut bad_dsh_effort = dsh_plan.clone();
    bad_dsh_effort["webSearchEffort"] = json!("low");
    assert!(db.edit_agent_allocation("dsh", false, rev(), Some(&bad_dsh_effort)).is_err());

    // Native Codex allows independent web search (MCP, no main proxy) while still blocking compaction,
    // and omits own-brand codex-subscription from the footer menu when not bound.
    let deepseek = db.upsert(&json!({
        "cli": "claude-code",
        "name": "DeepSeek",
        "endpoint": "https://api.deepseek.com/anthropic",
        "apiKey": KEY,
        "model": "deepseek-flash",
        "modelMetadata": [{"id": "deepseek-flash", "contextWindow": 1048576}]
    }))?;
    let ds_id = deepseek["id"].as_str().unwrap();
    let ds_target = json!({"source": "claude-code", "providerId": ds_id, "model": "deepseek-flash"});
    let native_codex_search = json!({
        "defaultIndex": 0,
        "rows": [{"target": {"source": "codex-native", "providerId": "", "model": ""}}],
        "webSearch": ds_target
    });
    db.edit_agent_allocation(CODEX, false, rev(), Some(&native_codex_search))?;
    assert!(db.agent_default(CODEX)?.is_none());
    let codex_native_search = db.agent_search(CODEX, None)?.unwrap();
    assert_eq!(codex_native_search.target.model, "deepseek-flash");
    let codex_menu = db.agent_model_menu(CODEX, &Value::Null)?;
    assert!(!codex_menu["groups"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g["source"] == "codex-subscription"));
    let mut bad_native_compact = native_codex_search.clone();
    bad_native_compact["compaction"] = ds_target;
    assert!(db.edit_agent_allocation(CODEX, false, rev(), Some(&bad_native_compact)).is_err());
    Ok(())
}

#[test]
fn known_preset_models_are_shared_automatically_across_agents() -> Result<()> {
    use matou_native_core::provider_config::AgentTarget;
    let dir = temp();
    let data_root = root(&dir);
    let provider = json!({
        "id": "deepseek",
        "cli": "claude-code",
        "name": "DeepSeek",
        "endpoint": "https://api.deepseek.com/anthropic",
        "apiKey": KEY,
        "model": "deepseek-flash",
        "modelMetadata": [{"id": "deepseek-flash", "contextWindow": 1048576}]
    });
    edit_disk(&data_root, &json!({
        "version": 1,
        "revision": 1,
        "activeProviderIds": {"claude-code": "deepseek", "codex": "openai-official"},
        "providers": {
            "claude-code": [
                {"id": "anthropic-official", "cli": "claude-code", "name": "Anthropic", "endpoint": "https://api.anthropic.com", "model": "", "builtIn": true},
                provider
            ],
            "codex": [
                {"id": "openai-official", "cli": "codex", "name": "OpenAI", "endpoint": "https://api.openai.com/v1", "model": "", "builtIn": true}
            ]
        }
    }))?;
    let db = store(&data_root);
    let snapshot = db.snapshot()?;
    let public = snapshot["providers"]["claude-code"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "deepseek")
        .unwrap();
    assert_eq!(public["agentCatalogs"]["dsh"]["protocol"], "openai-completions");
    assert_eq!(public["agentCatalogs"]["dsh"]["endpoint"], "https://api.deepseek.com/v1");
    assert_eq!(
        public["agentCatalogs"]["dsh"]["models"],
        json!([{"id": "deepseek-flash", "contextWindow": 1048576}])
    );
    assert_public(&snapshot);

    let target = AgentTarget {
        source: "claude-code".into(),
        provider_id: "deepseek".into(),
        model: "deepseek-flash".into(),
    };
    for agent in ["antigravity", "codex", "dsh"] {
        let menu = db.agent_model_menu(agent, &Value::Null)?;
        let group = menu["groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|group| group["providerId"] == "deepseek" && group["name"] == "DeepSeek")
            .unwrap_or_else(|| panic!("missing automatic model in {agent} menu: {menu}"));
        assert_eq!(group["models"][0]["id"], "deepseek-flash", "{agent}");
        assert_eq!(group["models"][0]["contextWindow"], 1048576, "{agent}");
        let route = db.resolve_agent(agent, &target)?;
        assert_eq!(route.endpoint, "https://api.deepseek.com/v1", "{agent}");
        assert_eq!(route.via_chat, agent != "dsh", "{agent}");
        assert_eq!(route.capacity, 1048576, "{agent}");
    }
    let claude = db.resolve_agent("claude-code", &target)?;
    assert_eq!(claude.endpoint, "https://api.deepseek.com/anthropic");
    assert!(!claude.via_chat);

    // A rename must not freeze the derived directory. Refreshing a model must
    // update the displayed and the launched capacity without another edit.
    let mut edit = json!({"id":"deepseek","cli":CLAUDE,"name":"Renamed","model":"deepseek-flash",
        "endpoint":"https://api.deepseek.com/anthropic"});
    db.upsert(&edit)?;
    assert!(state(&data_root)["providers"][CLAUDE][1].get("agentCatalogs").is_none());
    edit["modelMetadata"] = json!([{"id":"deepseek-flash","contextWindow":256000,"supportedEfforts":["low","high","max"]}]);
    let updated = db.upsert(&edit)?;
    assert_eq!(db.resolve_agent("codex", &target)?.capacity, 256000);
    let search = matou_native_core::provider_config::search_catalog;
    assert_eq!(search(&updated, "dsh").unwrap()["endpoint"], "https://api.deepseek.com/anthropic/v1");
    for agent in ["codex", "antigravity"] {
        assert_eq!(search(&updated, agent).unwrap()["endpoint"], "https://api.deepseek.com/anthropic/v1");
        let plan = json!({"rows":[{"target":target,"effort":"high"}],"defaultIndex":0,"webSearch":target});
        db.edit_agent_allocation(agent,false,db.snapshot()?["revision"].as_u64().unwrap(),Some(&plan))?;
        assert_eq!(db.agent_search(agent,None)?.unwrap().endpoint,"https://api.deepseek.com/anthropic/v1");
        assert_eq!(db.agent_default(agent)?.unwrap().effort.as_deref(),Some("high"));
    }
    for endpoint in ["https://api.deepseek.com/private", "https://api.deepseek.com.example.invalid/v1", "http://api.deepseek.com/v1"] {
        assert!(matou_native_core::provider_config::preset_chat_endpoint(endpoint).is_none());
    }

    // A confirmed Messages directory is sufficient for single-protocol fallback.
    let custom_dir = temp();
    let custom_root = root(&custom_dir);
    edit_disk(&custom_root, &json!({
        "version": 1,
        "revision": 1,
        "activeProviderIds": {"claude-code": "custom", "codex": "openai-official"},
        "providers": {
            "claude-code": [
                {"id": "anthropic-official", "cli": "claude-code", "name": "Anthropic", "endpoint": "https://api.anthropic.com", "model": "", "builtIn": true},
                {"id": "custom", "cli": "claude-code", "name": "Custom", "endpoint": "https://example.invalid/anthropic", "apiKey": KEY, "model": "demo", "modelMetadata": [{"id": "demo", "contextWindow": 128000}]}
            ],
            "codex": [
                {"id": "openai-official", "cli": "codex", "name": "OpenAI", "endpoint": "https://api.openai.com/v1", "model": "", "builtIn": true}
            ]
        }
    }))?;
    let custom = store(&custom_root);
    assert_eq!(custom.snapshot()?["providers"]["claude-code"][1]["agentCatalogs"]["claude-code"]["protocol"],"anthropic-messages");
    assert!(custom.resolve_agent("antigravity", &AgentTarget {
        source: "claude-code".into(),
        provider_id: "custom".into(),
        model: "demo".into(),
    })?.needs_adapter());
    Ok(())
}

#[test]
fn both_managed_subscriptions_protect_allocated_agy_and_dsh_accounts() -> Result<()> {
    for provider in ["codex","antigravity"] {
        for agent in ["antigravity","dsh"] {
            let dir=temp(); let data_root=root(&dir); let db=store(&data_root);
            if provider=="antigravity" { db.confirm_antigravity_risk()?; }
            let row=db.adopt_subscription(&subscription(provider))?;
            let id=row["id"].as_str().unwrap();
            let source=if provider=="codex" {"codex-subscription"} else {"antigravity-subscription"};
            let target=json!({"source":source,"providerId":id,"model":"demo-sub"});
            let plan=json!({"defaultIndex":0,"rows":[{"target":target,"effort":"high"}]});
            let rev=db.snapshot()?["revision"].as_u64().unwrap();
            db.edit_agent_allocation(agent,false,rev,Some(&plan))?;
            let route=db.agent_default(agent)?.unwrap();
            assert!(route.is_managed_subscription());
            assert!(route.api_key.is_empty());
            assert_eq!(route.subscription_prefix(),Some(if provider=="codex" {"matou-chatgpt/"}else{"matou-antigravity/"}));
            assert!(db.delete(CLAUDE,id).is_err());
            let account = db.subscription(id)?.unwrap();
            assert!(db.cache_subscription_models(id, &account.identity, &[]).is_err());
            let mut replacement = subscription(provider);
            replacement["subscription"]["modelMetadata"][0]["id"] = json!("unassigned");
            replacement["modelMapping"] = json!({"opus":"unassigned","sonnet":"unassigned","haiku":"unassigned"});
            assert!(db.adopt_subscription(&replacement).is_err());
            assert!(db.agent_default(agent)?.is_some());
            db.mark_subscription_needs_sign_in(id, &account.identity)?;
            assert!(db.agent_default(agent).is_err());
            assert!(db.agent_model_menu(agent,&Value::Null)?["groups"].as_array().unwrap().is_empty());
            let rev=db.snapshot()?["revision"].as_u64().unwrap();
            assert!(db.edit_agent_allocation(agent,false,rev,Some(&plan)).is_err());
            let native = if agent=="antigravity" {"agy-native"} else {"dsh-native"};
            db.edit_agent_allocation(agent,false,rev,Some(&json!({"defaultIndex":0,"rows":[{"target":{"source":native,"providerId":"","model":""}}]})))?;
            db.delete(CLAUDE,id)?;
        }
    }
    Ok(())
}
