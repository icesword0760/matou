#![cfg(all(unix, feature = "conversation-fake"))]

use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
};

use anyhow::{Context, Result, ensure};
use matou_native_core::sessions::ProviderBinding;
use matou_native_runtime::conversation::{
    ProviderId,
    terminal_relaunch::{RelaunchError, resolve_terminal_relaunch_with_environment},
};
use matou_native_terminal::TerminalOptions;
use serde_json::json;

const CODEX_ID: &str = "01a1ddc1-88fd-7fc1-8c66-ab8d38719da8";

fn executable(root: &Path, name: &str) -> Result<std::path::PathBuf> {
    let path = root.join(name);
    fs::write(&path, "#!/bin/sh\nexit 0\n")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    Ok(path)
}

fn binding(provider: &str, id: &str, cwd: &Path) -> ProviderBinding {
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
        resumable: true,
        restore_state: "none".into(),
    }
}

fn environment(root: &Path, command: &Path) -> BTreeMap<OsString, OsString> {
    BTreeMap::from([
        ("HOME".into(), root.join("home").into_os_string()),
        ("PATH".into(), root.into()),
        ("MATOU_CLAUDE_COMMAND".into(), command.into()),
        ("MATOU_CODEX_COMMAND".into(), command.into()),
        ("MATOU_ANTIGRAVITY_COMMAND".into(), command.into()),
        ("MATOU_DSH_COMMAND".into(), command.into()),
        (
            "CODEX_HOME".into(),
            root.join("codex-home").into_os_string(),
        ),
    ])
}

#[test]
fn each_provider_plan_keeps_the_saved_cwd_and_identity() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().join("project");
    fs::create_dir(&cwd)?;
    fs::create_dir(root.path().join("home"))?;
    fs::create_dir(root.path().join("codex-home"))?;
    let command = executable(root.path(), "fake-cli")?;
    fs::write(
        root.path().join("provider-config.json"),
        serde_json::to_vec(&json!({
            "version": 1,
            "activeProviderIds": {"claude-code": "fixture", "codex": "fixture"},
            "providers": {
                "claude-code": [{"id": "fixture", "endpoint": "http://127.0.0.1:9", "apiKey": "fixture-key", "model": "fixture-model"}],
                "codex": [{"id": "fixture", "endpoint": "http://127.0.0.1:9/v1", "model": "fixture-model", "reasoningEffort": "high"}]
            }
        }))?,
    )?;
    let terminal = TerminalOptions::new(80, 24, 7, 14);
    let cases = [
        (ProviderId::Claude, "claude-code", "claude-session"),
        (ProviderId::Codex, "codex", CODEX_ID),
        (ProviderId::Antigravity, "antigravity", "agy-session"),
        (ProviderId::Dsh, "dsh", "dsh-session"),
    ];
    for (provider, kind, id) in cases {
        let binding = binding(kind, id, &cwd);
        let plan = resolve_terminal_relaunch_with_environment(
            provider,
            root.path(),
            "card",
            id,
            &terminal,
            &binding,
            environment(root.path(), &command),
        )?;
        ensure!(plan.provider() == provider);
        ensure!(plan.cwd() == cwd);
        let argv = plan
            .argv()
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        match provider {
            ProviderId::Claude => assert!(argv.windows(2).any(|pair| pair == ["--resume", id])),
            ProviderId::Codex => assert!(argv.windows(2).any(|pair| pair == ["resume", id])),
            ProviderId::Antigravity => {
                assert!(argv.windows(2).any(|pair| pair == ["--conversation", id]))
            }
            ProviderId::Dsh => {
                assert!(argv.windows(2).any(|pair| pair == ["--resume", id]))
            }
        }
        assert_eq!(
            plan.environment().get(OsStr::new("PATH")),
            environment(root.path(), &command).get(OsStr::new("PATH")),
        );
    }
    Ok(())
}

#[test]
fn relaunch_rejects_identity_provider_and_working_directory_mismatches() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().join("project");
    fs::create_dir(&cwd)?;
    let terminal = TerminalOptions::new(80, 24, 7, 14);
    let mut saved = binding("codex", CODEX_ID, &cwd);
    let error = resolve_terminal_relaunch_with_environment(
        ProviderId::Claude,
        root.path(),
        "card",
        CODEX_ID,
        &terminal,
        &saved,
        BTreeMap::new(),
    )
    .err()
    .context("provider mismatch should fail")?;
    assert!(matches!(error, RelaunchError::ProviderMismatch { .. }));

    saved.metadata["provider"] = json!("codex");
    let error = resolve_terminal_relaunch_with_environment(
        ProviderId::Codex,
        root.path(),
        "card",
        "different-id",
        &terminal,
        &saved,
        BTreeMap::new(),
    )
    .err()
    .context("identity mismatch should fail")?;
    assert!(matches!(
        error,
        RelaunchError::BindingIdentityMismatch { .. }
    ));

    saved.metadata["cwd"] = json!(root.path().join("missing"));
    let error = resolve_terminal_relaunch_with_environment(
        ProviderId::Codex,
        root.path(),
        "card",
        CODEX_ID,
        &terminal,
        &saved,
        BTreeMap::new(),
    )
    .err()
    .context("missing cwd should fail")?;
    assert!(matches!(
        error,
        RelaunchError::WorkingDirectoryUnavailable(_)
    ));
    Ok(())
}

#[test]
fn dsh_relaunch_uses_the_same_session_and_unresumable_bindings_fail_before_any_cli_plan_is_built() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().join("project");
    fs::create_dir(&cwd)?;
    let terminal = TerminalOptions::new(80, 24, 7, 14);
    let mut binding = binding("dsh", "dsh-session", &cwd);
    let command = executable(root.path(), "fake-dsh")?;
    let plan = resolve_terminal_relaunch_with_environment(
        ProviderId::Dsh,
        root.path(),
        "card",
        "dsh-session",
        &terminal,
        &binding,
        BTreeMap::from([(
            OsString::from("MATOU_DSH_COMMAND"),
            command.into_os_string(),
        )]),
    )?;
    assert_eq!(plan.provider(), ProviderId::Dsh);
    let argv = plan
        .argv()
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert_eq!(argv, ["dsh-tui", "--resume", "dsh-session"]);
    binding.resumable = false;
    let error = resolve_terminal_relaunch_with_environment(
        ProviderId::Claude,
        root.path(),
        "card",
        "dsh-session",
        &terminal,
        &binding,
        BTreeMap::new(),
    )
    .err()
    .context("unresumable binding should fail")?;
    assert_eq!(error, RelaunchError::BindingNotResumable);
    Ok(())
}
