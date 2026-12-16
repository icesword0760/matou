use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use matou_native_core::sessions::ProviderBinding;
use matou_native_runtime::conversation::{
    ProviderId,
    launch::{ConversationLaunchInput, ConversationLaunchPlan, prepare},
};
use serde_json::json;

fn command(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

fn environment(root: &Path) -> BTreeMap<OsString, OsString> {
    let command = command(root, if cfg!(windows) { "provider-cli.cmd" } else { "provider-cli" });
    BTreeMap::from([
        ("PATH".into(), root.into()),
        ("HOME".into(), root.join("home").into_os_string()),
        (
            "MATOU_CLAUDE_COMMAND".into(),
            command.clone().into_os_string(),
        ),
        (
            "MATOU_CODEX_COMMAND".into(),
            command.clone().into_os_string(),
        ),
        (
            "MATOU_ANTIGRAVITY_COMMAND".into(),
            command.clone().into_os_string(),
        ),
        ("MATOU_DSH_COMMAND".into(), command.into_os_string()),
        (
            "CODEX_HOME".into(),
            root.join("codex-home").into_os_string(),
        ),
        ("MATOU_PROVIDER_MARKER".into(), "kept".into()),
    ])
}

fn binding(provider: &str, id: &str, resumable: bool, cwd: &Path) -> ProviderBinding {
    ProviderBinding {
        id: format!("{provider}-binding"),
        provider_session_id: id.into(),
        metadata: json!({
            "provider": provider,
            "cwd": cwd,
            "providerConfigId": "fixture",
            "permissionMode": "default",
            "model": "fixture-model"
        }),
        resumable,
        restore_state: "none".into(),
    }
}

fn input(
    root: &Path,
    cwd: &Path,
    provider: ProviderId,
    binding: Option<ProviderBinding>,
) -> ConversationLaunchInput {
    let mut input = ConversationLaunchInput::new(root, cwd, provider);
    input.identity = binding
        .as_ref()
        .filter(|binding| binding.resumable)
        .map(|binding| binding.provider_session_id.clone());
    input.binding = binding;
    input.environment = environment(root);
    input.dsh_session_root = Some(root.join("dsh-sessions"));
    input
}

#[test]
fn dsh_uses_flash_for_fresh_cards_and_keeps_the_bound_pro_model() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path();
    let fresh = prepare(input(cwd, cwd, ProviderId::Dsh, None)).unwrap();
    assert_eq!(fresh.binding_metadata(cwd)["model"], "deepseek-flash");
    let mut saved = binding("dsh", "original", true, cwd);
    saved.metadata["model"] = json!("deepseek-v4-pro");
    let resumed = prepare(input(cwd, cwd, ProviderId::Dsh, Some(saved))).unwrap();
    assert_eq!(resumed.resume_id(), Some("original"));
    assert_eq!(resumed.binding_metadata(cwd)["model"], "deepseek-v4-pro");
}

fn strings(plan: &ConversationLaunchPlan) -> Vec<String> {
    plan.args()
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

fn write_provider_config(root: &Path) {
    fs::write(
        root.join("provider-config.json"),
        serde_json::to_vec(&json!({
            "version": 1,
            "activeProviderIds": {"claude-code": "fixture", "codex": "fixture"},
            "providers": {
                "claude-code": [{"id": "fixture", "endpoint": "http://127.0.0.1:9", "apiKey": "fixture-key", "model": "fixture-model"}],
                "codex": [{"id": "fixture", "endpoint": "http://127.0.0.1:9/v1", "apiKey": "fixture-key", "model": "fixture-model", "reasoningEffort": "high"}]
            }
        }))
        .unwrap(),
    )
    .unwrap();
}

#[test]
fn four_headless_plans_keep_provider_specific_entry_points() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("home")).unwrap();
    fs::create_dir(root.path().join("codex-home")).unwrap();
    fs::create_dir(root.path().join("project")).unwrap();
    fs::create_dir(root.path().join("dsh-sessions")).unwrap();
    write_provider_config(root.path());
    let cwd = root.path().join("project");

    let claude = prepare(input(
        root.path(),
        &cwd,
        ProviderId::Claude,
        Some(binding("claude-code", "claude-session", true, &cwd)),
    ))
    .unwrap();
    let claude_args = strings(&claude);
    assert!(!claude_args.contains(&"--resume".into()));
    assert!(
        !claude_args
            .iter()
            .any(|arg| arg.contains("stream-json") || arg == "--print")
    );
    assert_eq!(claude.resume_id(), Some("claude-session"));
    assert_eq!(
        claude.environment()[&OsString::from("MATOU_PROVIDER_MARKER")],
        "kept"
    );

    let codex = prepare(input(
        root.path(),
        &cwd,
        ProviderId::Codex,
        Some(binding(
            "codex",
            "01a1ddc1-88fd-7fc1-8c66-ab8d38719da8",
            true,
            &cwd,
        )),
    ))
    .unwrap();
    let codex_args = strings(&codex);
    assert!(!codex_args.contains(&"resume".into()));
    assert!(!codex_args.contains(&"app-server".into()));
    assert_eq!(
        codex.resume_id(),
        Some("01a1ddc1-88fd-7fc1-8c66-ab8d38719da8")
    );

    let antigravity = prepare(input(
        root.path(),
        &cwd,
        ProviderId::Antigravity,
        Some(binding("antigravity", "agy-session", true, &cwd)),
    ))
    .unwrap();
    assert_eq!(strings(&antigravity), ["acp"]);
    assert!(!strings(&antigravity).contains(&"--conversation".into()));
    assert_eq!(antigravity.resume_id(), Some("agy-session"));

    let dsh = prepare(input(
        root.path(),
        &cwd,
        ProviderId::Dsh,
        Some(binding("dsh", "dsh-session", true, &cwd)),
    ))
    .unwrap();
    assert_eq!(strings(&dsh), ["--profile", "sdk"]);
    assert!(!strings(&dsh).contains(&"dsh-tui".into()));
    assert!(!strings(&dsh).contains(&"--resume".into()));
    assert_eq!(dsh.resume_id(), Some("dsh-session"));
}

#[test]
fn launch_validation_keeps_failures_machine_readable() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("project");
    fs::create_dir(&cwd).unwrap();
    let mut base = input(root.path(), &cwd, ProviderId::Dsh, None);

    base.identity = Some(String::new());
    assert_eq!(prepare(base).err().unwrap().code, "session_id_mismatch");

    let mut mismatch = input(
        root.path(),
        &cwd,
        ProviderId::Codex,
        Some(binding("claude-code", "session", true, &cwd)),
    );
    mismatch.identity = Some("session".into());
    assert_eq!(prepare(mismatch).err().unwrap().code, "provider_mismatch");

    let mut identity_mismatch = input(
        root.path(),
        &cwd,
        ProviderId::Dsh,
        Some(binding("dsh", "session", true, &cwd)),
    );
    identity_mismatch.identity = Some("other".into());
    assert_eq!(
        prepare(identity_mismatch).err().unwrap().code,
        "session_id_mismatch"
    );

    let provider_mismatch = input(
        root.path(),
        &cwd,
        ProviderId::Codex,
        Some(binding("claude-code", "session", true, &cwd)),
    );
    assert_eq!(
        prepare(provider_mismatch).err().unwrap().code,
        "provider_mismatch"
    );

    let missing = input(
        root.path(),
        &root.path().join("missing"),
        ProviderId::Dsh,
        None,
    );
    assert_eq!(prepare(missing).err().unwrap().code, "cwd_unavailable");
}

#[test]
fn an_unresumable_binding_starts_a_new_protocol_session_without_cli_resume() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("project");
    fs::create_dir(&cwd).unwrap();
    let plan = prepare(input(
        root.path(),
        &cwd,
        ProviderId::Dsh,
        Some(binding("dsh", "old-session", false, &cwd)),
    ))
    .unwrap();
    assert_eq!(plan.resume_id(), None);
    assert_eq!(strings(&plan), ["--profile", "sdk"]);
}
