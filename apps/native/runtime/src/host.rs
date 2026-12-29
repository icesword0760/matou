//! Native desktop connection to the serialized domain owner.
//!
//! No SQLite, PTY, or Ghostty handle is accessed on the GPUI thread. The current
//! vertical slice hosts the owner in a background thread; standalone runtime
//! transport and additional windows remain separate migration work.
pub(crate) mod agent_switch;
mod claude_picker;
mod official_switcher;
mod agy_compact;
mod project_session_catalog;
use agent_switch::ModelSwitch;
use matou_native_core::provider_config::{AgentChoice, AgentTarget};
#[path = "provider_model_discovery.rs"]
pub(crate) mod provider_model_discovery;

use project_session_catalog::{ProjectCatalogRequest, project_scope};
pub use project_session_catalog::{ProjectSessionCatalogOperation, ProjectSessionProvider};

use matou_native_core::fork_source::{ForkDisabledReason, read_stored_failure, stored_failure};
use matou_native_core::session_graph::CardSortMode;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    ffi::OsString,
    path::{Component, Path, PathBuf},
    sync::{
        Arc, LazyLock, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::{
    SessionEvent, SessionOptions,
    antigravity_catalog::{self, Catalog as AntigravityCatalog, RecoveryCandidate},
    antigravity_launch::{
        self, LaunchMode as AntigravityMode, PermissionMode as AntigravityPermission,
    },
    browser_integration,
    claude_background::{self, BackgroundStop},
    claude_model_catalog, codex_catalog,
    codex_launch::{self, CodexLaunch},
    codex_permissions,
    codex_resume::{self, Resume as CodexResume},
    dsh_catalog::{self, DshSessionCatalog},
    egress_probe::{self, EgressMonitor, EgressSample, Family, LiveEgressSampler, RuleMode},
    environment_runtime::{self, EnvironmentTarget, WorktreeExpectation},
    handoff::{HandoffBrief, HandoffContentMode},
    history_worker::{HistoryReply, HistoryRequest, HistoryWorker},
    host_control::{ControlServer, RescueDelivery, RescuePrompt},
    owner::{
        ClaudeForkRebuild, ConversationMode, DshLaunch, HANDOFF_FORK_COMMAND, HANDOFF_FORK_KEY_PREFIX,
        HandoffOperation, HandoffPhase, HandoffPreviewKey, HandoffSource, LaunchActivity,
        OwnerEvent, ShellOwner, build_handoff_from_snapshot,
    },
    protocol::{
        ClaudeModelCatalogReply, ClaudeModelCatalogResult, ClaudeModelPreferencesReply,
        ClaudeRoleAssignmentsReply, ConversationUpdate, ProviderSettingsReply, ProviderSettingsResult,
        TimeZoneSettingsError, TimeZoneSettingsReply, TimeZoneSettingsSnapshot,
        deserialize_present,
    },
    provider_catalog,
    provider_hook::HookSetup,
    retention_policy::{self, IndexedCheckpoint, IndexedSession, RetentionQuota, SessionRetention},
    search::{SearchRequest, SearchResult},
    session::InputOrigin,
    shell_input::{InteractiveLaunch, ShellInput},
    subscription_launch::{self, SubscriptionProvider},
    subscription_service::{LaunchIssue, PreparedClaudeLaunch, SubscriptionService},
    update_download, update_http,
    worker::{SelectionCopy, ShellSubmission, WorkerCommand},
    workspace_paths::WorkspacePathChecks,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use matou_native_core::{
    account_store::AccountStore,
    backup::{BackupReason, BackupService, DEFAULT_MAX_BACKUPS},
    database_recovery::{OpeningAction, RECOVERY_ID_CHANGED, RecoveryActionError, RecoveryActions},
    git_repo::{self, GitActionError, GitStatusDetail, Head, Repository, WorktreeScope},
    hierarchy::{
        self, BootstrapWindowInput, HierarchyIds, HierarchyResult, Scene, Task, WindowNavigation,
        Workspace,
        canvas::{
            CanvasError, CanvasIds, CanvasMessages, CreateCanvasInput, CreateShellSiblingInput,
            ForkSessionInput,
        },
        cards::{CloseSessionCardInput, RemoveScope, RemoveSessionBranchInput},
        tabs::{CloseSceneInput, RenameSceneInput, ReorderSceneInput},
        tasks, workspaces,
    },
    journal::JournalOptions,
    link_routing::{self, LinkSource},
    provider_config::{ProviderConfigLocale, ProviderConfigStore},
    provider_launch::{
        CLAUDE_PERMISSION_MODES, ClaudeLaunch, ClaudeTarget, automatic_time_zone,
        available_time_zones, official_time_zone_endpoint, prepare_managed_claude_launch,
        project_cli_time_zone, system_time_zone, valid_claude_time_zone,
        validate_claude_compaction, validate_claude_role_assignments, validate_claude_web_search,
        validate_cwd,
    },
    pty::{LaunchProfile, ShellLaunch},
    sessions::{
        CatalogReplacement, ClaudeCatalogLoad, ClaudeRestore, ClaudeRoleLaunchPreferences,
        InterfaceLocale, LOCALE_FILE, LocalePreference, ProviderBinding, current_interface_locale,
        read_claude_role_launch_preferences, read_claude_time_zone, read_locale_preference,
        save_claude_model_preferences, save_claude_time_zone,
    },
    startup::{self, BootstrapResult, ReadOnlyReason, RecoveryError, RecoveryRequired},
    storage::{CommandMetadata, configure_connection},
    update_policy::{
        self, Architecture, CurrentVersion, FeedConfiguration, InstallMode, Platform, UpdateLocale,
    },
    workspace_paths::WorkspacePathState,
};
use matou_native_terminal::{
    GridSelection, InputModes, Screen, SelectionAction, TerminalOptions, Theme,
};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::environment_runtime::CheckedEnvironment;
pub use crate::environment_runtime::EnvironmentChangeResult;
pub use crate::provider_catalog::{RecentReplies, RecentReply, deferred_summary_text};
pub use matou_native_core::hierarchy::canvas::{ForkPlacement, ForkWorktreeMode};
pub use matou_native_core::hierarchy::session_environment::Target as SessionEnvironmentTarget;
use matou_native_core::hierarchy::session_environment::{
    self, Kind as EnvironmentChangeKind, Transition,
};

#[derive(Clone)]
pub struct LaunchOptions {
    pub data_root: PathBuf,
    pub workspace: PathBuf,
    /// The acceptance launcher supplies a disposable home. No user shell files
    /// are rewritten or copied to this directory.
    pub shell_home: PathBuf,
    pub shell: PathBuf,
}

impl LaunchOptions {
    pub fn from_args(args: impl IntoIterator<Item = OsString>) -> Result<Self> {
        // The shipped runtime enters here before reading Hello. The private
        // shim mode must finish before normal options or runtime startup.
        let args = {
            let mut args = args.into_iter().peekable();
            if args
                .peek()
                .is_some_and(|flag| flag == crate::mt_cli::MODE || flag == "--internal-mt")
            {
                args.next();
                std::process::exit(crate::mt_cli::run(args));
            }
            if args
                .peek()
                .is_some_and(|flag| flag == crate::mt_cli::FOREMAN_MODE)
            {
                args.next();
                std::process::exit(crate::foreman::run(args));
            }
            #[cfg(windows)]
            if args.peek().is_some_and(|flag| flag == "--agent-batch") {
                args.next();
                std::process::exit(crate::codex_launch::run_batch_agent(args));
            }
            if args
                .peek()
                .is_some_and(|flag| flag == crate::native_hooks::MODE)
            {
                args.next();
                std::process::exit(crate::native_hooks::run(args));
            }
            args
        };
        Self::from_args_with_env(
            args,
            |key| std::env::var_os(key),
            || std::env::current_exe().ok(),
        )
    }

    fn from_args_with_env(
        args: impl IntoIterator<Item = OsString>,
        env: impl Fn(&str) -> Option<OsString>,
        executable: impl FnOnce() -> Option<PathBuf>,
    ) -> Result<Self> {
        let (mut data_root, mut workspace, mut shell_home, mut shell) = (None, None, None, None);
        let mut args = args.into_iter();
        while let Some(flag) = args.next() {
            if flag.as_encoded_bytes().starts_with(b"-psn_") {
                continue;
            }
            let value = args
                .next()
                .context("native acceptance launcher requires a path after each flag")?;
            let path = PathBuf::from(value);
            match flag.to_str() {
                Some("--data-root") => data_root = Some(path),
                Some("--workspace") => workspace = Some(path),
                Some("--shell-home") => shell_home = Some(path),
                Some("--shell") => shell = Some(path),
                _ => bail!("Unknown native launcher option: {}", flag.to_string_lossy()),
            }
        }
        let env_path = |key| {
            env(key)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let home = || {
            let home = env_path("HOME");
            #[cfg(windows)]
            let home = home.or_else(|| env_path("USERPROFILE"));
            home.context("Cannot resolve native launcher defaults: HOME is unset or empty")
        };
        let data_override = env("MATOU_DATA_DIR");
        #[cfg(any(target_os = "macos", windows))]
        let use_default_compatibility = data_root.is_none() && data_override.is_none();
        #[cfg(target_os = "macos")]
        let mut legacy_user_data = None;
        let data_override = data_override.and_then(|value| {
            if let Some(text) = value.to_str() {
                let trimmed = text.trim();
                return (!trimmed.is_empty()).then(|| PathBuf::from(trimmed));
            }
            Some(PathBuf::from(value))
        });
        let data_root = match data_root.or(data_override) {
            Some(path) => path,
            None => {
                let beta = executable().as_deref().is_some_and(is_beta_executable);
                #[cfg(windows)]
                let path = {
                    let appdata = env_path("APPDATA").context(
                        "Cannot resolve native data directory: APPDATA is unset or empty",
                    )?;
                    let legacy_home = use_default_compatibility
                        .then(|| env_path("USERPROFILE"))
                        .flatten();
                    resolve_windows_default_data_root(&appdata, legacy_home.as_deref(), beta)
                };
                #[cfg(not(windows))]
                let path = {
                    let home = home()?;
                    #[cfg(target_os = "macos")]
                    if use_default_compatibility && !beta {
                        legacy_user_data = Some(home.join("Library/Application Support/Matou"));
                    }
                    home.join(if beta { ".matou-beta" } else { ".matou" })
                };
                path
            }
        };
        let options = Self {
            data_root,
            workspace: workspace.map_or_else(home, Ok)?,
            shell_home: shell_home.map_or_else(home, Ok)?,
            shell: shell.unwrap_or_else(|| {
                #[cfg(windows)]
                return "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe".into();
                #[cfg(unix)]
                return env_path("SHELL")
                    .filter(|path| {
                        path.is_absolute()
                            && matches!(browser_integration::inspect_executable(path), Ok(true))
                    })
                    .unwrap_or_else(|| "/bin/zsh".into());
                #[cfg(not(any(unix, windows)))]
                PathBuf::from("/bin/zsh")
            }),
        };
        for path in [
            &options.data_root,
            &options.workspace,
            &options.shell_home,
            &options.shell,
        ] {
            if !path.is_absolute() {
                bail!("Native launcher paths must be absolute: {}", path.display());
            }
        }
        // The desktop wrapper hands off the resolved root as an explicit flag.
        #[cfg(target_os = "macos")]
        if let Some(legacy_user_data) = legacy_user_data {
            crate::safe_browser::migrate_legacy_electron_preferences(
                &legacy_user_data,
                &options.data_root,
            );
        }
        Ok(options)
    }
}

#[cfg(any(windows, test))]
fn resolve_windows_default_data_root(appdata: &Path, home: Option<&Path>, beta: bool) -> PathBuf {
    if beta {
        return appdata.join("MatouBeta");
    }
    let native_root = appdata.join("Matou");
    if !native_root.join("matou.sqlite").exists()
        && let Some(legacy_root) = home.map(|home| home.join(".matou"))
        && legacy_root.join("matou.sqlite").exists()
    {
        return legacy_root;
    }
    native_root
}

#[cfg(target_os = "macos")]
fn is_beta_executable(executable: &Path) -> bool {
    let Some(info) = executable
        .parent()
        .and_then(Path::parent)
        .map(|dir| dir.join("Info.plist"))
    else {
        return false;
    };
    info.is_file()
        && std::process::Command::new("/usr/bin/plutil")
            .args([
                "-extract",
                "CFBundleIdentifier",
                "raw",
                "-expect",
                "string",
                "-o",
                "-",
                "--",
            ])
            .arg(info)
            .output()
            .is_ok_and(|output| {
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout)
                        .trim()
                        .ends_with(".beta")
            })
}

#[cfg(windows)]
fn is_beta_executable(executable: &Path) -> bool {
    executable
        .parent()
        .and_then(|dir| std::fs::read(dir.join("resources/version.json")).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .is_some_and(|info| {
            info["appId"]
                .as_str()
                .is_some_and(|id| id.ends_with(".beta"))
        })
}

#[cfg(not(any(target_os = "macos", windows)))]
fn is_beta_executable(_: &Path) -> bool {
    false
}

#[cfg(test)]
mod launch_options_tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_defaults_follow_the_bundle_identifier() -> Result<()> {
        let home = tempfile::tempdir()?;
        let contents = home.path().join("fixture.app/Contents");
        std::fs::create_dir_all(contents.join("MacOS"))?;
        let executable = contents.join("MacOS/fixture");
        let plist = contents.join("Info.plist");
        let env = |key: &str| match key {
            "HOME" => Some(home.path().into()),
            "MATOU_DATA_DIR" => Some(" \t ".into()),
            _ => None,
        };
        for (id, directory) in [
            (None, ".matou"),
            (Some("com.matou.desktop"), ".matou"),
            (Some("com.matou.desktop.beta"), ".matou-beta"),
        ] {
            if let Some(id) = id {
                std::fs::write(
                    &plist,
                    format!(
                        "<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key>\n<string>{id}</string></dict></plist>"
                    ),
                )?;
            }
            let options = LaunchOptions::from_args_with_env([], env, || Some(executable.clone()))?;
            assert_eq!(options.data_root, home.path().join(directory));
            assert_eq!(options.workspace, home.path());
            assert_eq!(options.shell_home, home.path());
            assert_eq!(options.shell, Path::new("/bin/zsh"));
            assert!(!options.data_root.exists());
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_migration_runs_only_for_the_stable_default_root() -> Result<()> {
        for case in [
            "default",
            "explicit",
            "environment",
            "blank environment",
            "beta",
        ] {
            let home = tempfile::tempdir()?;
            let legacy = home.path().join("Library/Application Support/Matou");
            std::fs::create_dir_all(&legacy)?;
            let locale = br#"{"preference":"zh-CN"}"#;
            std::fs::write(legacy.join(LOCALE_FILE), locale)?;
            let data_root = home.path().join(".matou");
            let contents = home.path().join("fixture.app/Contents");
            if case == "beta" {
                std::fs::create_dir_all(contents.join("MacOS"))?;
                std::fs::write(
                    contents.join("Info.plist"),
                    "<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>com.matou.desktop.beta</string></dict></plist>",
                )?;
            }
            let env = |key: &str| match (key, case) {
                ("HOME", _) => Some(home.path().into()),
                ("MATOU_DATA_DIR", "environment") => Some(data_root.clone().into()),
                ("MATOU_DATA_DIR", "blank environment") => Some("  ".into()),
                _ => None,
            };
            let args = if case == "explicit" {
                vec!["--data-root".into(), data_root.clone().into()]
            } else {
                Vec::new()
            };
            let options = LaunchOptions::from_args_with_env(args, env, || {
                Some(contents.join("MacOS/fixture"))
            })?;
            let expected = if case == "default" {
                LocalePreference::Chinese
            } else {
                LocalePreference::System
            };
            assert_eq!(
                read_locale_preference(&options.data_root),
                expected,
                "{case}"
            );
            assert_eq!(std::fs::read(legacy.join(LOCALE_FILE))?, locale);
        }
        Ok(())
    }

    #[test]
    fn windows_defaults_keep_using_the_legacy_database_until_a_native_one_exists() -> Result<()> {
        let home = tempfile::tempdir()?;
        let appdata = home.path().join("AppData/Roaming");
        let legacy_root = home.path().join(".matou");
        let native_root = appdata.join("Matou");
        let resolve = |beta| resolve_windows_default_data_root(&appdata, Some(home.path()), beta);
        assert_eq!(resolve(false), native_root);

        std::fs::create_dir(&legacy_root)?;
        std::fs::write(legacy_root.join("matou.sqlite"), "")?;
        assert_eq!(resolve(false), legacy_root);
        assert_eq!(resolve(true), appdata.join("MatouBeta"));
        assert_eq!(
            resolve_windows_default_data_root(&appdata, None, false),
            native_root
        );

        std::fs::create_dir_all(&native_root)?;
        std::fs::write(native_root.join("matou.sqlite"), "")?;
        assert_eq!(resolve(false), native_root);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn windows_defaults_use_roaming_app_data_and_package_id() -> Result<()> {
        let home = tempfile::tempdir()?;
        let appdata = home.path().join("AppData/Roaming");
        let executable = home.path().join("package/fixture.exe");
        let resources = home.path().join("package/resources");
        std::fs::create_dir_all(&resources)?;
        let env = |key: &str| match key {
            "USERPROFILE" => Some(home.path().into()),
            "APPDATA" => Some(appdata.clone().into()),
            _ => None,
        };
        for (id, directory) in [
            ("com.matou.desktop", "Matou"),
            ("com.matou.desktop.beta", "MatouBeta"),
        ] {
            std::fs::write(
                resources.join("version.json"),
                json!({ "appId": id }).to_string(),
            )?;
            let options = LaunchOptions::from_args_with_env([], env, || Some(executable.clone()))?;
            assert_eq!(options.data_root, appdata.join(directory));
            assert_eq!(options.workspace, home.path());
            assert_eq!(options.shell_home, home.path());
            assert!(!options.data_root.exists());
        }
        Ok(())
    }

    #[test]
    fn data_override_is_trimmed_and_finder_flag_leaves_explicit_options_intact() -> Result<()> {
        let home = tempfile::tempdir()?;
        let override_root = home.path().join("environment data");
        let env = |key: &str| match key {
            "HOME" => Some(home.path().into()),
            "MATOU_DATA_DIR" => Some(format!(" \t{} \n", override_root.display()).into()),
            _ => None,
        };
        let unused_executable = || panic!("data override should skip bundle identification");
        let options = LaunchOptions::from_args_with_env([], env, unused_executable)?;
        assert_eq!(options.data_root, override_root);

        let data = home.path().join("explicit data");
        let workspace = home.path().join("explicit workspace");
        let shell_home = home.path().join("explicit home");
        let shell = home.path().join("explicit shell");
        let args = [
            "-psn_0_98765".into(),
            "--data-root".into(),
            data.clone().into(),
            "--workspace".into(),
            workspace.clone().into(),
            "--shell-home".into(),
            shell_home.clone().into(),
            "--shell".into(),
            shell.clone().into(),
        ];
        let options = LaunchOptions::from_args_with_env(args.clone(), env, unused_executable)?;
        assert_eq!(options.data_root, data);
        assert_eq!(options.workspace, workspace);
        assert_eq!(options.shell_home, shell_home);
        assert_eq!(options.shell, shell);
        LaunchOptions::from_args_with_env(args.clone(), |_| None, unused_executable)?;
        for index in [2, 4, 6, 8] {
            let mut args = args.clone();
            args[index] = "relative".into();
            let error = LaunchOptions::from_args_with_env(args, env, unused_executable)
                .err()
                .unwrap();
            assert!(error.to_string().contains("paths must be absolute"));
        }
        Ok(())
    }

    #[test]
    fn missing_home_explains_which_environment_variable_is_needed() {
        let error = LaunchOptions::from_args_with_env(
            ["--data-root".into(), std::env::temp_dir().into()],
            |_| None,
            || None,
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("HOME is unset or empty"));
    }

    #[cfg(unix)]
    #[test]
    fn default_shell_uses_only_an_absolute_executable_file() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir()?;
        let shell = home.path().join("test-shell");
        let not_executable = home.path().join("not-executable");
        std::fs::write(&shell, "#!/bin/sh\n")?;
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o700))?;
        std::fs::write(&not_executable, "#!/bin/sh\n")?;
        std::fs::set_permissions(&not_executable, std::fs::Permissions::from_mode(0o600))?;
        for (value, expected) in [
            (shell.as_path(), shell.as_path()),
            (not_executable.as_path(), Path::new("/bin/zsh")),
            (
                home.path().join("missing-shell").as_path(),
                Path::new("/bin/zsh"),
            ),
            (home.path(), Path::new("/bin/zsh")),
            (Path::new("relative-shell"), Path::new("/bin/zsh")),
            (Path::new(""), Path::new("/bin/zsh")),
        ] {
            let options = LaunchOptions::from_args_with_env(
                [],
                |key| match key {
                    "HOME" => Some(home.path().into()),
                    "SHELL" => Some(value.into()),
                    _ => None,
                },
                || None,
            )?;
            assert_eq!(options.shell, expected);
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub enum Command {
    DatabaseRecovery {
        #[serde(rename = "requestId")]
        request_id: String,
        action: DatabaseRecoveryAction,
    },
    History(HistoryRequest),
    Conversation {
        card_id: String,
        action: crate::protocol::ConversationAction,
    },
    ReadOnlyQuery {
        request_id: u64,
        query: ReadOnlyQuery,
    },
    GetClaudeModelCatalog {
        request_id: u64,
    },
    GetClaudeRoleAssignments {
        request_id: u64,
    },
    GetClaudeModelPreferences {
        request_id: u64,
    },
    GetTimeZoneSettings {
        request_id: u64,
    },
    SetTimeZoneSettings {
        request_id: u64,
        #[serde(default)]
        time_zone: Value,
    },
    SetCardDynamicSort {
        request_id: u64,
        enabled: bool,
    },
    SetAgentView {
        mode: ConversationMode,
    },
    AnswerAgentFolder {
        token: String,
        approve: bool,
    },
    SetCardSortMode {
        request_id: u64,
        mode: CardSortMode,
    },
    ReorderSessionCards {
        scene_id: String,
        parent_session_id: Option<String>,
        ordered_session_ids: Vec<String>,
    },
    SetSessionCardWidth {
        scene_id: String,
        session_id: String,
        #[serde(default, serialize_with = "serialize_card_width")]
        custom_width: Option<f64>,
    },
    SaveClaudeAllocation {
        request_id: u64,
        assignments: Value,
        web_search: Option<Value>,
        all_provider_id: Option<String>,
    },
    SetClaudeRoleAssignments {
        request_id: u64,
        assignments: Value,
        #[serde(
            rename = "webSearch",
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "deserialize_present"
        )]
        web_search: Option<Value>,
    },
    SetClaudeModelPreferences {
        request_id: u64,
        assignments: Value,
        #[serde(
            rename = "webSearch",
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "deserialize_present"
        )]
        web_search: Option<Value>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "deserialize_present"
        )]
        compaction: Option<Value>,
    },
    GetProviderSettings {
        request_id: u64,
    },
    CheckDshCompaction {
        request_id: u64,
        choice: AgentChoice,
    },
    SaveAgentAllocation {
        request_id: u64,
        agent: String,
        draft: bool,
        revision: u64,
        allocation: Option<Value>,
    },
    SaveAgentChoice {
        request_id: u64,
        agent: String,
        draft: bool,
        choice: Option<AgentChoice>,
    },
    SaveProvider {
        request_id: u64,
        input: Value,
    },
    FetchProviderModels {
        request_id: u64,
        input: Value,
    },
    DeleteProvider {
        request_id: u64,
        cli: String,
        id: String,
    },
    SetActiveProvider {
        request_id: u64,
        cli: String,
        id: String,
    },
    ConfirmAntigravityRisk {
        request_id: u64,
    },
    StartSubscriptionLogin {
        request_id: u64,
        settings_id: u64,
        provider: SubscriptionProvider,
        chinese: bool,
    },
    GetSubscriptionLoginStatus {
        request_id: u64,
        settings_id: u64,
        attempt_id: String,
    },
    ReopenSubscriptionLogin {
        request_id: u64,
        settings_id: u64,
        attempt_id: String,
        system_browser: bool,
    },
    CancelSubscriptionLogin {
        request_id: u64,
        settings_id: u64,
        attempt_id: Option<String>,
    },
    CommitSubscriptionDraft {
        request_id: u64,
        settings_id: u64,
        attempt_id: String,
        input: Value,
        activate: bool,
    },
    OpenSubscriptionSettings {
        request_id: u64,
        settings_id: u64,
    },
    CloseSubscriptionSettings {
        request_id: u64,
        settings_id: u64,
    },
    RefreshSubscriptionModels {
        request_id: u64,
        settings_id: u64,
        provider_id: String,
    },
    RefreshSubscriptionAccounts {
        request_id: u64,
        settings_id: u64,
        provider_id: String,
    },
    SwitchSubscriptionAccount {
        request_id: u64,
        settings_id: u64,
        provider_id: String,
        account_id: String,
    },
    RemoveSubscriptionAccount {
        request_id: u64,
        settings_id: u64,
        provider_id: String,
        account_id: String,
    },
    Search {
        session_id: String,
        request: SearchRequest,
    },
    ClearSearch {
        session_id: String,
    },
    ScrollSelection {
        session_id: String,
        lines: i32,
    },
    Select {
        session_id: String,
        action: SelectionAction,
    },
    CopySelection {
        session_id: String,
        request_id: u64,
        interrupt_if_empty: bool,
    },
    AgentSetupInput { session_id:String, request_id:u64, bytes:Vec<u8> },
    Input {
        session_id: String,
        bytes: Vec<u8>,
        defer_ordering: bool,
    },
    Resize {
        session_id: String,
        cols: u16,
        rows: u16,
        cell_width_px: u32,
        cell_height_px: u32,
    },
    Scroll {
        session_id: String,
        lines: i32,
    },
    ScrollTo {
        session_id: String,
        row: u64,
        request_id: u64,
        /// The desktop already resolved the track position to a viewport row.
        #[serde(default)]
        pixel_target: bool,
    },
    Theme {
        session_id: String,
        theme: Theme,
    },
    Applied {
        session_id: String,
        sequence: u64,
    },
    RetryStorage {
        session_id: String,
    },
    EndStorage {
        session_id: String,
    },
    RetryRecovery {
        session_id: String,
    },
    RestartSession {
        session_id: String,
    },
    RestoreSessionEnvironment {
        request_id: u64,
        session_id: String,
    },
    LocateSessionEnvironment {
        request_id: u64,
        session_id: String,
        path: PathBuf,
    },
    HandoffSessionEnvironment {
        request_id: u64,
        session_id: String,
        target: SessionEnvironmentTarget,
    },
    GetClaudeQuotaRecovery {
        request_id: u64,
        session_id: String,
    },
    ApplyClaudeQuotaRecovery {
        request_id: u64,
        session_id: String,
        role: String,
        provider_id: String,
        model: String,
        effort: String,
    },
    #[serde(skip)]
    CommitClaudeQuotaRecovery {
        request_id: u64,
        session_id: String,
        role: String,
        target: Value,
        binding_id: String,
        issue: Value,
    },
    RetryProviderRestore {
        session_id: String,
    },
    StartFreshProviderSession {
        session_id: String,
    },
    SwitchClaudeInPlace {
        model: String,
        effort: Option<String>,
        request_id: u64,
        session_id: String,
        run_id: String,
        binding_id: String,
        revision: u64,
    },
    InspectAgentModels {
        request_id: u64,
        session_id: String,
    },
    AutoCompactAgentSession {
        session_id: String,
        run_id: String,
        binding_id: String,
        revision: u64,
        target: AgentTarget,
        turn_id: u64,
    },
    CompactAgentSession {
        request_id: u64,
        session_id: String,
        run_id: String,
        binding_id: String,
        revision: u64,
        target: AgentTarget,
    },
    SetSessionEffort {
        request_id: u64,
        session_id: String,
        run_id: String,
        binding_id: String,
        revision: u64,
        target: AgentTarget,
        role: Option<String>,
        level: Option<String>,
    },
    ConfirmAgentModelSwitch {
        request_id: u64,
        session_id: String,
        run_id: String,
        binding_id: String,
        revision: u64,
        target: AgentTarget,
    },
    SetProviderPermissionMode {
        session_id: String,
        mode: String,
    },
    ListProviderSessions {
        cwd: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_root: Option<String>,
    },
    GetProviderSession {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<u64>,
        cwd: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_root: Option<String>,
        provider_session_id: String,
        start_event_index: Option<i64>,
        limit: Option<i64>,
    },
    GetDeferredRecoveryPreview {
        session_id: String,
    },
    LoadProviderSession {
        session_id: String,
        provider_session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        takeover_from: Option<String>,
    },
    ProjectSessionCatalog {
        request_id: u64,
        provider: ProjectSessionProvider,
        cwd: String,
        workspace_root: Option<String>,
        operation: ProjectSessionCatalogOperation,
    },
    ListCodexSessions {
        request_id: u64,
        cwd: String,
        query: String,
        full_text: bool,
        offset: Option<i64>,
        limit: Option<i64>,
    },
    GetCodexSession {
        request_id: u64,
        cwd: String,
        provider_session_id: String,
        start_event_index: Option<i64>,
        around_event_index: Option<i64>,
        limit: Option<i64>,
    },
    SearchCodexSession {
        request_id: u64,
        cwd: String,
        provider_session_id: String,
        query: String,
        offset: Option<i64>,
        limit: Option<i64>,
    },
    LoadCodexSession {
        session_id: String,
        provider_session_id: String,
    },
    ListDshSessions {
        request_id: u64,
        cwd: String,
        query: String,
        full_text: bool,
        offset: Option<i64>,
        limit: Option<i64>,
    },
    GetDshSession {
        request_id: u64,
        cwd: String,
        provider_session_id: String,
        before_event_index: Option<i64>,
        around_event_index: Option<i64>,
        limit: Option<i64>,
    },
    SearchDshSession {
        request_id: u64,
        cwd: String,
        provider_session_id: String,
        query: String,
        offset: Option<i64>,
        limit: Option<i64>,
    },
    LoadDshSession {
        request_id: u64,
        session_id: String,
        provider_session_id: String,
    },
    ListAntigravitySessions {
        request_id: u64,
        cwd: String,
        query: String,
        full_text: bool,
        offset: Option<i64>,
        limit: Option<i64>,
    },
    GetAntigravitySession {
        request_id: u64,
        cwd: String,
        provider_session_id: String,
        before_event_index: Option<i64>,
        around_event_index: Option<i64>,
        limit: Option<i64>,
    },
    SearchAntigravitySession {
        request_id: u64,
        cwd: String,
        provider_session_id: String,
        query: String,
        offset: Option<i64>,
        limit: Option<i64>,
    },
    LoadAntigravitySession {
        request_id: u64,
        session_id: String,
        provider_session_id: String,
    },
    GetEnvironmentDiagnostics {
        request_id: u64,
        cwd: PathBuf,
        #[serde(default)]
        repair: Option<crate::protocol::WorktreeRepairQuery>,
    },
    CheckGitRepo {
        request_id: u64,
        cwd: PathBuf,
    },
    GitStatusDetail {
        request_id: u64,
        cwd: PathBuf,
    },
    GitCheckout {
        request_id: u64,
        cwd: PathBuf,
        branch: String,
    },
    GitCreateBranch {
        request_id: u64,
        cwd: PathBuf,
        name: String,
        start_point: Option<String>,
    },
    GitCommit {
        request_id: u64,
        cwd: PathBuf,
        message: String,
        stage_all: bool,
    },
    GitPush {
        request_id: u64,
        cwd: PathBuf,
    },
    GitWorktreeCreate {
        request_id: u64,
        cwd: PathBuf,
        branch: String,
        path: Option<PathBuf>,
    },
    GitWorktreeRemove {
        request_id: u64,
        cwd: PathBuf,
        worktree_path: PathBuf,
    },
    GetEgressStatus {
        request_id: u64,
    },
    RecheckEgress {
        request_id: u64,
    },
    SetEgressExemption {
        request_id: u64,
        family: Family,
    },
    SetEgressRuleMode {
        request_id: u64,
        mode: RuleMode,
    },
    SetEgressProtectionEnabled {
        request_id: u64,
        enabled: bool,
    },
    AcceptEgressBaseline {
        request_id: u64,
        family: Family,
    },
    GetBrowserDiagnostics {
        request_id: u64,
    },
    EvaluateExternalLink {
        request_id: u64,
        url: Option<String>,
        #[serde(default)]
        sign_in: bool,
    },
    GetUpdateStatus {
        request_id: u64,
    },
    CheckForUpdate {
        request_id: u64,
    },
    DownloadUpdate {
        request_id: u64,
    },
    InstallUpdate {
        request_id: u64,
    },
    RunRetentionCleanup {
        request_id: u64,
    },
    GetClaudeAccounts {
        request_id: u64,
    },
    ClaudeAccountCommand {
        request_id: u64,
        action: crate::claude_accounts::ClaudeAccountCommand,
    },
    GetCodexAccounts {
        request_id: u64,
    },
    CodexAccountCommand {
        request_id: u64,
        action: crate::native_accounts::CodexAccountCommand,
    },
    GetAgyAccount {
        request_id: u64,
    },
    AgyAccountCommand {
        request_id: u64,
        action: crate::native_accounts::AgyAccountCommand,
    },
    GetAccountSummary {
        request_id: u64,
    },
    GetAgentHud {
        request_id: u64,
        session_id: String,
        #[serde(default)]
        foreground: bool,
    },
    // Keep the in-process constructors used by the current desktop. The
    // extended wire forms decode under the existing command names.
    #[serde(skip_deserializing)]
    GetSessionHandoffBrief {
        request_id: u64,
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_kind: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        supplement: Option<String>,
    },
    #[serde(skip_deserializing)]
    RescueSessionWithHandoff {
        request_id: u64,
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_kind: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        supplement: Option<String>,
    },
    GetHandoffCapabilities {
        request_id: u64,
        session_id: String,
    },
    #[serde(rename = "GetSessionHandoffBrief")]
    GetSessionHandoffPreview {
        request_id: u64,
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_kind: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        supplement: Option<String>,
        #[serde(default)]
        content_mode: HandoffContentMode,
    },
    #[serde(rename = "RescueSessionWithHandoff")]
    SubmitHandoffPreview {
        request_id: u64,
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_kind: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        supplement: Option<String>,
        #[serde(default)]
        content_mode: HandoffContentMode,
        #[serde(default)]
        resume_native: bool,
        #[serde(default)]
        brief_id: Option<String>,
        #[serde(default)]
        operation_id: Option<String>,
        #[serde(default)]
        origin_canvas_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_workspace: Option<(String, String)>,
    },
    ForkSession {
        scene_id: String,
        source_session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_binding_id: Option<String>,
        placement: ForkPlacement,
        name: String,
        worktree_mode: ForkWorktreeMode,
        submission_key: String,
    },
    RetryFork {
        session_id: String,
    },
    CreateWorkspace {
        root_directory: String,
    },
    SelectWorkspace {
        workspace_id: String,
    },
    RelinkWorkspace {
        workspace_id: String,
        root_directory: String,
    },
    SetWorkspacePinned {
        workspace_id: String,
        pinned: bool,
    },
    ReorderPinnedWorkspace {
        workspace_id: String,
        before_workspace_id: Option<String>,
    },
    RemoveWorkspace {
        workspace_id: String,
    },
    CreateTask {
        workspace_id: String,
    },
    SelectTask {
        task_id: String,
    },
    RenameTask {
        task_id: String,
        title: String,
    },
    SetSessionTitle {
        session_id: String,
        title: Option<String>,
    },
    SetTaskStatus {
        request_id: u64,
        workspace_id: String,
        task_id: String,
        status: String,
        before_task_id: Option<String>,
    },
    SetTaskPinned {
        task_id: String,
        pinned: bool,
    },
    ReorderPinnedTask {
        workspace_id: String,
        task_id: String,
        before_task_id: Option<String>,
    },
    DeleteTask {
        task_id: String,
    },
    CreateCanvas {
        task_id: String,
    },
    CreateAgentSibling {
        scene_id: String,
        source_session_id: String,
        parent_session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume: Option<(String, String)>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text_history: Option<Box<crate::conversation::continuation::TextHistory>>,
    },
    CreateShellSibling {
        scene_id: String,
        source_session_id: String,
        parent_session_id: Option<String>,
    },
    CreatePrimarySessionSibling {
        scene_id: String,
        source_session_id: String,
        parent_session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_kind: Option<String>,
    },
    ReconfigureEmptyCard {
        session_id: String,
        target_kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        draft_text: Option<String>,
    },
    StartFreshConversationInSameDir {
        session_id: String,
    },
    SelectScene {
        scene_id: String,
    },
    RenameScene {
        scene_id: String,
        name: String,
    },
    ReorderScene {
        scene_id: String,
        before_scene_id: Option<String>,
    },
    CloseScene {
        scene_id: String,
        confirmed: bool,
    },
    PreviewSceneClose {
        scene_id: String,
    },
    CloseSessionCard {
        scene_id: String,
        session_id: String,
        confirmed_intent: Option<String>,
        #[serde(default)]
        preserve_scene_on_last_session: bool,
    },
    RemoveSessionBranch {
        scene_id: String,
        session_id: String,
        #[serde(default)]
        scope: RemoveScope,
    },
    FocusSession {
        scene_id: String,
        session_id: String,
    },
    FocusSessionCard {
        scene_id: String,
        session_id: String,
        request_id: u64,
    },
    PutGeometry {
        sequence: u64,
        update: matou_native_core::geometry::GeometryUpdate,
    },
    Refresh,
    #[cfg(all(test, target_os = "macos"))]
    #[serde(skip)]
    TestPause {
        paused: Sender<()>,
        resume: Receiver<()>,
    },
    #[cfg(all(test, target_os = "macos"))]
    #[serde(skip)]
    TestPauseShellWorker {
        session_id: String,
        paused: Sender<()>,
        resume: Receiver<()>,
    },
    #[cfg(all(test, target_os = "macos"))]
    #[serde(skip)]
    TestFreezeShellWrites {
        session_id: String,
        frozen: bool,
        reply: Sender<Result<()>>,
    },
    #[cfg(all(test, target_os = "macos"))]
    #[serde(skip)]
    TestFailPromotionClear {
        session_id: String,
    },
    Shutdown,
}

fn serialize_card_width<S: serde::Serializer>(
    width: &Option<f64>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    // JSON would serialize a non-finite number as null and clear the saved width.
    if width.is_some_and(|width| !width.is_finite()) {
        return Err(serde::ser::Error::custom(
            "Custom card width must be finite",
        ));
    }
    width.serialize(serializer)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecoveryState {
    Deferred,
    Restoring,
    Ready,
    Failed(String),
    StartFailed(String),
    Restarting(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartupBlockKind {
    ReadOnly,
    RecoveryRequired,
    MigrationChecksum,
    Configuration,
    Protocol,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupBlock {
    pub kind: StartupBlockKind,
    pub message: String,
}

pub const STORAGE_RECOVERY_WAITING: &str = "STORAGE_READ_ONLY: database is waiting for recovery";
pub const STORAGE_READ_ONLY: &str = "STORAGE_READ_ONLY";
pub const STORAGE_READ_ONLY_MESSAGE: &str =
    "STORAGE_READ_ONLY: database is open in read-only recovery mode";
pub const STORAGE_READ_ONLY_TITLE: &str = "数据库处于只读恢复模式";
pub const DATABASE_RECOVERY_INTERRUPTED: &str = "数据库恢复操作未完成：Runtime 在恢复操作期间退出";
pub const DATABASE_RECOVERY_NOT_PENDING: &str = "当前没有待处理的数据库恢复操作";
pub const DATABASE_RECOVERY_BUSY: &str = "正在处理数据库恢复，请保持 Matou 开启…";

const MAIN_WINDOW_ID: &str = "main-window-1";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StoragePhase {
    Writable,
    Recovery,
    ReadOnly,
}

impl StoragePhase {
    pub fn accepts(self, command: &Command) -> bool {
        match (self, command) {
            (_, Command::Shutdown) => true,
            (Self::Writable, Command::DatabaseRecovery { .. } | Command::ReadOnlyQuery { .. }) => {
                false
            }
            (Self::Writable, _) | (Self::Recovery, Command::DatabaseRecovery { .. }) => true,
            (
                Self::ReadOnly,
                Command::ReadOnlyQuery { .. }
                | Command::History(_)
                | Command::Conversation {
                    action: crate::protocol::ConversationAction::ReadHistory { .. },
                    ..
                }
                | Command::GetTimeZoneSettings { .. }
                | Command::ListDshSessions { .. }
                | Command::GetDshSession { .. }
                | Command::SearchDshSession { .. }
                | Command::ListAntigravitySessions { .. }
                | Command::GetAntigravitySession { .. }
                | Command::SearchAntigravitySession { .. }
                | Command::GetEnvironmentDiagnostics { .. }
                | Command::CheckGitRepo { .. }
                | Command::GitStatusDetail { .. }
                | Command::GetEgressStatus { .. }
                | Command::GetBrowserDiagnostics { .. }
                | Command::EvaluateExternalLink { .. }
                | Command::GetUpdateStatus { .. }
                | Command::GetAccountSummary { .. }
                | Command::GetAgentHud { .. }
                | Command::GetSessionHandoffBrief { .. }
                | Command::GetSessionHandoffPreview { .. }
                | Command::GetHandoffCapabilities { .. },
            ) => true,
            (
                Self::ReadOnly,
                Command::DatabaseRecovery {
                    action: DatabaseRecoveryAction::ExportRecoveryBundle,
                    ..
                },
            ) => true,
            _ => false,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub enum ReadOnlyQuery {
    Workspace {
        workspace_id: String,
    },
    Task {
        task_id: String,
    },
    Scene {
        scene_id: String,
    },
    Session {
        scene_id: String,
        session_id: String,
    },
}

#[derive(Serialize, Deserialize)]
pub struct ReadOnlyNavigation {
    pub hierarchy: HierarchyResult,
    pub scenes: Vec<Scene>,
    pub graph: Value,
    pub geometry: Vec<matou_native_core::geometry::GeometryUpdate>,
}

#[derive(Serialize, Deserialize)]
pub struct ReadOnlyProjection {
    pub workspaces: Vec<Workspace>,
    pub tasks: Vec<Task>,
    #[serde(default)]
    pub task_activity: Vec<tasks::TaskActivity>,
    pub active: ReadOnlyNavigation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DatabaseRecoveryReason {
    Ownership,
    Wal,
    Integrity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseRecoveryBackup {
    pub id: String,
    pub created_at: i64,
    pub schema_version: i64,
    pub size: u64,
    pub reason: BackupReason,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseRecoveryDetails {
    pub recovery_id: String,
    pub reason: DatabaseRecoveryReason,
    pub durable_database_path: PathBuf,
    pub quarantined_path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ownership_issue: Option<String>,
    pub backups: Vec<DatabaseRecoveryBackup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RecoveryError>,
}

impl From<&RecoveryRequired> for DatabaseRecoveryDetails {
    fn from(recovery: &RecoveryRequired) -> Self {
        Self {
            recovery_id: recovery.recovery_id.clone(),
            reason: match recovery.reason.as_str() {
                "ownership-recovery-required" => DatabaseRecoveryReason::Ownership,
                "wal-recovery-required" => DatabaseRecoveryReason::Wal,
                _ => DatabaseRecoveryReason::Integrity,
            },
            durable_database_path: recovery.durable_database_path.clone(),
            quarantined_path: recovery.quarantined_path.clone(),
            ownership_issue: recovery.ownership_issue.clone(),
            backups: recovery
                .backups
                .iter()
                .map(|backup| DatabaseRecoveryBackup {
                    id: backup.id.clone(),
                    created_at: backup.created_at,
                    schema_version: backup.schema_version,
                    size: backup.size,
                    reason: backup.reason,
                    sha256: backup.sha256.clone(),
                })
                .collect(),
            error: {
                let errors = [
                    &recovery.backup_list_error,
                    &recovery.marker_error,
                    &recovery.move_error,
                ];
                let mut errors = errors.into_iter().flatten();
                errors.next().map(|first| {
                    let mut error = first.clone();
                    for next in errors {
                        error.message.push('；');
                        error.message.push_str(&next.message);
                    }
                    error
                })
            },
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum DatabaseRecoveryAction {
    RestoreBackup {
        backup_id: String,
        #[serde(default)]
        expected_recovery_id: String,
    },
    RetryOpen {
        #[serde(default)]
        expected_recovery_id: String,
    },
    StartEmptyDatabase {
        #[serde(default)]
        expected_recovery_id: String,
    },
    ExportRecoveryBundle,
}

impl DatabaseRecoveryAction {
    pub fn expected_recovery_id(&self) -> Option<&str> {
        match self {
            Self::RetryOpen {
                expected_recovery_id,
            }
            | Self::RestoreBackup {
                expected_recovery_id,
                ..
            }
            | Self::StartEmptyDatabase {
                expected_recovery_id,
            } => Some(expected_recovery_id),
            Self::ExportRecoveryBundle => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseRecoveryResult {
    pub request_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exported_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RecoveryError>,
}

impl DatabaseRecoveryResult {
    pub fn failed(request_id: String, code: &str, message: impl Into<String>) -> Self {
        Self {
            request_id,
            exported_path: None,
            error: Some(RecoveryError {
                code: code.into(),
                message: message.into(),
                retryable: true,
            }),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct GitFailure {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct GitReply {
    pub request_id: u64,
    pub result: Result<GitStatusDetail, GitFailure>,
    pub worktree_session_counts: BTreeMap<PathBuf, usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionEnvironmentReply {
    pub request_id: u64,
    pub session_id: String,
    pub result: EnvironmentChangeResult,
}

#[derive(Serialize, Deserialize)]
pub enum Event {
    StartupBlocked(StartupBlock),
    DatabaseRecoveryRequired(DatabaseRecoveryDetails),
    DatabaseRecoveryResult(DatabaseRecoveryResult),
    StorageCommandRejected {
        request_id: Option<u64>,
        code: String,
        message: String,
    },
    RestoreSessionEnvironmentResult(SessionEnvironmentReply),
    LocateSessionEnvironmentResult(SessionEnvironmentReply),
    HandoffSessionEnvironmentResult(SessionEnvironmentReply),
    GitStatusDetail(GitReply),
    GitCheckout(GitReply),
    GitCreateBranch(GitReply),
    GitCommit(GitReply),
    GitPush(GitReply),
    GitWorktreeCreate(GitReply),
    GitWorktreeRemove(GitReply),
    ReadOnlyReady {
        reason: ReadOnlyReason,
        projection: Result<ReadOnlyProjection, String>,
    },
    ReadOnlyQueryResult {
        request_id: u64,
        result: Result<ReadOnlyNavigation, String>,
    },
    History(HistoryReply),
    Conversation {
        card_id: String,
        update: crate::protocol::ConversationUpdate,
    },
    TimeZoneSettings(TimeZoneSettingsReply),
    CardDynamicSortResult {
        request_id: u64,
        enabled: bool,
        error: Option<String>,
    },
    AgentViewResult {
        mode: ConversationMode,
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<(String, String)>,
    },
    AgentFolderResult {
        confirmed: bool,
    },
    CardSortModeResult {
        request_id: u64,
        mode: CardSortMode,
        error: Option<String>,
    },
    SearchResults {
        session_id: String,
        sequence: u64,
        result: Result<SearchResult, String>,
    },
    Recovery {
        session_id: String,
        state: RecoveryState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        history_gap: Option<crate::history::HistoryGapCode>,
    },
    DeferredRecoveryPreview {
        session_id: String,
        cwd: String,
        preview: Option<RecentReplies>,
    },
    Workspaces(Vec<Workspace>),
    WorkspacePaths(Vec<WorkspacePathState>),
    Tasks(Vec<Task>),
    TaskActivity(Vec<tasks::TaskActivity>),
    WorkspaceActionResult {
        action: String,
        workspace_id: Option<String>,
        error: Option<String>,
    },
    TaskRenameResult {
        task_id: String,
        title: String,
        error: Option<String>,
    },
    SessionTitleResult {
        session_id: String,
        title: Option<String>,
        error: Option<String>,
    },
    Ready {
        hierarchy: HierarchyResult,
        scenes: Vec<Scene>,
        graph: Value,
        geometry: Vec<matou_native_core::geometry::GeometryUpdate>,
    },
    Navigation {
        hierarchy: HierarchyResult,
        scenes: Vec<Scene>,
        graph: Value,
        geometry: Vec<matou_native_core::geometry::GeometryUpdate>,
    },
    NavigationFailed {
        message: String,
        attempted_focus: Option<(String, String)>,
    },
    CardFocusFailed {
        request_id: u64,
        message: String,
    },
    /// Session IDs retired by a navigation command, before its projection.
    ScenesDisposed(Vec<String>),
    SceneClosePreview {
        scene_id: String,
        graph: Value,
        is_last: bool,
    },
    GeometryResult {
        sequence: u64,
        update: matou_native_core::geometry::GeometryUpdate,
        error: Option<String>,
    },
    /// Graph with optional card, provider, catalog and new notification results.
    Graph(Value),
    ClipboardWrite {
        session_id: String,
        text: String,
    },
    Copied {
        request_id: u64,
        text: String,
    },
    Frame {
        session_id: String,
        screen: Screen,
        selection: Option<GridSelection>,
        modes: InputModes,
        sequence: u64,
        /// All absolute scroll requests up to this id preceded the view read.
        scroll_request_id: u64,
    },
    StorageFault {
        session_id: String,
        message: String,
        #[serde(default)]
        retained_bytes: usize,
    },
    StorageRecovered {
        session_id: String,
    },
    StorageEndResult {
        session_id: String,
        result: Result<(), String>,
    },
    Diagnostic(String),
    Closed,
}

/// Offline adapters supplied by the host's caller, never by IPC.
#[derive(Default)]
pub struct OfflineFixtures {
    pub egress_sample: Option<Box<dyn FnMut() -> Result<EgressSample> + Send>>,
    pub dsh_session_root: Option<PathBuf>,
    pub provider_environment: Option<BTreeMap<OsString, OsString>>,
    pub fork_worktree_root: Option<PathBuf>,
    pub fork_setup: Option<Box<dyn Fn(&Path) -> Result<()> + Send>>,
    pub browser_executable: Option<PathBuf>,
    pub claude_accounts_engine: Option<PathBuf>,
    pub update: Option<OfflineUpdate>,
    pub retention: Option<OfflineRetention>,
}

pub struct OfflineUpdate {
    pub manifest: update_download::Manifest,
    pub artifact: Vec<u8>,
}

pub struct OfflineRetention {
    pub directory: tempfile::TempDir,
    pub sessions: Vec<(String, SessionRetention, Vec<IndexedCheckpoint>)>,
}

impl update_download::UpdateFetcher for OfflineUpdate {
    fn installer_extension(&self) -> &'static str {
        if cfg!(windows) { "exe" } else { "dmg" }
    }

    fn check(
        &self,
        _: &url::Url,
    ) -> std::result::Result<update_download::Manifest, update_download::UpdateError> {
        Ok(self.manifest.clone())
    }

    fn fetch(
        &self,
        _: &update_download::ManualDownload,
    ) -> std::io::Result<update_download::DownloadResponse> {
        Ok(update_download::DownloadResponse {
            status: 200,
            content_length: Some(self.artifact.len() as u64),
            body: Some(Box::new(std::io::Cursor::new(self.artifact.clone()))),
        })
    }

    fn download_automatic(
        &self,
        _: &update_download::Release,
        _: &mut dyn FnMut(update_download::Progress),
    ) -> std::result::Result<(), update_download::DownloadError> {
        Err(update_download::DownloadError::Rejected(
            "Offline updates use manual verification".into(),
        ))
    }
}

struct RuntimeWiring {
    restore_verification_v1: bool,
    composer_v1: bool,
    fixtures: OfflineFixtures,
    dsh: Option<DshSessionCatalog>,
    antigravity: AntigravityCatalog,
    update: Arc<update_download::UpdateManager>,
    live_update: Option<LiveUpdate>,
    next_egress_attempt: u64,
    live_egress: Option<LiveEgress>,
    claude_accounts: Option<crate::claude_accounts::AccountWorker>,
    native_accounts: Option<crate::native_accounts::NativeAccountWorker>,
    subscriptions: Option<Arc<SubscriptionService>>,
}

impl Drop for RuntimeWiring {
    fn drop(&mut self) {
        drop(self.live_update.take());
        if let Some(service) = &self.subscriptions {
            service.shutdown();
        }
    }
}

const AUTO_UPDATE_INITIAL_DELAY: Duration = Duration::from_secs(15);
const AUTO_UPDATE_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);

enum UpdateJob {
    BackgroundCheck,
    Interactive { kind: &'static str, request_id: u64 },
}

struct AutoUpdateSchedule {
    stop: Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl AutoUpdateSchedule {
    fn start(
        initial_delay: Duration,
        interval: Duration,
        worker: Sender<UpdateJob>,
    ) -> Result<Self> {
        let (stop, stopped) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("matou-update-timer".into())
            .spawn(move || {
                let mut delay = initial_delay;
                while stopped.recv_timeout(delay) == Err(mpsc::RecvTimeoutError::Timeout) {
                    if worker.send(UpdateJob::BackgroundCheck).is_err() {
                        break;
                    }
                    delay = interval;
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for AutoUpdateSchedule {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct LiveUpdate {
    platform: Platform,
    open_installers: bool,
    background_checks: bool,
    schedule: Option<AutoUpdateSchedule>,
    worker: Option<Sender<UpdateJob>>,
}

impl LiveUpdate {
    fn start_background(
        &mut self,
        initial_delay: Duration,
        interval: Duration,
        update: &Arc<update_download::UpdateManager>,
        data_root: &Path,
        events: &async_channel::Sender<Event>,
    ) -> Result<()> {
        if self.background_checks && self.schedule.is_none() {
            let worker = self.worker(update, data_root, events)?.clone();
            self.schedule = Some(AutoUpdateSchedule::start(initial_delay, interval, worker)?);
        }
        Ok(())
    }

    fn worker(
        &mut self,
        update: &Arc<update_download::UpdateManager>,
        data_root: &Path,
        events: &async_channel::Sender<Event>,
    ) -> Result<&Sender<UpdateJob>> {
        if self.worker.is_none() {
            let (commands, requests) = mpsc::channel();
            let update = Arc::clone(update);
            let events = events.clone();
            let data_root = data_root.to_owned();
            let files = update_download::LocalUpdateFiles::new(data_root.join("updates"));
            let platform = self.platform;
            let open_installers = self.open_installers;
            thread::Builder::new()
                .name("matou-update".into())
                .spawn(move || {
                    let fetcher = update_http::HttpUpdateFetcher::new(platform);
                    for job in requests {
                        let publish = |state| {
                            let _ = events.send_blocking(update_status_changed(state));
                        };
                        let UpdateJob::Interactive { kind, request_id } = job else {
                            match &fetcher {
                                Ok(fetcher) => {
                                    if let Some(Err(error)) =
                                        update.check_background(fetcher, || now() as u64, publish)
                                    {
                                        eprintln!(
                                            "[update] Background check failed: {}",
                                            error.message
                                        );
                                    }
                                }
                                Err(error) => {
                                    eprintln!("[update] Could not start update worker: {error}")
                                }
                            }
                            continue;
                        };
                        let result = if kind == "updateInstallResult" {
                            install_update(&update, &data_root, open_installers)
                        } else {
                            match &fetcher {
                                Ok(fetcher) => {
                                    if kind == "updateCheckResult" {
                                        update.check(
                                            fetcher,
                                            || now() as u64,
                                            |ms| thread::sleep(Duration::from_millis(ms)),
                                            publish,
                                        );
                                    } else {
                                        update.download(fetcher, &files, || now() as u64, publish);
                                    }
                                    Ok(json!(update.state()))
                                }
                                Err(error) => {
                                    Err(anyhow!("Could not start update worker: {error}"))
                                }
                            }
                        };
                        if events
                            .send_blocking(wiring_result(kind, request_id, result))
                            .is_err()
                        {
                            break;
                        }
                    }
                })?;
            self.worker = Some(commands);
        }
        Ok(self.worker.as_ref().unwrap())
    }
}

fn update_status_changed(state: update_download::UpdateState) -> Event {
    wiring_result("updateStatusChanged", 0, Ok(json!(state)))
}

fn install_update(
    update: &update_download::UpdateManager,
    data_root: &Path,
    open_installers: bool,
) -> Result<Value> {
    update.open_downloaded_installer(data_root, |path| {
        if open_installers {
            update_download::open_installer(path)?;
        }
        Ok(())
    })?;
    Ok(json!({"ok": true}))
}

struct LiveEgress {
    sampler: LiveEgressSampler,
    next_check: Instant,
    in_flight: bool,
    first_sample: bool,
    status_requests: Vec<u64>,
    recheck_requests: Vec<u64>,
}

impl LiveEgress {
    fn start(
        data_root: PathBuf,
        subscriptions: Option<Arc<SubscriptionService>>,
    ) -> Result<Option<Self>> {
        let Some(sampler) = LiveEgressSampler::start(data_root, subscriptions)? else {
            return Ok(None);
        };
        let mut live = Self {
            sampler,
            next_check: Instant::now() + egress_probe::LIVE_RECHECK_INTERVAL,
            in_flight: false,
            first_sample: true,
            status_requests: Vec::new(),
            recheck_requests: Vec::new(),
        };
        live.request_check()?;
        Ok(Some(live))
    }

    fn request_check(&mut self) -> Result<()> {
        if !self.in_flight {
            self.sampler.request()?;
            self.in_flight = true;
        }
        Ok(())
    }

    fn handle(&mut self, command: &Command) -> bool {
        match command {
            // Desktop asks once when Ready arrives. Keep that request pending
            // until the first sample so the existing reply updates its footer.
            Command::GetEgressStatus { request_id } if self.first_sample => {
                self.status_requests.push(*request_id);
            }
            Command::RecheckEgress { request_id } => {
                self.recheck_requests.push(*request_id);
            }
            _ => return false,
        }
        true
    }

    fn poll(
        &mut self,
        owner: &mut ShellOwner,
        accounts: Option<&crate::claude_accounts::AccountWorker>,
    ) -> Result<Option<Result<Value>>> {
        match self.sampler.samples.try_recv() {
            Ok(sample) => {
                self.in_flight = false;
                self.first_sample = false;
                return Ok(Some(
                    apply_egress_sample(owner, sample, accounts)
                        .map(|()| egress_projection(owner.egress().status())),
                ));
            }
            Err(mpsc::TryRecvError::Disconnected) => bail!("Egress sampling worker stopped"),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let time = Instant::now();
        let periodic = !self.in_flight && self.next_check <= time;
        if periodic {
            self.next_check = time + egress_probe::LIVE_RECHECK_INTERVAL;
        }
        if periodic
            || !self.recheck_requests.is_empty()
            || owner
                .egress()
                .recovery_deadline()
                .is_some_and(|due| due <= now() as u64)
        {
            self.request_check()?;
        }
        Ok(None)
    }

    fn replies(&mut self, result: Result<Value>) -> Vec<Event> {
        let reply = |kind, request_id| {
            wiring_result(
                kind,
                request_id,
                result
                    .as_ref()
                    .cloned()
                    .map_err(|error| anyhow!("{error:#}")),
            )
        };
        let mut replies = vec![reply("egressStatusChanged", 0)];
        replies.extend(
            self.status_requests
                .drain(..)
                .map(|id| reply("egressStatusResult", id)),
        );
        replies.extend(
            self.recheck_requests
                .drain(..)
                .map(|id| reply("egressRecheckResult", id)),
        );
        replies
    }
}

fn wiring_result(kind: &str, request_id: u64, result: Result<Value>) -> Event {
    Event::Graph(match result {
        Ok(result) => json!({"type": kind, "requestId": request_id, "result": result}),
        Err(error) => json!({"type": kind, "requestId": request_id, "error": format!("{error:#}")}),
    })
}

pub(crate) fn handoff_brief_value(session_id: &str, brief: &HandoffBrief) -> Value {
    json!({
        "sessionId": session_id,
        "markdown": brief.markdown,
        "modifiedFiles": brief.modified_files,
        "logIds": brief.log_ids,
        "contextPercent": brief.context_percent,
        "sourceKind": brief.source_kind,
        "targetKind": brief.target_kind,
        "sourceSessionId": brief.source_session_id,
        "providerSessionId": brief.provider_session_id,
        "cwd": brief.cwd,
        "branch": brief.branch,
        "transcriptPath": brief.transcript_path,
        "turnCount": brief.turn_count,
        "includedTurns": brief.included_turns,
        "modifiedFileCount": brief.modified_file_count,
        "recentToolCount": brief.recent_tool_count,
        "logIdCount": brief.log_id_count,
        "estimatedChars": brief.estimated_chars,
        "sourceBusy": brief.source_busy,
        "gitSnapshotTimedOut": brief.git_snapshot_timed_out,
        "transcriptUnavailable": brief.transcript_unavailable,
        "redactionCount": brief.redaction_count,
        "warnings": brief.warnings,
        "coverageNotes": brief.coverage_notes,
        "contentMode": brief.content_mode,
        "modifiedFileGroups": brief.modified_file_groups,
        "snapshot": brief.snapshot,
        "nativeResume": brief.native_resume,
        "resumeBoundary": brief.resume_boundary,
        "briefId": brief.brief_id,
        "capabilities": brief.capabilities,
        "gitUnavailable": brief.git_unavailable,
    })
}

fn git_reply_event(command: &Command) -> Option<(u64, fn(GitReply) -> Event)> {
    Some(match command {
        Command::GitStatusDetail { request_id, .. } => (*request_id, Event::GitStatusDetail),
        Command::GitCheckout { request_id, .. } => (*request_id, Event::GitCheckout),
        Command::GitCreateBranch { request_id, .. } => (*request_id, Event::GitCreateBranch),
        Command::GitCommit { request_id, .. } => (*request_id, Event::GitCommit),
        Command::GitPush { request_id, .. } => (*request_id, Event::GitPush),
        Command::GitWorktreeCreate { request_id, .. } => (*request_id, Event::GitWorktreeCreate),
        Command::GitWorktreeRemove { request_id, .. } => (*request_id, Event::GitWorktreeRemove),
        _ => return None,
    })
}

fn git_session_directories(data_root: &Path) -> Result<Vec<Vec<PathBuf>>> {
    let connection = startup::open_read_only(&data_root.join("matou.sqlite"))?;
    let mut statement = connection.prepare(
        "SELECT session.cwd, context.cwd
         FROM sessions AS session
         LEFT JOIN execution_contexts AS context ON context.id = session.execution_context_id
         WHERE session.archived_at IS NULL",
    )?;
    let rows = statement.query_map([], |row| {
        Ok([row.get::<_, Option<String>>(0)?, row.get(1)?])
    })?;
    rows.map(|row| {
        Ok(row?
            .into_iter()
            .flatten()
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .map(|path| path.canonicalize().unwrap_or(path))
            .collect())
    })
    .collect()
}

fn git_session_count(directories: &[Vec<PathBuf>], worktree: &Path) -> usize {
    directories
        .iter()
        .filter(|session| session.iter().any(|cwd| cwd.starts_with(worktree)))
        .count()
}

fn run_git_command(command: &Command, data_root: &Path) -> Option<Event> {
    let (request_id, event) = git_reply_event(command)?;
    let result = (|| {
        let status = match command {
            Command::GitStatusDetail { cwd, .. } => git_repo::git_status_detail(cwd),
            Command::GitCheckout { cwd, branch, .. } => git_repo::git_checkout(cwd, branch),
            Command::GitCreateBranch {
                cwd,
                name,
                start_point,
                ..
            } => git_repo::git_create_branch(cwd, name, start_point.as_deref()),
            Command::GitCommit {
                cwd,
                message,
                stage_all,
                ..
            } => git_repo::git_commit(cwd, message, *stage_all),
            Command::GitPush { cwd, .. } => git_repo::git_push(cwd),
            Command::GitWorktreeCreate {
                cwd, branch, path, ..
            } => {
                let default_path;
                let path = if let Some(path) = path {
                    path
                } else {
                    let root = data_root.join("worktrees");
                    std::fs::create_dir_all(&root)?;
                    ensure!(
                        !root.symlink_metadata()?.is_symlink(),
                        "Worktree directory is a symlink"
                    );
                    default_path = root.join(id());
                    &default_path
                };
                git_repo::git_worktree_create(cwd, branch, Some(path))
            }
            Command::GitWorktreeRemove {
                cwd, worktree_path, ..
            } => {
                let path = cwd.join(worktree_path);
                let target = path.canonicalize().unwrap_or(path);
                if git_session_count(&git_session_directories(data_root)?, &target) > 0 {
                    return Err(GitActionError("GIT_WORKTREE_IN_USE").into());
                }
                git_repo::git_worktree_remove(cwd, worktree_path)
            }
            _ => unreachable!("not a Git command"),
        }?;
        Ok(status)
    })();
    let worktree_session_counts = result
        .as_ref()
        .ok()
        .and_then(|status| {
            let directories = git_session_directories(data_root).ok()?;
            Some(
                status
                    .worktrees
                    .iter()
                    .map(|worktree| {
                        (
                            worktree.path.clone(),
                            git_session_count(&directories, &worktree.path),
                        )
                    })
                    .collect(),
            )
        })
        .unwrap_or_default();
    Some(event(GitReply {
        request_id,
        result: result.map_err(|error: anyhow::Error| {
            let code = error
                .downcast_ref::<GitActionError>()
                .map_or("GIT_OPERATION_FAILED", |error| error.0);
            GitFailure {
                code: code.into(),
                message: format!("{error:#}"),
            }
        }),
        worktree_session_counts,
    }))
}

// Desktop treats any Graph event as a replacement for its active scene.
fn with_graph_projection(reply: Event, mut projection: Value) -> Event {
    match reply {
        Event::Graph(Value::Object(fields)) => {
            if let Some(graph) = projection.as_object_mut() {
                graph.extend(fields);
                Event::Graph(projection)
            } else {
                Event::Graph(Value::Object(fields))
            }
        }
        other => other,
    }
}

impl RuntimeWiring {
    fn new(fixtures: OfflineFixtures, shell_home: &Path, live_services: bool) -> Result<Self> {
        let dsh = fixtures
            .dsh_session_root
            .clone()
            .or_else(dsh_catalog::default_session_root)
            .map(DshSessionCatalog::new);
        let environment = fixtures
            .provider_environment
            .clone()
            .unwrap_or_else(|| std::env::vars_os().collect());
        let mut antigravity =
            AntigravityCatalog::new(antigravity_catalog::catalog_root(shell_home, &environment));
        if antigravity_launch::env_value(&environment, "MATOU_LOCALE")
            .is_some_and(|value| value == "en")
        {
            antigravity = antigravity.with_english_titles();
        }
        let platform = if cfg!(target_os = "macos") {
            Platform::Darwin
        } else if cfg!(windows) {
            Platform::Win32
        } else {
            Platform::Linux
        };
        let (settings, live_update) = if fixtures.update.is_some() {
            (
                update_http::UpdateSettings {
                    feed: FeedConfiguration::resolve(None, None, None),
                    version: None,
                    enabled: update_policy::update_checks_enabled(true, None),
                },
                None,
            )
        } else {
            let executable = std::env::current_exe().ok();
            let settings =
                update_http::UpdateSettings::for_executable(executable.as_deref(), |key| {
                    antigravity_launch::env_value(&environment, key)
                        .and_then(|value| value.to_str())
                        .map(String::from)
                });
            // The hidden desktop probes launch the standalone Runtime.
            let open_installers = live_services
                && !cfg!(test)
                && [
                    "MATOU_DAG_WINDOW_PROBE",
                    "MATOU_WINDOW_REGISTRY_PROBE",
                    "MATOU_README_CAPTURE",
                ]
                .iter()
                .all(|name| antigravity_launch::env_value(&environment, name).is_none());
            let live = LiveUpdate {
                platform,
                open_installers,
                background_checks: open_installers
                    && settings.enabled
                    && antigravity_launch::env_value(&environment, "MATOU_UPDATE_DISABLED")
                        .is_none_or(|value| value != "1"),
                schedule: None,
                worker: None,
            };
            (settings, Some(live))
        };
        let version = settings
            .version
            .as_deref()
            .unwrap_or(env!("CARGO_PKG_VERSION"));
        let update = Arc::new(update_download::UpdateManager::new_live(
            CurrentVersion::parse(version)?,
            update_download::UpdateOptions {
                feed: settings.feed,
                platform,
                arch: if cfg!(target_arch = "aarch64") {
                    Architecture::Arm64
                } else {
                    Architecture::X64
                },
                enabled: settings.enabled,
                install_mode: InstallMode::Manual,
                locale: UpdateLocale::default(),
            },
        ));
        Ok(Self {
            fixtures,
            restore_verification_v1: false,
            composer_v1: false,
            dsh,
            antigravity,
            update,
            live_update,
            next_egress_attempt: 0,
            live_egress: None,
            claude_accounts: None,
            native_accounts: None,
            subscriptions: None,
        })
    }

    fn dispatch_live_update(
        &mut self,
        command: &Command,
        data_root: &Path,
        events: &async_channel::Sender<Event>,
    ) -> bool {
        let Some(live) = &mut self.live_update else {
            return false;
        };
        let (kind, request_id) = match command {
            Command::CheckForUpdate { request_id } => ("updateCheckResult", *request_id),
            Command::DownloadUpdate { request_id } => ("updateDownloadResult", *request_id),
            Command::InstallUpdate { request_id } => ("updateInstallResult", *request_id),
            _ => return false,
        };
        let queued = live
            .worker(&self.update, data_root, events)
            .and_then(|worker| {
                worker
                    .send(UpdateJob::Interactive { kind, request_id })
                    .context("Update worker is unavailable")
            });
        if let Err(error) = queued {
            let _ = events.send_blocking(wiring_result(kind, request_id, Err(error)));
        }
        true
    }

    fn send_claude_account(
        &self,
        request_id: u64,
        action: crate::claude_accounts::ClaudeAccountCommand,
        send: &async_channel::Sender<Event>,
        projection: impl FnOnce() -> Result<Value>,
    ) -> Result<()> {
        if !self
            .claude_accounts
            .as_ref()
            .is_some_and(|worker| worker.send(request_id, action))
        {
            let reply = wiring_result(
                "claudeAccountsResult",
                request_id,
                Err(anyhow::anyhow!("runtime")),
            );
            send.send_blocking(with_graph_projection(reply, projection()?))?;
        }
        Ok(())
    }

    fn catalog(&mut self) -> Result<&mut DshSessionCatalog> {
        self.dsh
            .as_mut()
            .context("DSH session directory is unavailable")
    }

    fn poll_egress(&mut self, owner: &mut ShellOwner) -> Result<()> {
        let time = now() as u64;
        if time >= self.next_egress_attempt
            && owner
                .egress()
                .recovery_deadline()
                .is_some_and(|deadline| deadline <= time)
            && let Some(sampler) = &mut self.fixtures.egress_sample
        {
            self.next_egress_attempt = time.saturating_add(egress_probe::RECOVERY_CONFIRM_MS);
            apply_egress_sample(owner, sampler()?, self.claude_accounts.as_ref())?;
        }
        Ok(())
    }

    fn handle(
        &mut self,
        command: &Command,
        data_root: &Path,
        owner: Option<&mut ShellOwner>,
    ) -> Option<Event> {
        if let Some(reply) = run_git_command(command, data_root) {
            return Some(reply);
        }
        let (kind, request_id, result) = match command {
            Command::ListDshSessions {
                request_id,
                cwd,
                query,
                full_text,
                offset,
                limit,
            } => (
                "dshSessionListResult",
                *request_id,
                (|| {
                    let titles = owner
                        .as_deref()
                        .map(|owner| owner.provider_session_manual_titles("dsh"))
                        .transpose()
                        .context("Could not read manual DSH session titles")?
                        .unwrap_or_default();
                    let title_for_session = |id: &str| titles.get(id).cloned();
                    Ok(serde_json::to_value(self.catalog()?.list(
                        Path::new(cwd),
                        dsh_catalog::ListOptions {
                            query,
                            scope: if *full_text {
                                dsh_catalog::SearchScope::All
                            } else {
                                dsh_catalog::SearchScope::Metadata
                            },
                            offset: *offset,
                            limit: *limit,
                            title_for_session: Some(&title_for_session),
                            ..Default::default()
                        },
                    )?)?)
                })(),
            ),
            Command::GetDshSession {
                request_id,
                cwd,
                provider_session_id,
                before_event_index,
                around_event_index,
                limit,
            } => (
                "dshSessionDetailResult",
                *request_id,
                (|| {
                    Ok(serde_json::to_value(self.catalog()?.detail(
                        Path::new(cwd),
                        provider_session_id,
                        dsh_catalog::DetailOptions {
                            before_event_index: *before_event_index,
                            around_event_index: *around_event_index,
                            limit: *limit,
                            ..Default::default()
                        },
                    )?)?)
                })(),
            ),
            Command::SearchDshSession {
                request_id,
                cwd,
                provider_session_id,
                query,
                offset,
                limit,
            } => (
                "dshSessionSearchResult",
                *request_id,
                (|| {
                    Ok(serde_json::to_value(self.catalog()?.search(
                        Path::new(cwd),
                        provider_session_id,
                        query,
                        *offset,
                        *limit,
                    )?)?)
                })(),
            ),
            Command::ListAntigravitySessions {
                request_id,
                cwd,
                query,
                full_text,
                offset,
                limit,
            } => (
                "antigravitySessionListResult",
                *request_id,
                (|| {
                    let titles = owner
                        .as_deref()
                        .map(|owner| owner.provider_session_manual_titles("antigravity"))
                        .transpose()
                        .context("Could not read manual Antigravity session titles")?
                        .unwrap_or_default();
                    let title_for_session = |id: &str| titles.get(id).cloned();
                    Ok(serde_json::to_value(self.antigravity.list(
                        Path::new(cwd),
                        antigravity_catalog::ListOptions {
                            query,
                            scope: if *full_text {
                                antigravity_catalog::SearchScope::All
                            } else {
                                antigravity_catalog::SearchScope::Metadata
                            },
                            offset: offset.unwrap_or_default(),
                            limit: *limit,
                            title_for_session: Some(&title_for_session),
                            ..Default::default()
                        },
                    )?)?)
                })(),
            ),
            Command::GetAntigravitySession {
                request_id,
                cwd,
                provider_session_id,
                before_event_index,
                around_event_index,
                limit,
            } => (
                "antigravitySessionDetailResult",
                *request_id,
                (|| {
                    Ok(serde_json::to_value(self.antigravity.detail(
                        Path::new(cwd),
                        provider_session_id,
                        antigravity_catalog::DetailOptions {
                            before_event_index: *before_event_index,
                            around_event_index: *around_event_index,
                            limit: *limit,
                            ..Default::default()
                        },
                    )?)?)
                })(),
            ),
            Command::SearchAntigravitySession {
                request_id,
                cwd,
                provider_session_id,
                query,
                offset,
                limit,
            } => (
                "antigravitySessionSearchResult",
                *request_id,
                (|| {
                    Ok(serde_json::to_value(self.antigravity.search(
                        Path::new(cwd),
                        provider_session_id,
                        query,
                        offset.unwrap_or_default(),
                        *limit,
                    )?)?)
                })(),
            ),
            Command::GetEnvironmentDiagnostics {
                request_id,
                cwd,
                repair,
            } => (
                "environmentDiagnosticsResult",
                *request_id,
                environment_diagnostics(cwd, repair.as_ref()),
            ),
            Command::CheckGitRepo { request_id, cwd } => (
                "gitRepoResult",
                *request_id,
                Repository::discover(cwd).and_then(|repo| {
                    let branches = repo.as_ref().and_then(|repo| repo.local_branches().ok());
                    let mut value = git_projection(repo);
                    if let Some(branches) = branches {
                        value["branches"] = json!(
                            branches
                                .branches
                                .into_iter()
                                .map(|branch| json!({
                                    "name": branch.name, "current": branch.current,
                                    "checkedOutPath": branch.checked_out_path,
                                }))
                                .collect::<Vec<_>>()
                        );
                    }
                    Ok(value)
                }),
            ),
            Command::GetEgressStatus { request_id } => {
                let status = owner.map_or_else(
                    || EgressMonitor::default().status(),
                    |owner| owner.egress().status(),
                );
                (
                    "egressStatusResult",
                    *request_id,
                    Ok(egress_projection(status)),
                )
            }
            Command::RecheckEgress { request_id } => {
                let result = (|| {
                    let owner = owner.context("Runtime is read-only")?;
                    let sample = self
                        .fixtures
                        .egress_sample
                        .as_mut()
                        .context("Offline egress sample unavailable")?(
                    )?;
                    apply_egress_sample(owner, sample, self.claude_accounts.as_ref())?;
                    Ok(egress_projection(owner.egress().status()))
                })();
                ("egressRecheckResult", *request_id, result)
            }
            Command::SetEgressExemption { request_id, family } => {
                let result = (|| {
                    let owner = owner.context("Runtime is read-only")?;
                    owner.exempt_egress(*family)?;
                    Ok(egress_projection(owner.egress().status()))
                })();
                ("egressExemptionResult", *request_id, result)
            }
            Command::SetEgressRuleMode { request_id, mode } => {
                let result = (|| {
                    let owner = owner.context("Runtime is read-only")?;
                    owner.set_egress_rule_mode(*mode)?;
                    Ok(egress_projection(owner.egress().status()))
                })();
                ("egressRuleModeResult", *request_id, result)
            }
            Command::SetEgressProtectionEnabled {
                request_id,
                enabled,
            } => {
                let result = (|| {
                    let owner = owner.context("Runtime is read-only")?;
                    owner.set_egress_protection(*enabled)?;
                    Ok(egress_projection(owner.egress().status()))
                })();
                ("egressProtectionEnabledResult", *request_id, result)
            }
            Command::AcceptEgressBaseline { request_id, family } => {
                let result = (|| {
                    let owner = owner.context("Runtime is read-only")?;
                    owner.accept_egress_baseline(*family)?;
                    Ok(egress_projection(owner.egress().status()))
                })();
                ("egressBaselineResult", *request_id, result)
            }
            Command::GetBrowserDiagnostics { request_id } => (
                "browserDiagnosticsResult",
                *request_id,
                Ok(browser_diagnostics(
                    data_root,
                    self.fixtures.browser_executable.as_deref(),
                )),
            ),
            Command::EvaluateExternalLink {
                request_id,
                url,
                sign_in,
            } => {
                let source = if *sign_in {
                    LinkSource::SignIn
                } else {
                    LinkSource::External
                };
                let result = match link_routing::route_link(url.as_deref(), source) {
                    Ok(link) => {
                        json!({"allowed": true, "url": link.url(), "route": "controlled-browser"})
                    }
                    Err(reason) => json!({"allowed": false, "reason": format!("{reason:?}")}),
                };
                ("externalLinkResult", *request_id, Ok(result))
            }
            Command::GetUpdateStatus { request_id } => (
                "updateStatusResult",
                *request_id,
                Ok(json!(self.update.state())),
            ),
            Command::CheckForUpdate { request_id } => {
                let result = (|| {
                    let fixture = self
                        .fixtures
                        .update
                        .as_ref()
                        .context("Offline update fixture unavailable")?;
                    self.update.check(fixture, || now() as u64, |_| {}, |_| {});
                    Ok(json!(self.update.state()))
                })();
                ("updateCheckResult", *request_id, result)
            }
            Command::DownloadUpdate { request_id } => {
                let result = (|| {
                    let fixture = self
                        .fixtures
                        .update
                        .as_ref()
                        .context("Offline update fixture unavailable")?;
                    let files = update_download::LocalUpdateFiles::new(data_root.join("updates"));
                    self.update
                        .download(fixture, &files, || now() as u64, |_| {});
                    Ok(json!(self.update.state()))
                })();
                ("updateDownloadResult", *request_id, result)
            }
            Command::InstallUpdate { request_id } => (
                "updateInstallResult",
                *request_id,
                install_update(&self.update, data_root, false),
            ),
            Command::RunRetentionCleanup { request_id } => {
                ("retentionCleanupResult", *request_id, self.cleanup())
            }
            Command::GetAccountSummary { request_id } => (
                "accountSummaryResult",
                *request_id,
                account_summary(data_root),
            ),
            Command::GetAgentHud {
                request_id,
                session_id,
                foreground,
            } => (
                "agentHudResult",
                *request_id,
                owner.map_or_else(
                    || Ok(Value::Null),
                    |owner| owner.agent_hud_for_window(session_id, data_root, *foreground),
                ),
            ),
            Command::GetSessionHandoffBrief { request_id, .. }
            | Command::GetSessionHandoffPreview { request_id, .. } => {
                ("sessionHandoffBriefResult", *request_id, Ok(Value::Null))
            }
            Command::GetHandoffCapabilities {
                request_id,
                session_id,
            } => (
                "handoffCapabilitiesResult",
                *request_id,
                owner.map_or_else(
                    || {
                        Ok(json!(crate::handoff::HandoffCapabilities::for_path(
                            None
                        )))
                    },
                    |owner| {
                        owner
                            .handoff_capabilities(session_id)
                            .map(|capabilities| json!(capabilities))
                    },
                ),
            ),
            _ => return None,
        };
        Some(wiring_result(kind, request_id, result))
    }

    fn cleanup(&self) -> Result<Value> {
        let fixture = self
            .fixtures
            .retention
            .as_ref()
            .context("Detached retention fixture unavailable")?;
        let sessions = fixture
            .sessions
            .iter()
            .map(|(id, retention, checkpoints)| IndexedSession {
                id,
                retention: *retention,
                checkpoints,
            })
            .collect::<Vec<_>>();
        let quota = RetentionQuota::default();
        let plan = retention_policy::cleanup_isolated(fixture.directory.path(), quota, &sessions)?;
        let actions = plan
            .actions
            .iter()
            .map(|action| {
                json!({
                    "sessionId": action.session_id, "generation": action.generation,
                    "relativePath": action.relative_path, "bytes": action.bytes,
                })
            })
            .collect::<Vec<_>>();
        Ok(json!({
            "globalQuotaBytes": quota.global_bytes, "sessionQuotaBytes": quota.per_session_bytes,
            "beforeBytes": plan.before_bytes, "reclaimedBytes": plan.reclaimed_bytes,
            "remainingGlobalOverage": plan.remaining_global_overage,
            "remainingSessionOverages": plan.remaining_session_overages, "actions": actions,
        }))
    }
}

fn browser_diagnostics(data_root: &Path, executable: Option<&Path>) -> Value {
    let executable = browser_integration::browser_executable(executable.map(Path::as_os_str));
    let status = browser_integration::detect_browser(
        &executable,
        browser_integration::inspect_executable,
        |path| {
            #[cfg(target_os = "macos")]
            {
                let output = std::process::Command::new("/usr/bin/plutil")
                    .args(["-extract", "CFBundleShortVersionString", "raw", "-o", "-"])
                    .arg(path)
                    .output()?;
                if output.status.success() {
                    return String::from_utf8(output.stdout).map_err(std::io::Error::other);
                }
            }
            let _ = path;
            Err(std::io::Error::other("Browser version unavailable"))
        },
    );
    let label = status.label(current_interface_locale(read_locale_preference(data_root)));
    let details = match status {
        browser_integration::BrowserStatus::Installed { version } => {
            json!({"installed": true, "version": version})
        }
        browser_integration::BrowserStatus::Unavailable(diagnostic) => {
            json!({"installed": false, "diagnostic": format!("{diagnostic:?}")})
        }
    };
    json!({"executable": executable, "label": label, "status": details})
}

fn account_summary(data_root: &Path) -> Result<Value> {
    let (accounts, state) = AccountStore::project_data_root(data_root, now() as u64)
        .map_err(|_| anyhow!("Could not read the account snapshot"))?;
    #[cfg(target_os = "macos")]
    let macos_major = std::process::Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|version| version.trim().split('.').next()?.parse().ok());
    #[cfg(not(target_os = "macos"))]
    let macos_major = None;
    Ok(json!({
        "accountSummary": accounts,
        "loadState": match state {
            matou_native_core::account_store::LoadState::Loaded => "loaded",
            matou_native_core::account_store::LoadState::Missing => "missing",
            matou_native_core::account_store::LoadState::Corrupt => "corrupt",
        },
        "subscriptionSupported": subscription_launch::subscription_supported(cfg!(target_os = "macos"), macos_major),
    }))
}

fn apply_egress_sample(
    owner: &mut ShellOwner,
    sample: EgressSample,
    accounts: Option<&crate::claude_accounts::AccountWorker>,
) -> Result<()> {
    owner.apply_egress_sample(sample)?;
    if let Some(accounts) = accounts
        && let Some(country) = owner.egress().exit_country(Family::Anthropic)
    {
        accounts.report_exit_country(country);
    }
    Ok(())
}

fn egress_projection(status: egress_probe::Status) -> Value {
    let mut frozen = BTreeSet::new();
    let families = status
        .families
        .iter()
        .map(|family| {
            frozen.extend(family.frozen_session_ids.iter().cloned());
            json!({
                "family": family.evaluation.family, "state": family.evaluation.state,
                "exit": family.evaluation.exit, "violation": family.evaluation.violation,
                "hosts": family.hosts, "baseline": family.baseline, "overridden": family.overridden,
                "frozenSessionIds": family.frozen_session_ids, "recovering": family.recovering,
            })
        })
        .collect::<Vec<_>>();
    let transition = status.last_transition.map(|transition| {
        json!({
            "id": transition.id, "kind": match transition.kind {
                egress_probe::TransitionKind::Frozen => "frozen",
                egress_probe::TransitionKind::Resumed => "resumed",
            },
            "family": transition.family, "sessionCount": transition.session_count,
            "at": transition.at, "reason": transition.reason,
        })
    });
    json!({
        "state": status.state, "families": families, "frozenSessionIds": frozen,
        "checks": status.checks, "ruleMode": status.rule_mode, "checkedAt": status.checked_at,
        "protectionEnabled": status.protection_enabled, "sessionFamilies": status.session_families,
        "lastTransition": transition,
    })
}

fn git_projection(repository: Option<Repository>) -> Value {
    match repository {
        Some(repo) => {
            json!({"isRepository": true, "root": repo.root(), "linkedWorktree": repo.is_linked_worktree()})
        }
        None => json!({"isRepository": false}),
    }
}

fn environment_diagnostics(
    cwd: &Path,
    repair: Option<&crate::protocol::WorktreeRepairQuery>,
) -> Result<Value> {
    let ready = if let Some(repair) = repair {
        let repo = Repository::discover(&repair.repository_root)?
            .context("Worktree repository unavailable")?;
        let scope = WorktreeScope::new(&repair.isolation_root, &repo)?;
        let head = Head::Branch(repair.branch.clone());
        let expectation = WorktreeExpectation {
            repository_root: repo.root(),
            path: cwd,
            head: &head,
        };
        match environment_runtime::check_repair(&scope, expectation, &repair.candidate) {
            Ok(environment_runtime::RepairReadiness::Ready(ready)) => Ok(ready),
            Ok(environment_runtime::RepairReadiness::RepairableMoved { cwd }) => {
                return Ok(json!({"state": "repairable-moved", "cwd": cwd}));
            }
            Err(problem) => Err(problem),
        }
    } else {
        environment_runtime::probe_environment(EnvironmentTarget::Local(cwd))
    };
    Ok(match ready {
        Ok(ready) => {
            let git = ready.git.map(|git| {
                let mut value = git_projection(Some(git.repository));
                value["head"] = match git.head {
                    Head::Branch(branch) => json!({"branch": branch}),
                    Head::Detached(revision) => json!({"revision": revision}),
                };
                value["changes"] = json!({
                    "staged": git.changes.staged, "unstaged": git.changes.unstaged,
                    "untracked": git.changes.untracked,
                });
                value
            });
            json!({
                "state": "ready", "cwd": ready.cwd, "git": git,
                "gitAvailable": matou_native_core::git_repo::git_executable().is_some(),
            })
        }
        Err(environment_runtime::EnvironmentProblem::Missing(reason)) => {
            json!({"state": "missing", "reason": format!("{reason:?}")})
        }
        Err(environment_runtime::EnvironmentProblem::Unavailable(reason)) => {
            json!({"state": "unavailable", "reason": format!("{reason:?}")})
        }
    })
}

pub struct RuntimeHost {
    pub commands: Sender<Command>,
    pub events: async_channel::Receiver<Event>,
    shutdown_requested: Arc<OnceLock<bool>>,
    thread: Option<JoinHandle<Result<()>>>,
}

impl RuntimeHost {
    pub fn start(options: LaunchOptions) -> Result<Self> {
        Self::start_inner(options, OfflineFixtures::default(), true, false, false)
    }

    pub fn start_negotiated(
        options: LaunchOptions,
        features: crate::protocol::Features,
    ) -> Result<Self> {
        Self::start_inner(
            options,
            OfflineFixtures::default(),
            true,
            features.restore_verification_v1,
            features.composer_v1 && crate::protocol::Features::local().composer_v1,
        )
    }

    pub fn start_with_offline_fixtures(
        options: LaunchOptions,
        fixtures: OfflineFixtures,
    ) -> Result<Self> {
        Self::start_inner(options, fixtures, false, false, false)
    }

    fn start_inner(
        options: LaunchOptions,
        fixtures: OfflineFixtures,
        live_services: bool,
        restore_verification_v1: bool,
        composer_v1: bool,
    ) -> Result<Self> {
        LazyLock::force(&PERMISSION_STARTUP_WINDOW);
        let (commands, incoming) = mpsc::channel();
        let (send, events) = async_channel::unbounded();
        let shutdown_requested = Arc::new(OnceLock::new());
        let domain_shutdown = Arc::clone(&shutdown_requested);
        let thread = thread::Builder::new()
            .name("matou-domain-owner".into())
            .spawn(move || {
                let result = run(
                    options,
                    incoming,
                    &send,
                    &domain_shutdown,
                    fixtures,
                    live_services,
                    restore_verification_v1,
                    composer_v1,
                );
                if let Err(error) = &result {
                    let _ = send.send_blocking(Event::Diagnostic(format!("{error:#}")));
                }
                let _ = send.send_blocking(Event::Closed);
                result
            })?;
        Ok(Self {
            commands,
            events,
            shutdown_requested,
            thread: Some(thread),
        })
    }

    /// Lets the input thread request shutdown while the caller still owns the join handle.
    pub fn shutdown_request(&self) -> impl FnOnce(bool) + Send + use<> {
        let commands = self.commands.clone();
        let shutdown_requested = Arc::clone(&self.shutdown_requested);
        move |clean_exit| request_shutdown(&commands, &shutdown_requested, clean_exit)
    }

    pub fn shutdown(&mut self) -> Result<()> {
        self.shutdown_and_join(false)
    }

    pub fn shutdown_clean(&mut self) -> Result<()> {
        self.shutdown_and_join(true)
    }

    fn shutdown_and_join(&mut self, clean_exit: bool) -> Result<()> {
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        request_shutdown(&self.commands, &self.shutdown_requested, clean_exit);
        thread
            .join()
            .map_err(|_| anyhow!("native runtime thread panicked"))?
    }
}

impl Drop for RuntimeHost {
    fn drop(&mut self) {
        let _ = self.shutdown_and_join(false);
    }
}

fn request_shutdown(commands: &Sender<Command>, requested: &OnceLock<bool>, clean_exit: bool) {
    // Publish the first request's intent before waking the domain thread.
    if requested.set(clean_exit).is_ok() {
        let _ = commands.send(Command::Shutdown);
    }
}

struct PendingView {
    receive: Receiver<Result<(Screen, InputModes, Option<GridSelection>)>>,
    sequence: u64,
    scroll_request_id: u64,
}

#[derive(Default)]
struct FrameDelivery {
    sent_sequence: u64,
    acknowledged_sequence: u64,
    viewport_dirty: bool,
}

impl FrameDelivery {
    fn blocks_view(&self) -> bool {
        self.sent_sequence > self.acknowledged_sequence && !self.viewport_dirty
    }

    fn acknowledge(&mut self, sequence: u64) -> bool {
        if sequence <= self.acknowledged_sequence || sequence > self.sent_sequence {
            return false;
        }
        self.acknowledged_sequence = sequence;
        true
    }
}

fn viewport_scroll_session(command: &Command) -> Option<&str> {
    match command {
        Command::ScrollTo { session_id, .. }
        | Command::Scroll { session_id, .. }
        | Command::ScrollSelection { session_id, .. } => Some(session_id),
        _ => None,
    }
}

fn queue_viewport_scroll(batch: &mut VecDeque<Command>, command: Command) {
    let session = viewport_scroll_session(&command);
    let previous = batch
        .iter_mut()
        .rev()
        .find(|previous| viewport_scroll_session(previous) == session);
    match (previous, &command) {
        (
            Some(Command::ScrollTo {
                row,
                request_id,
                pixel_target,
                ..
            }),
            Command::ScrollTo {
                row: next_row,
                request_id: next_id,
                pixel_target: next_target,
                ..
            },
        ) if pixel_target == next_target => {
            *row = *next_row;
            *request_id = *next_id;
        }
        (Some(Command::Scroll { lines, .. }), Command::Scroll { lines: next, .. })
        | (
            Some(Command::ScrollSelection { lines, .. }),
            Command::ScrollSelection { lines: next, .. },
        ) if lines.signum() == next.signum()
            && let Some(total) = lines.checked_add(*next) =>
        {
            // A reversal after hitting an edge must still move off that edge.
            *lines = total;
        }
        _ => batch.push_back(command),
    }
}

fn next_batched_command(
    commands: &mut impl Iterator<Item = Result<Command, mpsc::TryRecvError>>,
    scroll_batch: &mut VecDeque<Command>,
    deferred_command: &mut Option<Result<Command, mpsc::TryRecvError>>,
    interrupting_copy: bool,
) -> Option<Result<Command, mpsc::TryRecvError>> {
    if scroll_batch.is_empty() {
        // Let Ctrl+C resolve before reading more commands or delivering a
        // deferred focus/shutdown. Already buffered scrolls still reach the worker.
        if interrupting_copy {
            return None;
        }
        if deferred_command.is_none() {
            for result in commands.by_ref() {
                match result {
                    Ok(command) if viewport_scroll_session(&command).is_some() => {
                        queue_viewport_scroll(scroll_batch, command);
                    }
                    result => {
                        *deferred_command = Some(result);
                        break;
                    }
                }
            }
        }
    }
    scroll_batch
        .pop_front()
        .map(Ok)
        .or_else(|| deferred_command.take())
}

#[cfg(test)]
mod viewport_tests {
    use super::*;

    #[test]
    fn scroll_batch_keeps_latest_target_per_session_and_preserves_transitions() {
        let absolute = |session: &str, row, request_id, pixel_target| Command::ScrollTo {
            session_id: session.into(),
            row,
            request_id,
            pixel_target,
        };
        let relative = |lines| Command::Scroll {
            session_id: "first".into(),
            lines,
        };
        let selection = |lines| Command::ScrollSelection {
            session_id: "first".into(),
            lines,
        };
        let mut batch = VecDeque::new();
        for command in [
            absolute("first", 4, 1, false),
            absolute("second", 20, 10, false),
            absolute("first", 8, 2, false),
            relative(4),
            relative(2),
            relative(-5),
            selection(-2),
            selection(-3),
            absolute("first", 12, 3, true),
            absolute("first", 14, 4, false),
        ] {
            queue_viewport_scroll(&mut batch, command);
        }
        assert!(matches!(
            batch.pop_front(),
            Some(Command::ScrollTo { session_id, row: 8, request_id: 2, .. }) if session_id == "first"
        ));
        assert!(matches!(
            batch.pop_front(),
            Some(Command::ScrollTo { session_id, row: 20, request_id: 10, .. }) if session_id == "second"
        ));
        assert!(matches!(
            batch.pop_front(),
            Some(Command::Scroll { lines: 6, .. })
        ));
        assert!(matches!(
            batch.pop_front(),
            Some(Command::Scroll { lines: -5, .. })
        ));
        assert!(matches!(
            batch.pop_front(),
            Some(Command::ScrollSelection { lines: -5, .. })
        ));
        assert!(matches!(
            batch.pop_front(),
            Some(Command::ScrollTo {
                row: 12,
                request_id: 3,
                pixel_target: true,
                ..
            })
        ));
        assert!(matches!(
            batch.pop_front(),
            Some(Command::ScrollTo {
                row: 14,
                request_id: 4,
                pixel_target: false,
                ..
            })
        ));
        assert!(batch.is_empty());
    }

    #[test]
    fn interrupting_copy_drains_buffered_scrolls_before_pausing_command_delivery() {
        let target = |row, request_id| Command::ScrollTo {
            session_id: "target".into(),
            row,
            request_id,
            pixel_target: true,
        };
        let mut source = [
            Ok(Command::Scroll {
                session_id: "other".into(),
                lines: 2,
            }),
            Ok(target(1, 1)),
            Ok(target(5, 2)),
            Ok(Command::ScrollSelection {
                session_id: "target".into(),
                lines: 1,
            }),
            Ok(Command::Shutdown),
        ]
        .into_iter();
        let mut batch = VecDeque::new();
        let mut deferred = None;
        let mut next = |interrupting| {
            next_batched_command(&mut source, &mut batch, &mut deferred, interrupting)
        };
        assert!(matches!(
            next(false),
            Some(Ok(Command::Scroll { lines: 2, .. }))
        ));
        assert!(matches!(
            next(true),
            Some(Ok(Command::ScrollTo {
                row: 5,
                request_id: 2,
                ..
            }))
        ));
        assert!(matches!(
            next(true),
            Some(Ok(Command::ScrollSelection { lines: 1, .. }))
        ));
        assert!(next(true).is_none());
        assert!(matches!(next(false), Some(Ok(Command::Shutdown))));
    }

    #[test]
    fn viewport_requests_bypass_output_wait_and_applied_advances_credit_once() {
        let mut delivery = FrameDelivery::default();
        assert!(!delivery.blocks_view());
        assert!(!delivery.acknowledge(0));
        delivery.sent_sequence = 10;
        assert!(delivery.blocks_view());
        delivery.viewport_dirty = true;
        assert!(!delivery.blocks_view());
        delivery.viewport_dirty = false;
        delivery.sent_sequence = 12;
        assert!(delivery.acknowledge(10));
        assert!(!delivery.acknowledge(10));
        assert!(!delivery.acknowledge(13));
        assert!(delivery.blocks_view());
        assert!(delivery.acknowledge(12));
        assert!(!delivery.blocks_view());
    }

    #[test]
    fn promotion_failure_diagnostic_preserves_actionable_messages() {
        let reason = "sonnet · ChatGPT: 模型已不可用";
        let error = anyhow!(reason);
        assert_eq!(
            shell_promotion_failure_message(LaunchProfile::ClaudeCode, &error, false),
            format!("启动准备失败：{reason}")
        );
        assert_eq!(
            shell_promotion_failure_message(LaunchProfile::ClaudeCode, &error, true),
            format!("Launch preparation failed: {reason}")
        );
        for message in [
            "未检测到 Claude Code（命令：claude）。",
            "Antigravity CLI (agy) was not found. Install it and ensure it is on PATH.",
            "Launch preparation failed: missing configuration",
        ] {
            let error = anyhow!(message).context("prepare provider");
            assert_eq!(
                shell_promotion_failure_message(LaunchProfile::ClaudeCode, &error, false),
                message
            );
        }
        assert_eq!(
            shell_promotion_failure_message(
                LaunchProfile::Codex,
                &anyhow!("process exited with code 1"),
                false,
            ),
            "Codex 启动失败：process exited with code 1"
        );
    }
}

struct LaunchRetry {
    activity: LaunchActivity,
    workspace_id: String,
    validated: bool,
    recovering: bool,
    fresh_codex: bool,
    claude_rebuild: Option<Box<ClaudeForkRebuild>>,
}

#[derive(Clone)]
struct EnvironmentChangeRequest {
    request_id: u64,
    session_id: String,
    kind: EnvironmentChangeKind,
    target: SessionEnvironmentTarget,
    candidate: Option<PathBuf>,
}

impl EnvironmentChangeRequest {
    fn from_command(command: &Command) -> Option<Self> {
        use EnvironmentChangeKind::{Handoff, Locate, Restore};
        let (request_id, session_id, kind, target, candidate) = match command {
            Command::RestoreSessionEnvironment {
                request_id,
                session_id,
            } => (
                request_id,
                session_id,
                Restore,
                SessionEnvironmentTarget::Worktree,
                None,
            ),
            Command::LocateSessionEnvironment {
                request_id,
                session_id,
                path,
            } => (
                request_id,
                session_id,
                Locate,
                SessionEnvironmentTarget::Worktree,
                Some(path.clone()),
            ),
            Command::HandoffSessionEnvironment {
                request_id,
                session_id,
                target,
            } => (request_id, session_id, Handoff, *target, None),
            _ => return None,
        };
        Some(Self {
            request_id: *request_id,
            session_id: session_id.clone(),
            kind,
            target,
            candidate,
        })
    }

    fn reply(&self, result: EnvironmentChangeResult) -> Event {
        let reply = SessionEnvironmentReply {
            request_id: self.request_id,
            session_id: self.session_id.clone(),
            result,
        };
        match self.kind {
            EnvironmentChangeKind::Restore => Event::RestoreSessionEnvironmentResult(reply),
            EnvironmentChangeKind::Locate => Event::LocateSessionEnvironmentResult(reply),
            EnvironmentChangeKind::Handoff => Event::HandoffSessionEnvironmentResult(reply),
        }
    }

    fn begin(
        &self,
        owner: &mut ShellOwner,
    ) -> Result<Result<EnvironmentChange, EnvironmentChangeResult>> {
        let storage = owner.environment_storage();
        if storage.is_readonly("main")?
            || storage.pragma_query_value(None, "query_only", |row| row.get::<_, bool>(0))?
        {
            return Ok(Err(EnvironmentChangeResult::rejected(STORAGE_READ_ONLY)));
        }
        let binding = session_environment::binding(storage, &self.session_id)?
            .context("session-unavailable")?;
        let owned = if self.target == SessionEnvironmentTarget::Worktree {
            session_environment::owned_worktrees(storage)?
        } else {
            Vec::new()
        };
        if self.kind == EnvironmentChangeKind::Handoff
            && binding.target == self.target
            && binding.state == "ready"
        {
            let cwd = if self.target == SessionEnvironmentTarget::Local {
                binding.local_path
            } else {
                owned
                    .iter()
                    .find(|item| item.session_id == self.session_id)
                    .context("no-owned-worktree")?
                    .path
                    .clone()
            };
            return Ok(Err(EnvironmentChangeResult::Ok {
                active_target: self.target,
                cwd,
            }));
        }
        let profile = owner
            .session(&self.session_id)?
            .context("session-unavailable")?
            .kind;
        let resume_binding = owner
            .environment_provider_binding(&self.session_id, &profile)?
            .filter(|binding| binding.resumable)
            .map(|binding| binding.id);
        let candidate = self
            .candidate
            .as_deref()
            .map(|path| path.to_str().context("invalid-path"))
            .transpose()?;
        let operation = session_environment::begin_transition(
            owner.environment_storage_mut(),
            &self.session_id,
            id(),
            self.kind,
            self.target,
            candidate.map(str::to_owned),
            now(),
        )?;
        let request = self.clone();
        let worker = thread::Builder::new()
            .name("session-environment".into())
            .spawn(move || {
                environment_runtime::check_change(
                    request.kind,
                    request.target,
                    &request.session_id,
                    request.candidate.as_deref(),
                    &binding,
                    &owned,
                )
            });
        match worker {
            Ok(worker) => Ok(Ok(EnvironmentChange {
                request: self.clone(),
                operation,
                profile,
                resume_binding,
                claude_background_stop_attempted: false,
                phase: EnvironmentPhase::Checking(EnvironmentCheck(Some(worker))),
            })),
            Err(error) => {
                session_environment::rollback_transition(
                    owner.environment_storage_mut(),
                    &operation,
                    false,
                    &error.to_string(),
                    now(),
                )?;
                Err(error.into())
            }
        }
    }
}

struct EnvironmentChange {
    request: EnvironmentChangeRequest,
    operation: Transition,
    profile: String,
    resume_binding: Option<String>,
    claude_background_stop_attempted: bool,
    phase: EnvironmentPhase,
}

struct EnvironmentCheck(Option<thread::JoinHandle<Result<CheckedEnvironment>>>);

impl Drop for EnvironmentCheck {
    fn drop(&mut self) {
        // A Git write must finish before the host releases its SQLite lease.
        if let Some(worker) = self.0.take() {
            let _ = worker.join();
        }
    }
}

enum EnvironmentPhase {
    Checking(EnvironmentCheck),
    Stopping {
        path: String,
        stopped: Option<Receiver<Result<()>>>,
    },
    Launching {
        failure: Option<String>,
    },
    Confirming {
        failure: Option<String>,
        started_at: Instant,
    },
}

enum EnvironmentProgress {
    Pending,
    Stopping,
    Reply(EnvironmentChangeResult),
}

impl EnvironmentChange {
    fn advance(&mut self, owner: &mut ShellOwner, window_id: &str) -> Result<EnvironmentProgress> {
        let id = &self.operation.session_id;
        match &mut self.phase {
            EnvironmentPhase::Checking(worker) => {
                if !worker.0.as_ref().unwrap().is_finished() {
                    return Ok(EnvironmentProgress::Pending);
                }
                let checked = worker
                    .0
                    .take()
                    .unwrap()
                    .join()
                    .map_err(|_| anyhow!("environment check panicked"))??;
                let path = match checked {
                    CheckedEnvironment::Ready(path) => path,
                    CheckedEnvironment::OtherSession(session_id) => {
                        session_environment::rollback_transition(
                            owner.environment_storage_mut(),
                            &self.operation,
                            false,
                            "path-owned-by-another-session",
                            now(),
                        )?;
                        let scene_id = owner.notification_scene_id(window_id, &session_id)?;
                        return Ok(EnvironmentProgress::Reply(
                            EnvironmentChangeResult::SwitchSession {
                                session_id,
                                scene_id,
                            },
                        ));
                    }
                };
                if self.operation.kind != EnvironmentChangeKind::Handoff {
                    session_environment::mark_transition_external_ready(
                        owner.environment_storage(),
                        &self.operation,
                        now(),
                    )?;
                }
                let stopped = owner.stop_for_environment_transition(id)?;
                self.phase = EnvironmentPhase::Stopping { path, stopped };
                Ok(EnvironmentProgress::Stopping)
            }
            EnvironmentPhase::Stopping { path, stopped } => {
                if let Some(result) = stopped
                    && poll_promotion_result(result)?.is_none()
                {
                    return Ok(EnvironmentProgress::Pending);
                }
                session_environment::complete_transition(
                    owner.environment_storage_mut(),
                    &self.operation,
                    path,
                    now(),
                )?;
                self.phase = EnvironmentPhase::Launching { failure: None };
                Ok(EnvironmentProgress::Pending)
            }
            _ => Ok(EnvironmentProgress::Pending),
        }
    }

    fn rollback(
        &self,
        owner: &mut ShellOwner,
        committed: bool,
        error: &anyhow::Error,
    ) -> Result<String> {
        let reason = environment_runtime::change_failure(self.operation.kind, error);
        session_environment::rollback_transition(
            owner.environment_storage_mut(),
            &self.operation,
            committed,
            &reason,
            now(),
        )?;
        if committed
            && self.operation.previous_state == "ready"
            && let Some(binding_id) = &self.resume_binding
        {
            owner.reset_environment_resume(
                &self.operation.session_id,
                &self.profile,
                binding_id,
            )?;
        }
        Ok(reason)
    }

    fn launch_result(
        &self,
        owner: &ShellOwner,
        failure: Option<String>,
    ) -> Result<EnvironmentChangeResult> {
        if let Some(reason) = failure {
            return Ok(EnvironmentChangeResult::rejected(reason));
        }
        let session = owner
            .session(&self.operation.session_id)?
            .filter(|session| session.archived_at.is_none());
        Ok(match session {
            Some(session) => EnvironmentChangeResult::Ok {
                active_target: self.operation.target,
                cwd: session.cwd,
            },
            None => EnvironmentChangeResult::rejected("session-unavailable"),
        })
    }
}

enum RoleAssignmentsRequest {
    Recover(String, Value, Sender<Result<()>>),
    Get {
        request_id: u64,
        include_compaction: bool,
    },
    Set {
        request_id: u64,
        assignments: Value,
        web_search: Option<Value>,
        compaction: Option<Value>,
        allocation: Option<Option<String>>,
        include_compaction: bool,
    },
    ForLaunch(Sender<ClaudeRoleLaunchPreferences>),
    TimeZone {
        request_id: u64,
        setting: Option<Value>,
    },
}

enum ProviderSettingsRequest {
    SwitchConflict(u64),
    QuotaRecovery(ProviderBinding, Option<String>, Sender<Result<Value>>),
    Get(u64),
    Save(u64, Value),
    CheckDshCompaction(u64, AgentChoice, BTreeMap<OsString, OsString>),
    SaveAllocation {
        id: u64,
        agent: String,
        draft: bool,
        revision: u64,
        allocation: Option<Value>,
        dsh_environment: Option<BTreeMap<OsString, OsString>>,
    },
    SaveAgent(
        u64,
        String,
        bool,
        Option<AgentChoice>,
        Option<BTreeMap<OsString, OsString>>,
    ),
    FetchModels(u64, Value),
    Delete(u64, String, String),
    SetActive(u64, String, String),
    ConfirmRisk(u64),
    StartSubscriptionLogin(u64, u64, SubscriptionProvider, bool),
    GetSubscriptionLoginStatus(u64, u64, String),
    ReopenSubscriptionLogin(u64, u64, String, bool),
    CancelSubscriptionLogin(u64, u64, Option<String>),
    CommitSubscriptionDraft(u64, u64, String, Value, bool),
    OpenSubscriptionSettings(u64, u64),
    CloseSubscriptionSettings(u64, u64),
    RefreshSubscriptionModels(u64, u64, String),
    RefreshSubscriptionAccounts(u64, u64, String),
    SwitchSubscriptionAccount(u64, u64, String, String),
    RemoveSubscriptionAccount(u64, u64, String, String),
}

struct ProviderSettingsWorker {
    requests: Option<Sender<ProviderSettingsRequest>>,
    replies: Receiver<ProviderSettingsReply>,
    thread: Option<JoinHandle<()>>,
}

impl ProviderSettingsWorker {
    fn new(
        data_root: PathBuf,
        store: Arc<ProviderConfigStore>,
        subscriptions: Option<Arc<SubscriptionService>>,
    ) -> Result<Self> {
        let (requests, incoming) = mpsc::channel();
        let (outgoing, replies) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("matou-provider-settings".into())
            .spawn(move || {
                // The host's owner lease excludes another native runtime for this root.
                // Legacy or external processes writing the file outside that lease can race.
                use ProviderSettingsResult::{
                    Accepted, Error, Models, Provider, Snapshot, SubscriptionLogin,
                    SubscriptionModels, SubscriptionSettings,
                };
                let project_windows =
                    |snapshot: Value| Snapshot(project_provider_windows(&data_root, snapshot));
                let service = || {
                    subscriptions
                        .as_deref()
                        .context("Subscription service is unavailable")
                };
                let mut reads: Vec<JoinHandle<()>> = Vec::new();
                loop {
                    let request = match incoming.recv_timeout(Duration::from_millis(250)) {
                        Ok(request) => request,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if let Some(service) = &subscriptions {
                                service.expire_logins();
                            }
                            reads.retain(|read| !read.is_finished());
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    let (request_id, result) = match request {
                        ProviderSettingsRequest::QuotaRecovery(binding, selected, reply) => {
                            let read_credentials = match selected {
                                Some(id) => store.subscription(&id).ok().flatten().is_some(),
                                None => {
                                    binding.metadata["modelSelection"] != "exact"
                                        && (store.has_subscription("codex").unwrap_or(false)
                                            || store
                                                .has_subscription("antigravity")
                                                .unwrap_or(false))
                                }
                            };
                            let files = subscriptions
                                .as_ref()
                                .filter(|_| read_credentials)
                                .and_then(|service| service.recovery_credentials().ok())
                                .unwrap_or_default();
                            let _ = reply
                                .send(quota_recovery_options(&data_root, &store, &binding, &files));
                            continue;
                        }
                        ProviderSettingsRequest::Get(id) => {
                            (id, store.snapshot().map(&project_windows))
                        }
                        ProviderSettingsRequest::CheckDshCompaction(
                            id,
                            mut choice,
                            environment,
                        ) => {
                            // Read-only probe of the selected model, with no message or inference.
                            if choice.compaction.is_none() {
                                choice.compaction = Some(choice.target.clone());
                            }
                            (
                                id,
                                check_dsh_choice(&data_root, &store, &choice, environment)
                                    .map(|_| Accepted(true)),
                            )
                        }
                        ProviderSettingsRequest::SaveAllocation {
                            id, agent, draft, revision, allocation, dsh_environment,
                        } => {
                            let saved = (|| {
                                if let (Some(environment), Some(plan)) = (dsh_environment, &allocation) {
                                    check_dsh_allocation(&data_root, &store, plan, environment)?;
                                }
                                store.edit_agent_allocation(&agent, draft, revision, allocation.as_ref())
                            })();
                            (id, saved.map(&project_windows))
                        }
                        ProviderSettingsRequest::SaveAgent(
                            id,
                            agent,
                            draft,
                            choice,
                            environment,
                        ) => {
                            let saved = (|| {
                                if let Some(environment) = environment {
                                    check_dsh_choice(
                                        &data_root,
                                        &store,
                                        choice.as_ref().context("Missing DSH choice")?,
                                        environment,
                                    )?;
                                }
                                store.edit_agent_choice(&agent, draft, choice.as_ref())
                            })();
                            (id, saved.map(&project_windows))
                        }
                        ProviderSettingsRequest::SwitchConflict(id) => {
                            (id, Err(anyhow::anyhow!("Provider needed for model switch")))
                        }
                        ProviderSettingsRequest::Save(id, input)
                            if input.get("agentCatalogs").is_some()
                                && input.get("name").is_none() =>
                        {
                            let _guard = CLAUDE_ALLOCATION_WRITES.lock().unwrap();
                            let saved = agent_switch::check_edit(&data_root, &store, &input)
                                .and_then(|_| store.patch_agent_catalog(&input));
                            (id, saved.map(&project_windows))
                        }
                        ProviderSettingsRequest::Save(id, input) => {
                            let input = provider_model_discovery::enrich_input(&store, &input);
                            let _guard = CLAUDE_ALLOCATION_WRITES.lock().unwrap();
                            let saved = agent_switch::check_edit(&data_root, &store, &input)
                                .and_then(|_| {
                                    if input.get("contextWindowMode").is_some() {
                                        open_role_assignments_writer(&data_root).and_then(
                                            |mut db| {
                                                store.upsert_with_context_window(
                                                    &mut db,
                                                    &input,
                                                    now(),
                                                )
                                            },
                                        )
                                    } else {
                                        store.upsert(&input)
                                    }
                                });
                            (id, saved.map(Provider))
                        }
                        ProviderSettingsRequest::FetchModels(id, input) => (
                            id,
                            Ok(Models(provider_model_discovery::fetch(&store, &input))),
                        ),
                        ProviderSettingsRequest::Delete(id, cli, provider_id) => {
                            let result = (|| {
                                let _guard = CLAUDE_ALLOCATION_WRITES.lock().unwrap();
                                agent_switch::ensure_unbound(&data_root, &cli, &provider_id)?;
                                let replacement = (cli == "claude-code")
                                    .then(|| {
                                        claude_provider_replacement(
                                            &data_root,
                                            &store,
                                            &provider_id,
                                        )
                                    })
                                    .transpose()?
                                    .flatten();
                                if let Some(service) = &subscriptions {
                                    service.delete_with_replacement(
                                        &cli,
                                        &provider_id,
                                        replacement.as_deref(),
                                    )
                                } else {
                                    store.delete_with_replacement(
                                        &cli,
                                        &provider_id,
                                        replacement.as_deref(),
                                    )
                                }
                            })();
                            (id, result.map(&project_windows))
                        }
                        ProviderSettingsRequest::SetActive(id, cli, provider_id) => {
                            let _guard = CLAUDE_ALLOCATION_WRITES.lock().unwrap();
                            let result = match &subscriptions {
                                Some(service) if cli == "claude-code" => {
                                    service.activate(&provider_id)
                                }
                                None if cli == "claude-code" => {
                                    store.subscription(&provider_id).and_then(|row| {
                                        ensure!(
                                            row.is_none(),
                                            LaunchIssue::ServiceNotStarted.localized(
                                                current_interface_locale(read_locale_preference(
                                                    &data_root
                                                ))
                                            )
                                        );
                                        store.set_active(&cli, &provider_id)
                                    })
                                }
                                _ => store.set_active(&cli, &provider_id),
                            };
                            (id, result.map(&project_windows))
                        }
                        ProviderSettingsRequest::ConfirmRisk(id) => (
                            id,
                            store.confirm_antigravity_risk().map(|()| Accepted(true)),
                        ),
                        ProviderSettingsRequest::StartSubscriptionLogin(
                            id,
                            owner,
                            provider,
                            chinese,
                        ) => (
                            id,
                            service()
                                .and_then(|service| service.start_login(owner, provider, chinese))
                                .map(SubscriptionLogin),
                        ),
                        ProviderSettingsRequest::GetSubscriptionLoginStatus(id, owner, attempt) => {
                            (
                                id,
                                service()
                                    .and_then(|service| service.login_status(owner, &attempt))
                                    .map(SubscriptionLogin),
                            )
                        }
                        ProviderSettingsRequest::ReopenSubscriptionLogin(
                            id,
                            owner,
                            attempt,
                            system,
                        ) => (
                            id,
                            service()
                                .and_then(|service| service.reopen_login(owner, &attempt, system))
                                .map(SubscriptionLogin),
                        ),
                        ProviderSettingsRequest::CancelSubscriptionLogin(id, owner, attempt) => (
                            id,
                            service().and_then(|service| match attempt {
                                Some(attempt) => {
                                    service.cancel_login(owner, &attempt).map(SubscriptionLogin)
                                }
                                None => service
                                    .cancel_settings_logins(owner)
                                    .map(|()| Accepted(true)),
                            }),
                        ),
                        ProviderSettingsRequest::CommitSubscriptionDraft(
                            id,
                            owner,
                            attempt,
                            input,
                            activate,
                        ) => (
                            id,
                            service()
                                .and_then(|service| {
                                    let mut db = open_role_assignments_writer(&data_root)?;
                                    service.commit_draft(
                                        owner,
                                        &attempt,
                                        &input,
                                        activate,
                                        &mut db,
                                        now(),
                                    )
                                })
                                .map(Provider),
                        ),
                        ProviderSettingsRequest::OpenSubscriptionSettings(id, owner) => {
                            if let Some(service) = &subscriptions {
                                let result = service.begin_settings(owner).and_then(|()| {
                                    let service = Arc::clone(service);
                                    let data_root = data_root.clone();
                                    spawn_provider_read(id, &outgoing, &mut reads, move || {
                                        let mut view = service.read_settings(owner)?;
                                        view.snapshot =
                                            project_provider_windows(&data_root, view.snapshot);
                                        Ok(SubscriptionSettings(view))
                                    })
                                });
                                if result.is_ok() {
                                    continue;
                                }
                                (id, result.map(|()| Accepted(true)))
                            } else {
                                (
                                    id,
                                    (|| {
                                        Ok(SubscriptionSettings(
                                            crate::protocol::SubscriptionSettingsView {
                                                snapshot: project_provider_windows(
                                                    &data_root,
                                                    store.snapshot()?,
                                                ),
                                                accounts: BTreeMap::new(),
                                                antigravity_risk_accepted: store
                                                    .antigravity_risk_accepted()?,
                                            },
                                        ))
                                    })(),
                                )
                            }
                        }
                        ProviderSettingsRequest::CloseSubscriptionSettings(id, owner) => {
                            let result = if let Some(service) = &subscriptions {
                                service.close_settings(owner);
                                service.cancel_settings_logins(owner)
                            } else {
                                Ok(())
                            };
                            (id, result.map(|()| Accepted(true)))
                        }
                        ProviderSettingsRequest::RefreshSubscriptionModels(
                            id,
                            owner,
                            provider_id,
                        ) => {
                            let result = subscriptions
                                .as_ref()
                                .context("Subscription service is unavailable")
                                .and_then(|service| {
                                    let service = Arc::clone(service);
                                    let data_root = data_root.clone();
                                    spawn_provider_read(id, &outgoing, &mut reads, move || {
                                        let mut view =
                                            service.refresh_models(owner, &provider_id)?;
                                        view.snapshot =
                                            project_provider_windows(&data_root, view.snapshot);
                                        Ok(SubscriptionModels(view))
                                    })
                                });
                            if result.is_ok() {
                                continue;
                            }
                            (id, result.map(|()| Accepted(true)))
                        }
                        ProviderSettingsRequest::RefreshSubscriptionAccounts(
                            id,
                            owner,
                            provider_id,
                        ) => {
                            let result = subscriptions
                                .as_ref()
                                .context("Subscription service is unavailable")
                                .and_then(|service| {
                                    let service = Arc::clone(service);
                                    let data_root = data_root.clone();
                                    spawn_provider_read(id, &outgoing, &mut reads, move || {
                                        let mut view =
                                            service.refresh_accounts(owner, &provider_id)?;
                                        view.snapshot =
                                            project_provider_windows(&data_root, view.snapshot);
                                        Ok(SubscriptionSettings(view))
                                    })
                                });
                            if result.is_ok() {
                                continue;
                            }
                            (id, result.map(|()| Accepted(true)))
                        }
                        ProviderSettingsRequest::SwitchSubscriptionAccount(
                            id,
                            owner,
                            provider_id,
                            account_id,
                        ) => (
                            id,
                            service()
                                .and_then(|service| {
                                    let mut view =
                                        service.switch_account(owner, &provider_id, &account_id)?;
                                    view.snapshot =
                                        project_provider_windows(&data_root, view.snapshot);
                                    Ok(SubscriptionSettings(view))
                                }),
                        ),
                        ProviderSettingsRequest::RemoveSubscriptionAccount(
                            id,
                            owner,
                            provider_id,
                            account_id,
                        ) => (
                            id,
                            service()
                                .and_then(|service| {
                                    let mut view =
                                        service.remove_account(owner, &provider_id, &account_id)?;
                                    view.snapshot =
                                        project_provider_windows(&data_root, view.snapshot);
                                    Ok(SubscriptionSettings(view))
                                }),
                        ),
                    };
                    let result = result.unwrap_or_else(|error| Error(error.to_string()));
                    if outgoing
                        .send(ProviderSettingsReply { request_id, result })
                        .is_err()
                    {
                        break;
                    }
                }
                if let Some(service) = &subscriptions {
                    service.close_all_settings();
                }
                for read in reads {
                    let _ = read.join();
                }
            })
            .context("start provider settings worker")?;
        Ok(Self {
            requests: Some(requests),
            replies,
            thread: Some(thread),
        })
    }

    fn send(&self, request: ProviderSettingsRequest) -> Result<()> {
        self.requests
            .as_ref()
            .context("provider settings worker stopped")?
            .send(request)
            .map_err(|_| anyhow!("provider settings worker stopped"))
    }

    fn shutdown(&mut self) -> Result<()> {
        // Close the queue and wait for accepted writes before releasing the owner lease.
        self.requests.take();
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| anyhow!("provider settings worker panicked"))?;
        }
        Ok(())
    }
}

fn project_provider_windows(data_root: &Path, mut snapshot: Value) -> Value {
    if let Ok(db) = startup::open_read_only(&data_root.join("matou.sqlite")) {
        ProviderConfigStore::project_context_windows(&db, &mut snapshot);
    }
    snapshot
}

fn spawn_provider_read(
    request_id: u64,
    outgoing: &Sender<ProviderSettingsReply>,
    reads: &mut Vec<JoinHandle<()>>,
    read: impl FnOnce() -> Result<ProviderSettingsResult> + Send + 'static,
) -> Result<()> {
    let outgoing = outgoing.clone();
    reads.retain(|read| !read.is_finished());
    reads.push(
        thread::Builder::new()
            .name("matou-subscription-settings".into())
            .spawn(move || {
                let result =
                    read().unwrap_or_else(|error| ProviderSettingsResult::Error(error.to_string()));
                let _ = outgoing.send(ProviderSettingsReply { request_id, result });
            })?,
    );
    Ok(())
}

impl Drop for ProviderSettingsWorker {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

struct PendingInput {
    workspace_id: String,
    session_id: String,
    bytes: Vec<u8>,
    defer_ordering: bool,
}

struct PendingShellSubmission {
    defer_ordering: bool,
    record_on_match: bool,
    decision: Receiver<Option<ShellSubmission>>,
    following: VecDeque<Command>,
}

const WORKSPACE_PATH_INVALID: &str = "工作区目录不可用，请先在本地恢复原路径，或移出该工作区";
const WORKSPACE_POLL_INTERVAL: Duration = Duration::from_secs(30);
enum WorkerOperationKind {
    Input,
    Refresh,
    NoRefresh,
}

type WorkerOperation = (String, Receiver<Result<()>>, WorkerOperationKind);

fn active_path_interval(invalid: bool) -> Duration {
    if invalid {
        Duration::from_millis(500)
    } else {
        Duration::from_secs(2)
    }
}

pub fn database_recovery_request_id() -> String {
    id()
}

fn recovery_result(
    send: &async_channel::Sender<Event>,
    result: DatabaseRecoveryResult,
) -> Result<()> {
    send.send_blocking(Event::DatabaseRecoveryResult(result))?;
    Ok(())
}

pub fn storage_command_rejected(command: Command, code: &str, message: &str) -> Event {
    if let Command::EndStorage { session_id } = command {
        return Event::StorageEndResult {
            session_id,
            result: Err(format!("{code}: {message}")),
        };
    }
    if let Some(request) = EnvironmentChangeRequest::from_command(&command) {
        return request.reply(EnvironmentChangeResult::rejected(code));
    }
    if let Some((request_id, event)) = git_reply_event(&command) {
        return event(GitReply {
            request_id,
            result: Err(GitFailure {
                code: code.into(),
                message: message.into(),
            }),
            worktree_session_counts: BTreeMap::new(),
        });
    }
    if let Command::DatabaseRecovery { request_id, .. } = command {
        let mut result = DatabaseRecoveryResult::failed(request_id, code, message);
        if code == STORAGE_READ_ONLY {
            result.error.as_mut().unwrap().retryable = false;
        }
        return Event::DatabaseRecoveryResult(result);
    }
    if let Command::ReadOnlyQuery { request_id, .. } = command {
        return Event::ReadOnlyQueryResult {
            request_id,
            result: Err(message.into()),
        };
    }
    if let Command::History(request) = command {
        return Event::History(request.failed(message.into()));
    }
    let wiring_request = match &command {
        Command::GetClaudeAccounts { request_id }
        | Command::ClaudeAccountCommand { request_id, .. } => {
            Some(("claudeAccountsResult", *request_id))
        }
        Command::GetCodexAccounts { request_id }
        | Command::CodexAccountCommand { request_id, .. } => {
            Some(("codexAccountsResult", *request_id))
        }
        Command::GetAgyAccount { request_id }
        | Command::AgyAccountCommand { request_id, .. } => {
            Some(("agyAccountResult", *request_id))
        }
        Command::SetTaskStatus { request_id, .. } => Some(("taskStatusResult", *request_id)),
        Command::RescueSessionWithHandoff { request_id, .. }
        | Command::SubmitHandoffPreview { request_id, .. } => {
            Some(("rescueSessionWithHandoffResult", *request_id))
        }
        Command::LoadDshSession { request_id, .. } => Some(("dshSessionLoadResult", *request_id)),
        Command::LoadAntigravitySession { request_id, .. } => {
            Some(("antigravitySessionLoadResult", *request_id))
        }
        Command::RecheckEgress { request_id } => Some(("egressRecheckResult", *request_id)),
        Command::SetEgressExemption { request_id, .. } => {
            Some(("egressExemptionResult", *request_id))
        }
        Command::SetEgressRuleMode { request_id, .. } => {
            Some(("egressRuleModeResult", *request_id))
        }
        Command::SetEgressProtectionEnabled { request_id, .. } => {
            Some(("egressProtectionEnabledResult", *request_id))
        }
        Command::AcceptEgressBaseline { request_id, .. } => {
            Some(("egressBaselineResult", *request_id))
        }
        Command::CheckForUpdate { request_id } => Some(("updateCheckResult", *request_id)),
        Command::DownloadUpdate { request_id } => Some(("updateDownloadResult", *request_id)),
        Command::InstallUpdate { request_id } => Some(("updateInstallResult", *request_id)),
        Command::RunRetentionCleanup { request_id } => {
            Some(("retentionCleanupResult", *request_id))
        }
        _ => None,
    };
    if let Some((kind, request_id)) = wiring_request {
        return Event::Graph(
            json!({"type": kind, "requestId": request_id, "code": code, "error": message}),
        );
    }
    if matches!(&command, Command::AnswerAgentFolder { .. }) {
        return Event::AgentFolderResult { confirmed: false };
    }
    if let Command::SetAgentView { mode } = command {
        return Event::AgentViewResult {
            mode,
            folder: None,
            error: Some(message.into()),
        };
    }
    if let Command::SetCardSortMode { request_id, mode } = command {
        return Event::CardSortModeResult {
            request_id,
            mode,
            error: Some(message.into()),
        };
    }
    if let Command::FocusSessionCard { request_id, .. } = command {
        return Event::CardFocusFailed {
            request_id,
            message: message.into(),
        };
    }
    let request_id = match &command {
        Command::GetClaudeModelCatalog { request_id }
        | Command::GetClaudeQuotaRecovery { request_id, .. }
        | Command::ApplyClaudeQuotaRecovery { request_id, .. }
        | Command::GetClaudeRoleAssignments { request_id }
        | Command::GetClaudeModelPreferences { request_id }
        | Command::GetTimeZoneSettings { request_id }
        | Command::SetTimeZoneSettings { request_id, .. }
        | Command::SetCardDynamicSort { request_id, .. }
        | Command::SetClaudeRoleAssignments { request_id, .. }
        | Command::SaveClaudeAllocation { request_id, .. }
        | Command::SetClaudeModelPreferences { request_id, .. }
        | Command::GetProviderSettings { request_id }
        | Command::CheckDshCompaction { request_id, .. }
        | Command::SaveAgentAllocation { request_id, .. }
        | Command::SaveAgentChoice { request_id, .. }
        | Command::SwitchClaudeInPlace { request_id, .. }
        | Command::InspectAgentModels { request_id, .. }
        | Command::CompactAgentSession { request_id, .. }
        | Command::SetSessionEffort { request_id, .. }
        | Command::ConfirmAgentModelSwitch { request_id, .. }
        | Command::SaveProvider { request_id, .. }
        | Command::FetchProviderModels { request_id, .. }
        | Command::DeleteProvider { request_id, .. }
        | Command::SetActiveProvider { request_id, .. }
        | Command::ConfirmAntigravityRisk { request_id }
        | Command::StartSubscriptionLogin { request_id, .. }
        | Command::GetSubscriptionLoginStatus { request_id, .. }
        | Command::ReopenSubscriptionLogin { request_id, .. }
        | Command::CancelSubscriptionLogin { request_id, .. }
        | Command::CommitSubscriptionDraft { request_id, .. }
        | Command::OpenSubscriptionSettings { request_id, .. }
        | Command::CloseSubscriptionSettings { request_id, .. }
        | Command::RefreshSubscriptionModels { request_id, .. }
        | Command::RefreshSubscriptionAccounts { request_id, .. }
        | Command::SwitchSubscriptionAccount { request_id, .. }
        | Command::RemoveSubscriptionAccount { request_id, .. }
        | Command::CopySelection { request_id, .. }
        | Command::ScrollTo { request_id, .. } => Some(*request_id),
        Command::PutGeometry { sequence, .. } | Command::Applied { sequence, .. } => {
            Some(*sequence)
        }
        _ => None,
    };
    Event::StorageCommandRejected {
        request_id,
        code: code.into(),
        message: message.into(),
    }
}

type WritableDatabase = (
    Connection,
    matou_native_core::ownership::DatabaseOwner,
    PathBuf,
);

enum RecoveryOutcome {
    Opened(WritableDatabase),
    Exported(PathBuf),
}

fn await_database_recovery(
    mut recovery: RecoveryRequired,
    generation: &str,
    incoming: &Receiver<Command>,
    send: &async_channel::Sender<Event>,
) -> Result<Option<(WritableDatabase, String)>> {
    send.send_blocking(Event::DatabaseRecoveryRequired(
        DatabaseRecoveryDetails::from(&recovery),
    ))?;
    thread::scope(|scope| {
        type Attempt = (
            RecoveryActions,
            RecoveryRequired,
            std::result::Result<RecoveryOutcome, RecoveryActionError>,
        );
        let mut active: Option<(String, thread::ScopedJoinHandle<'_, Attempt>)> = None;
        let mut actions = Some(RecoveryActions::default());
        let mut closing = false;
        loop {
            if active
                .as_ref()
                .is_some_and(|(_, worker)| worker.is_finished())
                || closing
            {
                let Some((request_id, worker)) = active.take() else {
                    return Ok(None);
                };
                let (state, updated_recovery, result) = worker
                    .join()
                    .map_err(|_| anyhow!("database recovery worker panicked"))?;
                if closing {
                    return Ok(None);
                }
                actions = Some(state);
                recovery = updated_recovery;
                match result {
                    Ok(RecoveryOutcome::Opened(database)) => {
                        return Ok(Some((database, request_id)));
                    }
                    Ok(RecoveryOutcome::Exported(path)) => {
                        recovery_result(
                            send,
                            DatabaseRecoveryResult {
                                request_id,
                                exported_path: Some(path),
                                error: None,
                            },
                        )?;
                    }
                    Err(error) => {
                        send.send_blocking(Event::DatabaseRecoveryRequired(
                            DatabaseRecoveryDetails::from(&recovery),
                        ))?;
                        recovery_result(
                            send,
                            DatabaseRecoveryResult::failed(
                                request_id,
                                error.stage,
                                format!("{:#}", error.cause),
                            ),
                        )?;
                    }
                }
            }
            let command = if active.is_some() {
                incoming.recv_timeout(Duration::from_millis(10))
            } else {
                incoming
                    .recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
            };
            match command {
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) | Ok(Command::Shutdown) => {
                    closing = true;
                }
                Ok(command) if !StoragePhase::Recovery.accepts(&command) => {
                    send.send_blocking(storage_command_rejected(
                        command,
                        STORAGE_READ_ONLY,
                        STORAGE_RECOVERY_WAITING,
                    ))?;
                }
                Ok(Command::DatabaseRecovery { request_id, action }) => {
                    let reject = if active.is_some() {
                        Some(("RECOVERY_BUSY", DATABASE_RECOVERY_BUSY))
                    } else if action
                        .expected_recovery_id()
                        .is_some_and(|id| id != recovery.recovery_id)
                    {
                        Some(("RECOVERY_ID_CHANGED", RECOVERY_ID_CHANGED))
                    } else {
                        None
                    };
                    if let Some((code, message)) = reject {
                        recovery_result(
                            send,
                            DatabaseRecoveryResult::failed(request_id, code, message),
                        )?;
                        continue;
                    }
                    let Ok(archive_id) = Uuid::parse_str(&request_id) else {
                        recovery_result(
                            send,
                            DatabaseRecoveryResult::failed(
                                request_id,
                                "RECOVERY_REQUEST_ID_INVALID",
                                "无效的数据库恢复请求编号",
                            ),
                        )?;
                        continue;
                    };
                    let mut state = actions.take().expect("idle recovery state");
                    let mut snapshot = recovery.clone();
                    let worker = thread::Builder::new()
                        .name("matou-database-recovery".into())
                        .spawn_scoped(scope, move || {
                            let opening = match &action {
                                DatabaseRecoveryAction::RetryOpen { .. } => OpeningAction::Retry,
                                DatabaseRecoveryAction::RestoreBackup { backup_id, .. } => {
                                    OpeningAction::Restore(backup_id)
                                }
                                DatabaseRecoveryAction::StartEmptyDatabase { .. } => {
                                    OpeningAction::StartEmpty
                                }
                                DatabaseRecoveryAction::ExportRecoveryBundle => {
                                    let result = state.retry_pending_cleanup().and_then(|()| {
                                        crate::readonly_export::export_pending(&snapshot, now)
                                            .map(RecoveryOutcome::Exported)
                                            .map_err(|cause| RecoveryActionError {
                                                stage: "DATABASE_EXPORT_FAILED",
                                                cause,
                                            })
                                    });
                                    return (state, snapshot, result);
                                }
                            };
                            let result = state.open(
                                &snapshot,
                                generation,
                                archive_id,
                                action.expected_recovery_id().expect("opening action"),
                                opening,
                            );
                            if let Err(error) = &result
                                && !matches!(action, DatabaseRecoveryAction::RetryOpen { .. })
                                && !matches!(error.stage, "marker" | "fence" | "cleanup" | "lease")
                            {
                                refresh_recovery_backups(&mut snapshot);
                            }
                            (state, snapshot, result.map(RecoveryOutcome::Opened))
                        })
                        .context("start database recovery worker")?;
                    active = Some((request_id, worker));
                }
                Ok(_) => unreachable!("only recovery commands passed the storage gate"),
            }
        }
    })
}

fn refresh_recovery_backups(recovery: &mut RecoveryRequired) {
    let root = recovery
        .durable_database_path
        .parent()
        .expect("validated recovery data root");
    match BackupService::new(root).and_then(|backups| backups.list_valid()) {
        Ok(mut backups) => {
            backups.truncate(DEFAULT_MAX_BACKUPS);
            recovery.backups = backups;
            recovery.backup_list_error = None;
        }
        Err(error) => {
            recovery.backup_list_error = Some(RecoveryError {
                code: "BACKUP_LIST_FAILED".into(),
                message: format!("{error:#}"),
                retryable: true,
            });
        }
    }
}

fn run(
    options: LaunchOptions,
    incoming: Receiver<Command>,
    send: &async_channel::Sender<Event>,
    shutdown_requested: &OnceLock<bool>,
    fixtures: OfflineFixtures,
    live_services: bool,
    restore_verification_v1: bool,
    composer_v1: bool,
) -> Result<()> {
    let mut wiring = RuntimeWiring::new(fixtures, &options.shell_home, live_services)?;
    wiring.restore_verification_v1 = restore_verification_v1 && composer_v1;
    wiring.composer_v1 = composer_v1;
    let generation = id();
    let bootstrap = match startup::open(&options.data_root, &generation) {
        Ok(value) => value,
        Err(error) => {
            let kind = if error
                .downcast_ref::<matou_native_core::storage::MigrationChecksumMismatch>()
                .is_some()
            {
                Some(StartupBlockKind::MigrationChecksum)
            } else if error.downcast_ref::<std::io::Error>().is_some_and(|e| {
                matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound
                        | std::io::ErrorKind::PermissionDenied
                        | std::io::ErrorKind::NotADirectory
                        | std::io::ErrorKind::AlreadyExists
                )
            }) {
                Some(StartupBlockKind::Configuration)
            } else {
                None
            };
            if let Some(kind) = kind {
                let _ = send.send_blocking(Event::StartupBlocked(StartupBlock {
                    kind,
                    message: format!("{error:#}"),
                }));
            }
            return Err(error);
        }
    };
    let (database, mut recovery_request) = match bootstrap {
        BootstrapResult::Writable {
            connection,
            ownership,
            data_root,
        } => ((connection, ownership, data_root), None),
        BootstrapResult::ReadOnly {
            connection,
            data_root,
            reason,
        } => return run_read_only(connection, data_root, reason, incoming, send, &mut wiring),
        BootstrapResult::RecoveryRequired(recovery) => {
            let Some((database, request_id)) =
                await_database_recovery(recovery, &generation, &incoming, send)?
            else {
                return Ok(());
            };
            (database, Some(request_id))
        }
    };
    let result = run_writable(
        options,
        incoming,
        send,
        shutdown_requested,
        database,
        &mut recovery_request,
        &generation,
        &mut wiring,
        live_services,
    );
    if let (Some(request_id), Err(error)) = (recovery_request, &result) {
        recovery_result(
            send,
            DatabaseRecoveryResult::failed(
                request_id,
                "runtime-initialization",
                format!("{error:#}"),
            ),
        )?;
    }
    result
}

fn run_read_only(
    connection: Connection,
    data_root: PathBuf,
    reason: ReadOnlyReason,
    incoming: Receiver<Command>,
    send: &async_channel::Sender<Event>,
    wiring: &mut RuntimeWiring,
) -> Result<()> {
    let history = HistoryWorker::new(data_root.clone())?;
    let (workspace, projection) = match ReadOnlyWorkspace::new(&connection) {
        Ok((workspace, active)) => {
            let projection = ReadOnlyProjection {
                workspaces: workspace.workspaces.clone(),
                tasks: workspace.tasks.clone(),
                task_activity: workspace.task_activity.clone(),
                active,
            };
            (Ok(workspace), Ok(projection))
        }
        Err(error) => {
            let message = format!("{error:#}");
            (Err(message.clone()), Err(message))
        }
    };
    let mut current_graph = projection
        .as_ref()
        .map(|projection| projection.active.graph.clone())
        .unwrap_or(Value::Null);
    send.send_blocking(Event::ReadOnlyReady { reason, projection })?;
    thread::scope(|scope| -> Result<()> {
        let mut export: Option<(String, thread::ScopedJoinHandle<'_, Result<PathBuf>>)> = None;
        let mut replay = crate::conversation::history::ReplayReads::default();
        let dsh_root = wiring
            .fixtures
            .dsh_session_root
            .clone()
            .or_else(|| crate::owner::dsh_history_root(wiring.fixtures.provider_environment.as_ref()));
        let mut pending_history = 0;
        loop {
            for reply in replay.replies() {
                send.send_blocking(Event::Conversation {
                    card_id: reply.card,
                    update: ConversationUpdate::HistoryResult {
                        request: reply.request,
                        result: reply.result,
                    },
                })?;
            }
            while let Some(reply) = history.try_recv()? {
                pending_history -= 1;
                send.send_blocking(Event::History(reply))?;
            }
            if export.as_ref().is_some_and(|(_, job)| job.is_finished()) {
                let (request_id, job) = export.take().unwrap();
                let result = job
                    .join()
                    .map_err(|_| anyhow!("database export worker panicked"))?;
                recovery_result(
                    send,
                    match result {
                        Ok(path) => DatabaseRecoveryResult {
                            request_id,
                            exported_path: Some(path),
                            error: None,
                        },
                        Err(error) => DatabaseRecoveryResult::failed(
                            request_id,
                            "DATABASE_EXPORT_FAILED",
                            format!("{error:#}"),
                        ),
                    },
                )?;
            }
            let received = if export.is_some() || pending_history != 0 || replay.pending() {
                incoming.recv_timeout(Duration::from_millis(10))
            } else {
                incoming
                    .recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
            };
            let command = match received {
                Ok(Command::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Ok(command) => command,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
            };
            if !StoragePhase::ReadOnly.accepts(&command) {
                let event =
                    storage_command_rejected(command, STORAGE_READ_ONLY, STORAGE_READ_ONLY_MESSAGE);
                send.send_blocking(with_graph_projection(event, current_graph.clone()))?;
                continue;
            }
            if let Some(reply) = wiring.handle(&command, &data_root, None) {
                send.send_blocking(with_graph_projection(reply, current_graph.clone()))?;
                continue;
            }
            match command {
                Command::GetTimeZoneSettings { request_id } => {
                    let result = read_claude_time_zone(&connection)
                        .map(time_zone_snapshot)
                        .map_err(|_| TimeZoneSettingsError::Storage);
                    send.send_blocking(Event::TimeZoneSettings(TimeZoneSettingsReply {
                        request_id,
                        result,
                    }))?;
                }
                Command::ReadOnlyQuery { request_id, query } => {
                    let result = match &workspace {
                        Ok(workspace) => workspace
                            .navigate(query)
                            .map_err(|error| format!("{error:#}")),
                        Err(error) => Err(error.clone()),
                    };
                    if let Ok(navigation) = &result {
                        current_graph = navigation.graph.clone();
                    }
                    send.send_blocking(Event::ReadOnlyQueryResult { request_id, result })?;
                }
                Command::Conversation {
                    card_id,
                    action:
                        crate::protocol::ConversationAction::ReadHistory {
                            from,
                            through,
                            request,
                        },
                } => {
                    use crate::conversation::history::HistoryResult;
                    if let Some(request) = &request {
                        match crate::owner::read_only_replay(
                            &connection,
                            &data_root,
                            dsh_root.as_deref(),
                            &mut replay,
                            &card_id,
                            request.clone(),
                        ) {
                            Ok(true) => continue,
                            Err(gap) => {
                                send.send_blocking(Event::Conversation {
                                    card_id,
                                    update: ConversationUpdate::HistoryResult {
                                        request: request.clone(),
                                        result: HistoryResult::Failed(gap),
                                    },
                                })?;
                                continue;
                            }
                            Ok(false) => {}
                        }
                    }
                    let update = match crate::owner::read_only_conversation_history(
                        &connection,
                        &data_root,
                        &card_id,
                        from,
                        through,
                    ) {
                        Ok((page, tail)) => match request {
                            Some(request) => ConversationUpdate::HistoryResult {
                                request,
                                result: HistoryResult::Legacy { page, tail },
                            },
                            None => ConversationUpdate::History { page, tail },
                        },
                        Err(_) if request.is_some() => ConversationUpdate::HistoryResult {
                            request: request.unwrap(),
                            result: HistoryResult::Failed(
                                crate::conversation::history::HistoryGapKind::UnreadableTranscript,
                            ),
                        },
                        Err(error) => ConversationUpdate::Error {
                            code: "CONVERSATION_HISTORY_FAILED".into(),
                            message: format!("{error:#}"),
                        },
                    };
                    send.send_blocking(Event::Conversation { card_id, update })?;
                }
                Command::History(request) => {
                    let id = request.session_id();
                    match matou_native_core::sessions::get_session(&connection, id)
                        .and_then(|session| session.with_context(|| format!("会话不存在：{id}")))
                    {
                        Ok(_) => {
                            history.send(request)?;
                            pending_history += 1;
                        }
                        Err(error) => send
                            .send_blocking(Event::History(request.failed(format!("{error:#}"))))?,
                    }
                }
                Command::DatabaseRecovery { request_id, .. } => {
                    if export.is_some() {
                        recovery_result(
                            send,
                            DatabaseRecoveryResult::failed(
                                request_id,
                                "RECOVERY_BUSY",
                                DATABASE_RECOVERY_BUSY,
                            ),
                        )?;
                    } else if Uuid::parse_str(&request_id).is_err() {
                        recovery_result(
                            send,
                            DatabaseRecoveryResult::failed(
                                request_id,
                                "RECOVERY_REQUEST_ID_INVALID",
                                "无效的数据库恢复请求编号",
                            ),
                        )?;
                    } else {
                        let root = &data_root;
                        let job = thread::Builder::new()
                            .name("matou-read-only-export".into())
                            .spawn_scoped(scope, move || {
                                crate::readonly_export::export(root, now())
                            });
                        match job {
                            Ok(job) => export = Some((request_id, job)),
                            Err(error) => recovery_result(
                                send,
                                DatabaseRecoveryResult::failed(
                                    request_id,
                                    "DATABASE_EXPORT_FAILED",
                                    error.to_string(),
                                ),
                            )?,
                        }
                    }
                }
                _ => unreachable!("only read-only commands passed the storage gate"),
            }
        }
        Ok(())
    })?;
    drop(workspace);
    connection.close().map_err(|(_, error)| error)?;
    Ok(())
}

struct ReadOnlyWorkspace<'a> {
    connection: &'a Connection,
    navigation: WindowNavigation,
    workspaces: Vec<Workspace>,
    tasks: Vec<Task>,
    task_activity: Vec<tasks::TaskActivity>,
}

impl<'a> ReadOnlyWorkspace<'a> {
    fn new(connection: &'a Connection) -> Result<(Self, ReadOnlyNavigation)> {
        let hierarchy = hierarchy::read_hierarchy(connection, MAIN_WINDOW_ID)?;
        let mut workspaces = workspaces::list_workspaces(connection)?;
        sort_workspaces(&mut workspaces);
        let mut tasks = Vec::new();
        for workspace in &workspaces {
            tasks.extend(tasks::list_tasks(
                connection,
                MAIN_WINDOW_ID,
                &workspace.id,
            )?);
        }
        let mut workspace = Self {
            connection,
            navigation: hierarchy.navigation,
            workspaces,
            tasks,
            task_activity: tasks::list_task_activity(connection)?,
        };
        let initial = workspace.project(workspace.navigation.clone(), None)?;
        workspace.navigation = initial.hierarchy.navigation.clone();
        Ok((workspace, initial))
    }

    fn navigate(&self, query: ReadOnlyQuery) -> Result<ReadOnlyNavigation> {
        let mut navigation = self.navigation.clone();
        let mut required_session = None;
        let selected_scene = match query {
            ReadOnlyQuery::Workspace { workspace_id } => {
                ensure!(
                    self.workspaces
                        .iter()
                        .any(|workspace| workspace.id == workspace_id),
                    "工作空间不存在：{workspace_id}"
                );
                navigation.active_workspace_id = Some(workspace_id);
                None
            }
            ReadOnlyQuery::Task { task_id } => {
                self.select_task(&mut navigation, &task_id)?;
                None
            }
            ReadOnlyQuery::Scene { scene_id } => Some(scene_id),
            ReadOnlyQuery::Session {
                scene_id,
                session_id,
            } => {
                navigation
                    .session_by_scene
                    .insert(scene_id.clone(), session_id.clone());
                required_session = Some(session_id);
                Some(scene_id)
            }
        };
        if let Some(scene_id) = selected_scene {
            let task_id: String = self
                .connection
                .query_row(
                    "SELECT task_id FROM scenes WHERE id = ? AND archived_at IS NULL",
                    [&scene_id],
                    |row| row.get(0),
                )
                .with_context(|| format!("页签不存在或无法读取：{scene_id}"))?;
            self.select_task(&mut navigation, &task_id)?;
            navigation.scene_by_task.insert(task_id, scene_id);
        }
        self.project(navigation, required_session.as_deref())
    }

    fn select_task(&self, navigation: &mut WindowNavigation, task_id: &str) -> Result<()> {
        let task = self
            .tasks
            .iter()
            .find(|task| task.id == task_id)
            .with_context(|| format!("事项不存在：{task_id}"))?;
        navigation.active_workspace_id = Some(task.workspace_id.clone());
        navigation
            .task_by_workspace
            .insert(task.workspace_id.clone(), task_id.into());
        Ok(())
    }

    fn project(
        &self,
        mut navigation: WindowNavigation,
        required_session: Option<&str>,
    ) -> Result<ReadOnlyNavigation> {
        let workspace = choose_read_only(
            &self.workspaces,
            navigation.active_workspace_id.as_ref(),
            |w| &w.id,
        );
        navigation.active_workspace_id = workspace.map(|workspace| workspace.id.clone());
        let mut scenes = Vec::new();
        let mut graph = json!({"nodes": []});
        let mut geometry = Vec::new();
        if let Some(workspace) = workspace {
            let tasks = self
                .tasks
                .iter()
                .filter(|task| task.workspace_id == workspace.id);
            let task = navigation
                .task_by_workspace
                .get(&workspace.id)
                .and_then(|id| tasks.clone().find(|task| &task.id == id))
                .or_else(|| tasks.clone().next());
            if let Some(task) = task {
                navigation
                    .task_by_workspace
                    .insert(workspace.id.clone(), task.id.clone());
                scenes = hierarchy::list_scenes(self.connection, &task.id)?;
                let scene =
                    choose_read_only(&scenes, navigation.scene_by_task.get(&task.id), |s| &s.id);
                if let Some(scene) = scene {
                    navigation
                        .scene_by_task
                        .insert(task.id.clone(), scene.id.clone());
                    graph = matou_native_core::session_graph::project_scene_graph(
                        self.connection,
                        &scene.id,
                        None,
                    )?;
                    let counts = hierarchy::cards::scene_workspace_session_counts(
                        self.connection,
                        &scene.id,
                    )?;
                    graph["workspaceSessionCount"] = json!(counts.values().sum::<i64>());
                    graph["workspaceSessionCountByTask"] = json!(counts);
                    let ids = graph["nodes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|node| node["archivedAt"].is_null())
                        .filter_map(|node| node["sessionId"].as_str());
                    let session = navigation
                        .session_by_scene
                        .get(&scene.id)
                        .and_then(|id| ids.clone().find(|session_id| *session_id == id))
                        .or_else(|| ids.clone().next());
                    if let Some(id) = required_session {
                        ensure!(session == Some(id), "页签中没有该会话：{id}");
                    }
                    if let Some(id) = session {
                        navigation
                            .session_by_scene
                            .insert(scene.id.clone(), id.into());
                        graph["focusedSessionId"] = json!(id);
                    } else {
                        navigation.session_by_scene.remove(&scene.id);
                    }
                    geometry = matou_native_core::geometry::list(self.connection, &scene.id)?;
                } else {
                    navigation.scene_by_task.remove(&task.id);
                }
            } else {
                navigation.task_by_workspace.remove(&workspace.id);
            }
        }
        let hierarchy = hierarchy::read_hierarchy_at(self.connection, navigation)?;
        Ok(ReadOnlyNavigation {
            hierarchy,
            scenes,
            graph,
            geometry,
        })
    }
}

fn choose_read_only<'a, T>(
    items: &'a [T],
    preferred: Option<&String>,
    id: impl Fn(&T) -> &String,
) -> Option<&'a T> {
    preferred
        .and_then(|preferred| items.iter().find(|item| id(item) == preferred))
        .or_else(|| items.first())
}

fn run_writable(
    options: LaunchOptions,
    incoming: Receiver<Command>,
    send: &async_channel::Sender<Event>,
    shutdown_requested: &OnceLock<bool>,
    (mut connection, ownership, data_root): WritableDatabase,
    recovery_request: &mut Option<String>,
    generation: &str,
    wiring: &mut RuntimeWiring,
    live_services: bool,
) -> Result<()> {
    for path in [&options.workspace, &options.shell_home] {
        if let Err(error) = std::fs::create_dir_all(path) {
            send.send_blocking(Event::StartupBlocked(StartupBlock {
                kind: StartupBlockKind::Configuration,
                message: error.to_string(),
            }))?;
            return Err(error.into());
        }
    }
    wiring.claude_accounts = crate::claude_accounts::AccountWorker::start(
        &data_root,
        live_services,
        wiring.fixtures.claude_accounts_engine.take(),
    )
    .ok();
    wiring.native_accounts = crate::native_accounts::NativeAccountWorker::start(
        data_root.clone(),
        std::env::vars_os().collect(),
    )
    .ok();
    let history = HistoryWorker::new(data_root.clone())?;
    let window_id = MAIN_WINDOW_ID;
    environment_runtime::reconcile_transitions(&mut connection, now())?;
    let input = BootstrapWindowInput {
        window_id: window_id.into(),
        default_root_directory: options.workspace.to_string_lossy().into_owned(),
        default_name: options
            .workspace
            .file_name()
            .context("workspace name")?
            .to_string_lossy()
            .into_owned(),
        now: now(),
    };
    let initial_bootstrap_profile = if wiring.composer_v1 && wiring.restore_verification_v1 {
        LaunchProfile::default_agent(&data_root)
    } else {
        LaunchProfile::Shell
    };
    let bootstrap_ids = HierarchyIds {
        workspace_id: id(),
        execution_context_id: id(),
        task_id: id(),
        scene_id: id(),
        root_node_id: id(),
        session_id: id(),
        mount_id: id(),
    };
    let hierarchy = hierarchy::bootstrap_window_with_profile(
        &mut connection,
        &CommandMetadata {
            command_id: id(),
            command_type: "window.bootstrap".into(),
            request_hash: serde_json::to_string(&input)?,
            causation_id: None,
            correlation_id: None,
        },
        &input,
        &bootstrap_ids,
        "默认",
        initial_bootstrap_profile,
        now(),
    )?;
    let mut owner = ShellOwner::new(connection, ownership, id)?;
    owner.data_root = Some(data_root.clone());
    owner.restore_verification_v1 = wiring.restore_verification_v1;
    owner.composer_v1 = wiring.composer_v1;
    if owner.unified_agent_view() {
        let _ = owner.clear_stale_restoring_agent_bindings();
    }
    if initial_bootstrap_profile.is_agent()
        && hierarchy
            .session
            .as_ref()
            .is_some_and(|s| s.id == bootstrap_ids.session_id)
    {
        let _ = owner.open_standby_agent_launchpad(&data_root, &bootstrap_ids.session_id);
    }
    let (sessions, clean_exit) = match run_writable_domain(
        options,
        incoming,
        send,
        shutdown_requested,
        data_root.clone(),
        recovery_request,
        generation,
        wiring,
        live_services,
        hierarchy,
        &history,
        &mut owner,
    ) {
        Ok(outcome) => outcome,
        Err(error) => (Err(error), false),
    };
    // The command loop has stopped. Commit all remaining input before any exit backup.
    if let Err(error) = owner.control_storage().execute(
        "UPDATE session_canvas_memberships
         SET last_user_interaction_seq = pending_user_interaction_seq,
             pending_user_interaction_seq = 0
         WHERE pending_user_interaction_seq > 0",
        [],
    ) {
        eprintln!("[session-order] Could not settle pending interactions at shutdown: {error:#}");
    }
    let backup = clean_exit.then(|| owner.backup_for_clean_exit(&data_root));
    drop(owner);
    shutdown_result(sessions, backup)
}

fn run_writable_domain(
    options: LaunchOptions,
    incoming: Receiver<Command>,
    send: &async_channel::Sender<Event>,
    shutdown_requested: &OnceLock<bool>,
    data_root: PathBuf,
    recovery_request: &mut Option<String>,
    generation: &str,
    wiring: &mut RuntimeWiring,
    live_services: bool,
    hierarchy: HierarchyResult,
    history: &HistoryWorker,
    owner: &mut ShellOwner,
) -> Result<(Result<()>, bool)> {
    let window_id = MAIN_WINDOW_ID;
    let mut scene_id = hierarchy.scene.as_ref().map(|scene| scene.id.clone());
    let mut active_task = hierarchy.task.as_ref().map(|task| task.id.clone());
    owner.rollback_interrupted_catalog_loads()?;
    owner.provider_environment = wiring.fixtures.provider_environment.take();
    owner.antigravity_home = Some(options.shell_home.clone());
    owner.dsh_session_root = wiring
        .fixtures
        .dsh_session_root
        .clone()
        .or_else(dsh_catalog::default_session_root);
    owner.fork_worktree_root = wiring.fixtures.fork_worktree_root.take();
    owner.fork_setup = wiring.fixtures.fork_setup.take();
    // Declared after the lease-owning host state so early returns also join the worker first.
    let locale = match current_interface_locale(read_locale_preference(&data_root)) {
        InterfaceLocale::English => ProviderConfigLocale::En,
        InterfaceLocale::Chinese => ProviderConfigLocale::ZhCn,
    };
    let provider_store = Arc::new(ProviderConfigStore::new(&data_root, locale).with_agy_profile(&options.shell_home));
    let subscriptions = if live_services {
        match SubscriptionService::new(
            data_root.clone(),
            Arc::clone(&provider_store),
            owner.launch_environment(),
        ) {
            Ok(service) => Some(Arc::new(service)),
            Err(_) => {
                eprintln!("[subscription] Could not start the model router supervisor");
                None
            }
        }
    } else {
        None
    };
    wiring.subscriptions = subscriptions.clone();
    owner.subscriptions = subscriptions.clone();
    let mut provider_settings = ProviderSettingsWorker::new(
        data_root.clone(),
        Arc::clone(&provider_store),
        subscriptions.clone(),
    )?;
    let mut sessions = HashSet::new();
    let mut active_workspace = hierarchy
        .workspace
        .as_ref()
        .map(|workspace| workspace.id.clone());
    let mut checks = WorkspacePathChecks::default();
    let mut startup_order = HashMap::new();
    let mut startup_restores = Vec::new();
    // Startup parking is independent from the existing path-repair rebuild queue.
    let mut startup_deferred = HashSet::new();
    for (session_id, workspace_id, automatic) in
        owner.startup_recovery_candidates(scene_id.as_deref(), &options.shell_home)?
    {
        if automatic && startup_order.len() < 16 {
            startup_order.insert(session_id.clone(), startup_order.len());
            let fresh_codex = owner.prepare_fresh_codex_start(&session_id)?;
            let recovering = !fresh_codex
                && !owner.unbound_provider_can_start_fresh(&session_id, "antigravity")?;
            startup_restores.push((session_id, workspace_id, recovering, fresh_codex));
        } else {
            startup_deferred.insert(session_id);
        }
    }
    let graph = active_graph(owner, scene_id.as_deref(), window_id, &startup_deferred)?;
    let mut focused_session = graph["focusedSessionId"].as_str().map(str::to_owned);
    let mut pending_launch = unstarted_sessions(owner, &graph, &sessions)?;
    pending_launch.retain(|id| !startup_deferred.contains(id));
    let startup_switch_candidates: HashSet<String> = startup_restores
        .iter()
        .map(|(id, _, _, _)| id.clone())
        .chain(startup_deferred.iter().cloned())
        .chain(pending_launch.iter().cloned())
        .collect();
    owner.recover_interrupted_switches(
        &data_root,
        startup_switch_candidates.iter().map(String::as_str),
    )?;
    let mut foreground_sessions: HashSet<_> = launchable_ids(&graph).map(str::to_owned).collect();
    let mut deferred_recovery = HashSet::new();
    let mut environment_changes = HashMap::<String, EnvironmentChange>::new();
    let mut launch_preparations = HashMap::<String, PendingAgentLaunch>::new();
    let mut pending_background_stops = HashMap::<String, PendingClaudeBackgroundStop>::new();
    let mut skip_claude_continuation = HashSet::new();
    let mut antigravity_stagger =
        antigravity_launch::LaunchStagger::from_environment(&owner.launch_environment());
    let mut recovering = HashMap::<String, String>::new();
    // A failed launch stays blocked until an explicit retry starts a worker.
    let mut failed_launches = HashMap::new();
    let mut launch_retries = HashMap::<String, LaunchRetry>::new();
    let mut launch_validated = false;
    let mut pending_input = VecDeque::<PendingInput>::new();
    let mut shell_promotions = HashMap::<String, ShellPromotion>::new();
    let mut retry_pending_input = false;
    let mut terminal_layouts = HashMap::new();
    let mut next_workspace_poll = Instant::now() + WORKSPACE_POLL_INTERVAL;
    if let Some(workspace_id) = &active_workspace {
        checks.request(owner, workspace_id)?;
    }
    for (session_id, workspace_id, recovering, fresh_codex) in startup_restores {
        if !pending_launch.contains(&session_id) {
            checks.request(owner, &workspace_id)?;
            launch_retries.insert(
                session_id,
                LaunchRetry {
                    activity: LaunchActivity::Preserve,
                    workspace_id,
                    recovering,
                    validated: false,
                    fresh_codex,
                    claude_rebuild: None,
                },
            );
        }
    }
    let mut projected_paths = owner
        .workspace_path_states()?
        .into_iter()
        .map(|state| (state.workspace_id.clone(), state))
        .collect::<BTreeMap<_, _>>();
    let mut active_path_invalid =
        workspace_is_invalid(&projected_paths, active_workspace.as_deref());
    let mut next_active_check = Instant::now() + active_path_interval(active_path_invalid);
    send.send_blocking(Event::WorkspacePaths(
        projected_paths.values().cloned().collect(),
    ))?;
    let scenes = hierarchy
        .task
        .as_ref()
        .map(|task| owner.scenes(&task.id))
        .transpose()?
        .unwrap_or_default();
    let mut last_sent_task_activity = send_sidebar(owner, window_id, send)?;
    let ready_event = Event::Ready {
        hierarchy,
        scenes,
        graph,
        geometry: scene_id
            .as_deref()
            .map(|id| owner.geometry(id))
            .transpose()?
            .unwrap_or_default(),
    };
    let mut dirty = HashSet::<String>::new();
    let mut sequence = HashMap::<String, u64>::new();
    let mut views = HashMap::<String, PendingView>::new();
    let mut quota_reads = Vec::<(u64, String, Option<Command>, Receiver<Result<Value>>)>::new();
    let mut quota_retry_results = HashMap::<String, (u64, String, Value)>::new();
    let mut quota_applies = HashSet::<String>::new();
    let mut scroll_requests = HashMap::<String, u64>::new();
    let mut pickers = HashMap::<String, claude_picker::Picker>::new();
    let mut official_switchers = HashMap::<String, official_switcher::OfficialSwitcher>::new();
    let mut frame_delivery = HashMap::<String, FrameDelivery>::new();
    let mut operations = Vec::<WorkerOperation>::new();
    let mut shell_submissions = HashMap::<String, PendingShellSubmission>::new();
    let mut replay_shell_inputs = VecDeque::<Command>::new();
    let mut conversation_branches = crate::owner::BranchQueue::default();
    let mut deferred_command = None;
    let mut searches = Vec::<(String, u64, Receiver<Result<SearchResult>>)>::new();
    let mut copies = Vec::<(u64, String, bool, Receiver<Result<SelectionCopy>>)>::new();
    let mut navigation_publications = VecDeque::new();
    let mut graph_dirty = false;
    let mut provider_identity_events = Vec::new();
    let mut agent_notifications = Vec::new();
    let mut provider_starting = HashMap::new();
    let mut claude_launch_targets = HashMap::new();
    let mut permission_changes = HashMap::<String, PermissionChange>::new();
    let mut permission_results = Vec::new();
    let mut model_results = Vec::new();
    let mut agy_catalog_rev = agent_switch::official_agy::catalog_revision();
    let mut agy_catalog_warmed: HashSet<String> = HashSet::new();
    // An unconfirmed checkpoint may already have changed the conversation.
    // Do not try again on subsequent turns until a manual checkpoint succeeds.
    let mut agy_auto_failed = HashSet::<String>::new();
    let mut latest_handoff_requests = HashMap::<String, u64>::new();
    let (handoff_previews_send, handoff_previews_receive) =
        mpsc::channel::<(u64, HandoffPreviewKey, HandoffBrief)>();
    let (catalog_requests, catalog_replies) = start_provider_catalog(
        owner.dsh_session_root.clone(),
        owner.codex_session_root(),
        antigravity_catalog::catalog_root(&options.shell_home, &owner.launch_environment()),
    )?;
    let (model_catalog_requests, model_catalog_commands) = mpsc::channel();
    let (model_catalog_results, model_catalog_replies) = mpsc::channel();
    let worker_results = model_catalog_results.clone();
    let model_catalog_worker = thread::Builder::new()
        .name("claude-model-catalog".into())
        .spawn(move || {
            for request_id in model_catalog_commands {
                let result = ClaudeModelCatalogResult::Models(claude_model_catalog::models());
                if worker_results
                    .send(ClaudeModelCatalogReply { request_id, result })
                    .is_err()
                {
                    break;
                }
            }
        });
    let (role_requests, role_commands) = mpsc::channel();
    let (role_results, role_replies) = mpsc::channel();
    let (time_zone_changed, time_zone_changes) = mpsc::channel();
    let role_data_root = data_root.clone();
    let time_zone_events = send.clone();
    let switch_store = Arc::clone(&provider_store);
    let role_worker = thread::Builder::new()
        .name("claude-role-assignments".into())
        .spawn(move || {
            for request in role_commands {
                let reply = match request {
                    RoleAssignmentsRequest::Recover(role, target, reply) => {
                        let _ = reply.send(save_quota_role(&role_data_root, &role, &target));
                        continue;
                    }
                    RoleAssignmentsRequest::Get {
                        request_id,
                        include_compaction,
                    } => {
                        let preferences = load_role_preferences(&role_data_root);
                        ClaudeModelPreferencesReply {
                            roles: ClaudeRoleAssignmentsReply {
                                request_id,
                                assignments: Some(preferences.assignments),
                                web_search: preferences.web_search.map(Some),
                                error: None,
                            },
                            compaction: include_compaction.then_some(preferences.compaction),
                        }
                    }
                    RoleAssignmentsRequest::Set {
                        request_id,
                        assignments,
                        web_search,
                        compaction,
                        include_compaction,
                        allocation,
                    } => save_role_assignments_inner(
                        &role_data_root,
                        request_id,
                        &assignments,
                        web_search.as_ref(),
                        compaction.as_ref(),
                        allocation
                            .as_ref()
                            .map(|all| (provider_store.as_ref(), all.as_deref())),
                    )
                    .map(|mut reply| {
                        if !include_compaction {
                            reply.compaction = None;
                        }
                        reply
                    })
                    .unwrap_or_else(|error| ClaudeModelPreferencesReply {
                        roles: ClaudeRoleAssignmentsReply {
                            request_id,
                            assignments: None,
                            web_search: None,
                            error: Some(format!("{error:#}")),
                        },
                        compaction: None,
                    }),
                    RoleAssignmentsRequest::ForLaunch(reply) => {
                        let _ = reply.send(load_role_preferences(&role_data_root));
                        continue;
                    }
                    RoleAssignmentsRequest::TimeZone {
                        request_id,
                        setting,
                    } => {
                        let result = time_zone_settings(&role_data_root, setting.as_ref());
                        if setting.is_some() && result.is_ok() {
                            let _ = time_zone_changed.send(());
                        }
                        if time_zone_events
                            .send_blocking(Event::TimeZoneSettings(TimeZoneSettingsReply {
                                request_id,
                                result,
                            }))
                            .is_err()
                        {
                            break;
                        }
                        continue;
                    }
                };
                if role_results.send(reply).is_err() {
                    break;
                }
            }
        })?;
    let mut catalog_loads = HashMap::<String, CatalogLoad>::new();
    let mut catalog_lists = Vec::new();
    let mut catalog_details = Vec::new();
    let mut catalog_load_errors = Vec::new();
    let mut tasks_dirty = false;
    let mut rescues = HashMap::<u64, PendingRescue>::new();
    if recovery_request.is_some() {
        // Reject commands already on the wire during the recovered bootstrap.
        // Neither a second action nor ordinary writes join the new workspace.
        for command in incoming.try_iter() {
            match command {
                Command::Shutdown => return Ok((Ok(()), false)),
                Command::DatabaseRecovery { request_id, .. } => recovery_result(
                    send,
                    DatabaseRecoveryResult::failed(
                        request_id,
                        "RECOVERY_BUSY",
                        DATABASE_RECOVERY_BUSY,
                    ),
                )?,
                command => send.send_blocking(storage_command_rejected(
                    command,
                    STORAGE_READ_ONLY,
                    STORAGE_RECOVERY_WAITING,
                ))?,
            }
        }
    }
    // A recovery startup keeps its existing isolation even after it opens a
    // replacement database. A subsequent ordinary startup may serve control.
    let mut control = if recovery_request.is_none() {
        match ControlServer::start(&data_root, generation) {
            Ok(control) => {
                let bin = match crate::mt_cli::install_shim(&data_root) {
                    Ok(bin) => Some(bin),
                    Err(error) => {
                        eprintln!("[host-control] could not install mt: {error:#}");
                        None
                    }
                };
                owner.set_run_control(control.runs(), bin);
                Some(control)
            }
            Err(error) => {
                eprintln!("[host-control] {error:#}");
                None
            }
        }
    } else {
        None
    };
    if live_services {
        match LiveEgress::start(data_root.clone(), subscriptions.clone()) {
            Ok(live) => wiring.live_egress = live,
            Err(error) => send.send_blocking(Event::Diagnostic(format!(
                "Start egress sampler: {error:#}"
            )))?,
        }
    }
    send.send_blocking(ready_event)?;
    // Replay any release state alongside Ready. The timer starts only after
    // Ready so every later push reaches the desktop in the same event stream.
    let update_state = wiring.update.state();
    if matches!(
        update_state.phase,
        update_download::UpdatePhase::Available { .. }
            | update_download::UpdatePhase::Downloading { .. }
            | update_download::UpdatePhase::Downloaded { .. }
    ) {
        send.send_blocking(update_status_changed(update_state))?;
    }
    if let Some(live) = &mut wiring.live_update
        && let Err(error) = live.start_background(
            AUTO_UPDATE_INITIAL_DELAY,
            AUTO_UPDATE_INTERVAL,
            &wiring.update,
            &data_root,
            send,
        )
    {
        eprintln!("[update] Could not start background checks: {error:#}");
    }
    if let Some(request_id) = recovery_request.take() {
        recovery_result(
            send,
            DatabaseRecoveryResult {
                request_id,
                exported_path: None,
                error: None,
            },
        )?;
    }
    for session_id in &startup_deferred {
        send.send_blocking(Event::Recovery {
            session_id: session_id.clone(),
            state: RecoveryState::Deferred,
            history_gap: None,
        })?;
    }
    let clean_exit = 'running: loop {
        let now = Instant::now();
        if now >= next_active_check {
            if let Some(workspace_id) = &active_workspace {
                checks.request(owner, workspace_id)?;
            }
            next_active_check = now + active_path_interval(active_path_invalid);
        }
        if now >= next_workspace_poll {
            for workspace_id in owner.workspace_path_poll_targets()? {
                if let Err(error) = checks.request(owner, &workspace_id) {
                    eprintln!("[workspace-path:{workspace_id}] {error:#}");
                }
            }
            next_workspace_poll = now + WORKSPACE_POLL_INTERVAL;
        }
        let completed_checks = checks.poll(owner);
        let path_checked = !completed_checks.is_empty();
        let mut paths_changed = false;
        for completion in completed_checks {
            let state = match completion {
                Ok(state) => state,
                Err(error) => {
                    send.send_blocking(Event::Diagnostic(format!("{error:#}")))?;
                    continue;
                }
            };
            if projected_paths.get(&state.workspace_id) != Some(&state) {
                projected_paths.insert(state.workspace_id.clone(), state.clone());
                paths_changed = true;
            }
            let invalid = state.status == "invalid";
            if invalid {
                let before = pending_input.len();
                pending_input.retain(|input| input.workspace_id != state.workspace_id);
                if pending_input.len() != before {
                    send.send_blocking(Event::Diagnostic(WORKSPACE_PATH_INVALID.into()))?;
                }
            }
            let retries: Vec<_> = launch_retries
                .iter_mut()
                .filter(|(_, retry)| retry.workspace_id == state.workspace_id)
                .filter_map(|(session_id, retry)| {
                    retry.validated = !invalid;
                    invalid.then(|| session_id.clone())
                })
                .collect();
            for session_id in retries {
                let retry = launch_retries.remove(&session_id).expect("checked retry");
                startup_order.remove(&session_id);
                claude_launch_targets.remove(&session_id);
                failed_launches.insert(
                    session_id.clone(),
                    report_session_launch_failure(
                        owner,
                        send,
                        &session_id,
                        retry.recovering,
                        retry.fresh_codex,
                        workspace_path_error(&state),
                    )?,
                );
            }
            if active_workspace.as_ref() != Some(&state.workspace_id) {
                continue;
            }
            if invalid {
                let failed: Vec<_> = pending_launch
                    .iter()
                    .filter(|id| !recovering.contains_key(*id))
                    .cloned()
                    .collect();
                for id in failed {
                    pending_launch.remove(&id);
                    startup_order.remove(&id);
                    claude_launch_targets.remove(&id);
                    let rebuilding = owner.has_shell_run(&id)?;
                    let message = match owner.session(&id)? {
                        Some(session) if session.kind == "claude-code" => {
                            validate_cwd(Path::new(&session.cwd)).err().map_or_else(
                                || workspace_path_error(&state),
                                |error| format!("{error:#}"),
                            )
                        }
                        _ => workspace_path_error(&state),
                    };
                    let failure = report_session_launch_failure(
                        owner, send, &id, rebuilding, false, message,
                    )?;
                    failed_launches.insert(id, failure);
                }
            } else {
                if active_path_invalid && let Some(task_id) = &active_task {
                    for scene in owner.scenes(task_id)? {
                        let graph = owner.graph(&scene.id, None)?;
                        deferred_recovery.extend(
                            shell_ids(&graph)
                                .filter(|id| {
                                    sessions.contains(*id) && !shell_promotions.contains_key(*id)
                                })
                                .map(str::to_owned),
                        );
                    }
                }
                // The reference increments the background pane's revision, then
                // replaces its worker only when the pane attaches in the foreground.
                let running: Vec<_> = foreground_sessions
                    .iter()
                    .filter(|id| deferred_recovery.remove(*id))
                    .cloned()
                    .collect();
                owner.retire_sessions(&running);
                operations.retain(|(id, _, _)| !running.contains(id));
                for id in running {
                    shell_submissions.remove(&id);
                    sessions.remove(&id);
                    dirty.remove(&id);
                    sequence.remove(&id);
                    scroll_requests.remove(&id);
                    views.remove(&id);
                    frame_delivery.remove(&id);
                    recovering.insert(id, state.workspace_id.clone());
                }
            }
            if active_path_invalid != invalid {
                active_path_invalid = invalid;
                next_active_check = Instant::now() + active_path_interval(invalid);
            }
            launch_validated = !invalid;
        }
        if paths_changed {
            send.send_blocking(Event::WorkspacePaths(
                projected_paths.values().cloned().collect(),
            ))?;
        }

        let changes: Vec<_> = environment_changes.keys().cloned().collect();
        for session_id in changes {
            let change = environment_changes.get_mut(&session_id).unwrap();
            match change.advance(owner, window_id) {
                Ok(EnvironmentProgress::Pending) => {}
                Ok(EnvironmentProgress::Stopping) => {
                    send.send_blocking(Event::Recovery {
                        session_id: session_id.clone(),
                        state: RecoveryState::Restoring,
                        history_gap: None,
                    })?;
                    sessions.remove(&session_id);
                    dirty.remove(&session_id);
                    sequence.remove(&session_id);
                    views.remove(&session_id);
                    frame_delivery.remove(&session_id);
                    scroll_requests.remove(&session_id);
                    pending_input.retain(|input| input.session_id != session_id);
                    operations.retain(|(id, _, _)| id != &session_id);
                    searches.retain(|(id, _, _)| id != &session_id);
                    copies.retain(|(_, id, _, _)| id != &session_id);
                    failed_launches.remove(&session_id);
                    startup_deferred.remove(&session_id);
                    deferred_recovery.remove(&session_id);
                    graph_dirty = true;
                }
                Ok(EnvironmentProgress::Reply(result)) => {
                    send.send_blocking(change.request.reply(result))?;
                    environment_changes.remove(&session_id);
                    graph_dirty = true;
                }
                Err(error) => {
                    let stopped = matches!(change.phase, EnvironmentPhase::Stopping { .. });
                    let reason = change.rollback(owner, false, &error)?;
                    if stopped && change.operation.previous_state == "ready" {
                        change.phase = EnvironmentPhase::Launching {
                            failure: Some(reason),
                        };
                    } else {
                        send.send_blocking(
                            change
                                .request
                                .reply(EnvironmentChangeResult::rejected(reason)),
                        )?;
                        environment_changes.remove(&session_id);
                    }
                    graph_dirty = true;
                }
            }
        }

        let mut launch_candidates = HashSet::new();
        if launch_validated {
            launch_candidates.extend(
                pending_launch
                    .iter()
                    .filter(|id| !recovering.contains_key(*id))
                    .cloned(),
            );
        }
        for (session_id, workspace_id) in &recovering {
            if !owner.has_shell_worker(session_id)
                && owner
                    .workspace_path_state(workspace_id)?
                    .is_some_and(|state| state.status == "valid")
            {
                launch_candidates.insert(session_id.clone());
            }
        }
        launch_candidates.extend(
            launch_retries
                .iter()
                .filter(|(id, retry)| retry.validated && !owner.shell_worker_is_retiring(id))
                .map(|(id, _)| id.clone()),
        );
        launch_candidates.retain(|id| !environment_changes.contains_key(id));
        launch_candidates.extend(environment_changes.iter().filter_map(|(id, change)| {
            (matches!(change.phase, EnvironmentPhase::Launching { .. })
                && !owner.shell_worker_is_retiring(id))
            .then(|| id.clone())
        }));
        owner.recover_interrupted_switches(
            &data_root,
            launch_candidates.iter().map(String::as_str),
        )?;
        launch_candidates.retain(|id| {
            !failed_launches.contains_key(id)
                || launch_retries.contains_key(id)
                || environment_changes.contains_key(id)
        });
        // New provider launches cannot race the cohort inspected by a
        // global change. A plain shell can still open immediately.
        for id in launch_candidates.clone() {
            if owner.agent_view_busy() && owner.session(&id)?.is_some_and(|s| s.kind != "shell") {
                launch_candidates.remove(&id);
                continue;
            }
            if let Err(error) = owner.align_agent_launch(&data_root, &id) {
                launch_candidates.remove(&id);
                launch_retries.remove(&id);
                failed_launches.insert(
                    id.clone(),
                    report_launch_failure(send, &id, true, error.to_string())?,
                );
            }
        }
        launch_candidates.retain(|id| !owner.suppress_terminal_launch(&data_root, id));
        launch_preparations.retain(|id, _| launch_candidates.contains(id));
        pending_background_stops.retain(|id, _| launch_candidates.contains(id));
        skip_claude_continuation.retain(|id| launch_candidates.contains(id));
        antigravity_stagger.retain_active(|id| {
            owner.environment_worker_active(id) || launch_preparations.contains_key(id)
        });
        let mut preparing_antigravity = false;
        for id in launch_preparations.keys() {
            if owner
                .session(id)?
                .is_some_and(|session| session.kind == "antigravity")
            {
                preparing_antigravity = true;
                break;
            }
        }
        let focused_antigravity = match focused_session.as_ref() {
            Some(id)
                if launch_candidates.contains(id)
                    && owner
                        .session(id)?
                        .is_some_and(|session| session.kind == "antigravity") =>
            {
                Some(id)
            }
            _ => None,
        };
        let mut launch_candidates: Vec<_> = launch_candidates.into_iter().collect();
        launch_candidates.sort_unstable_by(|left, right| {
            foreground_sessions
                .contains(right)
                .cmp(&foreground_sessions.contains(left))
                .then_with(|| {
                    (Some(right) == focused_antigravity).cmp(&(Some(left) == focused_antigravity))
                })
                .then_with(|| {
                    startup_order
                        .get(left)
                        .unwrap_or(&usize::MAX)
                        .cmp(startup_order.get(right).unwrap_or(&usize::MAX))
                })
                .then_with(|| left.cmp(right))
        });
        // A fork can wait for the user's first prompt. Only actual restores
        // consume a recovery slot during identity confirmation.
        let restoring = provider_starting
            .values()
            .filter(|&&restoring| restoring)
            .count();
        let mut available_slots = 4usize.saturating_sub(restoring);
        let mut eligible = HashSet::new();
        let mut completed_launches = Vec::new();
        let mut prepared_memories = HashMap::new();
        for session_id in launch_candidates {
            let needs_preparation = !launch_preparations.contains_key(&session_id)
                && !pending_background_stops.contains_key(&session_id);
            let prepares_antigravity = needs_preparation
                && owner
                    .session(&session_id)?
                    .is_some_and(|session| session.kind == "antigravity");
            if prepares_antigravity
                && (preparing_antigravity
                    || !antigravity_stagger.is_ready(&session_id, Instant::now()))
            {
                continue;
            }
            let fresh_codex = launch_retries
                .get(&session_id)
                .is_some_and(|retry| retry.fresh_codex);
            if owner
                .claude_binding(&session_id)?
                .is_some_and(|binding| binding.resumable)
                || (!fresh_codex
                    && owner
                        .codex_binding(&session_id)?
                        .is_some_and(|binding| binding.resumable))
            {
                if available_slots == 0 {
                    continue;
                }
                available_slots -= 1;
            }
            eligible.insert(session_id.clone());
            if needs_preparation {
                if let Some(rebuild) = launch_retries
                    .get_mut(&session_id)
                    .and_then(|retry| retry.claude_rebuild.take())
                {
                    completed_launches.push((
                        session_id,
                        Ok(PreparedLaunch::ClaudeCode {
                            launch: rebuild.plan,
                            fork_source: None,
                            rebuild: Some((rebuild.parent, rebuild.child)),
                            continuation: None,
                            catalog_revision: None,
                        }),
                        None,
                    ));
                    continue;
                }
                if let Err(error) = owner.prepare_control_fork_worktree(&session_id) {
                    completed_launches.push((session_id, Err(error), None));
                    continue;
                }
                match prepare_launch(
                    owner,
                    &options,
                    &session_id,
                    if environment_changes.contains_key(&session_id) {
                        LaunchIntent::Environment
                    } else if fresh_codex {
                        LaunchIntent::FreshCodex
                    } else if let Some(revision) = catalog_loads
                        .get(&session_id)
                        .filter(|load| load.provider == "claude-code")
                        .and_then(|load| load.spawn_revision)
                    {
                        LaunchIntent::CatalogLoad { revision }
                    } else {
                        LaunchIntent::Start {
                            allow_continuation: !catalog_card_busy(&catalog_loads, &session_id)
                                && !skip_claude_continuation.contains(&session_id),
                        }
                    },
                    &role_requests,
                ) {
                    Ok(result) => {
                        let memory = if fresh_codex
                            || environment_changes.contains_key(&session_id)
                            || catalog_loads.contains_key(&session_id)
                            || recovering.contains_key(&session_id)
                        {
                            None
                        } else {
                            crate::project_memory::Preparation::start(owner, &options, &session_id)
                        };
                        launch_preparations.insert(
                            session_id,
                            PendingAgentLaunch {
                                result,
                                memory,
                                ready: None,
                            },
                        );
                        preparing_antigravity |= prepares_antigravity;
                    }
                    Err(error) => completed_launches.push((session_id, Err(error), None)),
                }
            }
        }
        launch_preparations.retain(|id, _| eligible.contains(id));
        launch_preparations.retain(|id, pending| {
            let Some(launch) = pending.poll() else {
                return true;
            };
            if let Some(grant) = pending.ready.take() {
                prepared_memories.insert(id.clone(), grant);
            }
            completed_launches.push((id.clone(), launch, None));
            false
        });
        for id in &eligible {
            if pending_background_stops
                .get(id)
                .is_some_and(|pending| pending.stop.is_finished())
            {
                let pending = pending_background_stops
                    .remove(id)
                    .expect("finished background stop");
                completed_launches.push((id.clone(), Ok(pending.launch), Some(pending.approval)));
            }
        }
        let mut started_shell = false;
        for (session_id, launch, approval) in completed_launches {
            let launch = launch.and_then(|prepared| {
                if let Some((_, role, target)) = quota_retry_results.get(&session_id) {
                    let matches = match &prepared {
                        PreparedLaunch::ClaudeCode { launch, .. } => launch
                            .launch
                            .gateway
                            .as_ref()
                            .and_then(|g| g.role_assignments().get(role))
                            .is_some_and(|assignment| {
                                target["providerId"] == assignment.provider_id
                                    && target["model"] == assignment.model
                                    && assignment.effort.as_deref() == target["effort"].as_str()
                            }),
                        _ => false,
                    };
                    ensure!(matches, "档位设置已变化，请重新选择账号");
                }
                Ok(prepared)
            });
            if let Some(approval) = &approval
                && !approval.is_current(owner, &session_id, &catalog_loads, &environment_changes)?
            {
                // Leave the launch queued so preparation can use the current card state.
                continue;
            }
            let after_background_stop = approval.is_some();
            let mut continued_binding = None;
            if !after_background_stop
                && let Ok(PreparedLaunch::ClaudeCode {
                    continuation: Some(plan),
                    ..
                }) = &launch
            {
                let advance = (|| {
                    ensure!(
                        !catalog_card_busy(&catalog_loads, &session_id)
                            && !environment_changes.contains_key(&session_id)
                            && !catalog_loads.values().any(|load| {
                                load.provider_session_id == plan.target_provider_session_id
                            }),
                        "Claude continuation conflicts with a pending launch change"
                    );
                    ensure!(
                        owner.claude_binding(&session_id)?.is_some_and(|binding| {
                            binding.id == plan.source_binding_id
                                && binding.provider_session_id == plan.source_provider_session_id
                                && binding.resumable
                                && binding.metadata.get("catalogRollback").is_none()
                        }),
                        "Claude continuation source binding changed during preparation"
                    );
                    owner.advance_claude_continuation_binding(
                        &session_id,
                        &plan.source_binding_id,
                        &plan.source_provider_session_id,
                        &plan.target_provider_session_id,
                    )
                })();
                match advance {
                    Ok(binding) => continued_binding = Some(binding),
                    Err(_) => {
                        // Keep the launch request queued and prepare it again from
                        // the current binding. This argv can only resume the target.
                        skip_claude_continuation.insert(session_id);
                        continue;
                    }
                }
            }
            if !after_background_stop
                && let Ok(PreparedLaunch::ClaudeCode {
                    launch: plan,
                    fork_source: None,
                    rebuild: None,
                    catalog_revision,
                    ..
                }) = &launch
                && let Some(target) = claude_background::resume_target(&plan.launch.launch)
                && let Some(binding) = owner.claude_binding(&session_id)?
                && environment_changes
                    .get(&session_id)
                    .is_none_or(|change| !change.claude_background_stop_attempted)
            {
                let approval = ClaudeResumeApproval {
                    binding_id: binding.id.clone(),
                    binding_revision: binding.metadata["spawnRevision"].as_i64(),
                    target: target.to_owned(),
                    cwd: plan.launch.launch.cwd.clone(),
                    catalog_revision: *catalog_revision,
                    environment_operation: environment_changes
                        .get(&session_id)
                        .map(|change| change.operation.operation_id.clone()),
                };
                if approval.is_current(owner, &session_id, &catalog_loads, &environment_changes)?
                    && let Some(job) =
                        claude_background::job_for_resume(&plan.launch.launch, target)
                    && (approval.catalog_revision.is_some()
                        || approval.environment_operation.is_some()
                        || !owner.claude_restore_will_rebuild(
                            &session_id,
                            &binding,
                            &plan.launch.launch,
                        )?)
                    && let Ok(stop) = BackgroundStop::start(&plan.launch.launch, &job)
                {
                    if let Some(change) = environment_changes.get_mut(&session_id) {
                        change.claude_background_stop_attempted = true;
                    }
                    pending_background_stops.insert(
                        session_id,
                        PendingClaudeBackgroundStop {
                            stop,
                            approval,
                            launch: launch.expect("approved Claude resume"),
                        },
                    );
                    continue;
                }
            }
            skip_claude_continuation.remove(&session_id);
            pending_launch.remove(&session_id);
            startup_deferred.remove(&session_id);
            let automatic_startup = startup_order.remove(&session_id).is_some();
            let rebuilding = recovering.remove(&session_id).is_some();
            let retry = launch_retries.remove(&session_id);
            let activity = retry.as_ref().map_or(
                if automatic_startup {
                    LaunchActivity::Preserve
                } else {
                    LaunchActivity::Record
                },
                |retry| retry.activity,
            );
            let fresh_codex = retry.as_ref().is_some_and(|retry| retry.fresh_codex);
            let rebuilding = match retry {
                Some(retry) => retry.recovering,
                None => rebuilding || owner.has_shell_run(&session_id)?,
            };
            let binding = match continued_binding {
                Some(binding) => Some(binding),
                None => owner.claude_binding(&session_id)?,
            };
            let resume = binding.as_ref().filter(|binding| binding.resumable);
            let mut waits_for_identity = resume.is_some();
            let mut uses_recovery_slot = resume.is_some();
            owner.memory_hint = None;
            owner.prepared_memory = prepared_memories
                .remove(&session_id)
                .filter(|_| !rebuilding && !automatic_startup);
            let result = launch.and_then(|launch| match launch {
                PreparedLaunch::Shell(directory) => launch_shell(
                    owner,
                    &options,
                    &session_id,
                    directory,
                    &terminal_layouts,
                    activity,
                ),
                PreparedLaunch::ClaudeCode {
                    launch,
                    fork_source,
                    rebuild,
                    continuation,
                    catalog_revision,
                } => {
                    claude_launch_targets
                        .insert(session_id.clone(), claude_target_metadata(&launch.launch));
                    let terminal = terminal_layouts
                        .get(&session_id)
                        .copied()
                        .unwrap_or_else(default_terminal_options);
                    if let Some(source_id) = fork_source {
                        waits_for_identity = true;
                        return owner.launch_claude_fork(
                            session_id.clone(),
                            terminal,
                            launch,
                            source_id,
                            activity,
                        );
                    }
                    if let Some(revision) = catalog_revision {
                        let binding = resume
                            .filter(|binding| {
                                binding.metadata["spawnRevision"] == revision
                                    && catalog_loads.get(&session_id).is_some_and(|load| {
                                        load.provider == "claude-code"
                                            && load.spawn_revision == Some(revision)
                                            && load.provider_session_id
                                                == binding.provider_session_id
                                    })
                            })
                            .context("Claude launch no longer owns its catalog load")?;
                        return owner.launch_claude_catalog(&session_id, terminal, launch, binding);
                    }
                    if let Some(binding) = resume.filter(|_| {
                        !environment_changes.contains_key(&session_id)
                            && !catalog_loads.contains_key(&session_id)
                    }) {
                        return owner.launch_claude_restore(
                            session_id.clone(),
                            terminal,
                            launch,
                            binding,
                            rebuild,
                            continuation.map(|plan| plan.target_transcript_path),
                            activity,
                        );
                    }
                    ensure!(
                        rebuild.is_none(),
                        "Fork rebuild lost its bound restore target"
                    );
                    owner.launch_claude(
                        session_id.clone(),
                        terminal,
                        launch,
                        binding.as_ref(),
                        activity,
                    )
                }
                PreparedLaunch::Antigravity(launch, permission) => {
                    waits_for_identity = launch.mode.conversation_id().is_some();
                    // Antigravity can stay at its authentication screen
                    // until the user acts. Keep other providers' restores moving.
                    uses_recovery_slot = false;
                    let terminal = terminal_layouts
                        .get(&session_id)
                        .copied()
                        .unwrap_or_else(default_terminal_options);
                    owner.launch_antigravity(
                        &session_id,
                        terminal,
                        &data_root,
                        launch,
                        permission,
                        false,
                        activity,
                    )?;
                    antigravity_stagger.record_launch(session_id.clone(), Instant::now());
                    Ok(())
                }
                PreparedLaunch::Dsh(launch) => {
                    waits_for_identity = launch.plan.mode.expected_session_id().is_some();
                    uses_recovery_slot = waits_for_identity;
                    let terminal = terminal_layouts
                        .get(&session_id)
                        .copied()
                        .unwrap_or_else(default_terminal_options);
                    owner
                        .launch_dsh(&session_id, terminal, &data_root, launch, false, activity)
                        .map(|_| ())
                }
                PreparedLaunch::CodexFork => {
                    waits_for_identity = true;
                    let terminal = terminal_layouts
                        .get(&session_id)
                        .copied()
                        .unwrap_or_else(default_terminal_options);
                    owner.launch_codex_fork(&session_id, terminal, &data_root, activity)
                }
                PreparedLaunch::Codex(launch, resume) => {
                    waits_for_identity = resume.is_some();
                    uses_recovery_slot = waits_for_identity;
                    let terminal = terminal_layouts
                        .get(&session_id)
                        .copied()
                        .unwrap_or_else(default_terminal_options);
                    owner
                        .launch_codex(&session_id, terminal, launch, resume, false, activity)
                        .map(|_| ())
                }
            });
            owner.prepared_memory = None;
            match result {
                Ok(()) => {
                    if let Some((opening, catalog)) = owner.memory_hint.take()
                        && let Ok(Some(workspace)) = owner.session_workspace(&session_id)
                    {
                        send.send_blocking(Event::Graph(serde_json::json!({"type":"projectMemoryReady","workspace":workspace,"opening":opening,"catalog":catalog})))?;
                    }
                    if let Some(change) = environment_changes.get_mut(&session_id) {
                        let EnvironmentPhase::Launching { failure } = &mut change.phase else {
                            unreachable!("queued environment launch")
                        };
                        change.phase = EnvironmentPhase::Confirming {
                            failure: failure.take(),
                            started_at: Instant::now(),
                        };
                        waits_for_identity = true;
                    }
                    failed_launches.remove(&session_id);
                    if waits_for_identity {
                        provider_starting.insert(session_id.clone(), uses_recovery_slot);
                    } else {
                        send.send_blocking(Event::Recovery {
                            session_id: session_id.clone(),
                            state: RecoveryState::Ready,
                            history_gap: owner.recovery_history_gap(&session_id),
                        })?;
                    }
                    dirty.insert(session_id.clone());
                    sessions.insert(session_id);
                    graph_dirty = true;
                    started_shell = true;
                }
                Err(error) => {
                    if let Some(change) = environment_changes.get_mut(&session_id) {
                        if let EnvironmentPhase::Launching {
                            failure: Some(reason),
                        } = &change.phase
                        {
                            send.send_blocking(
                                change
                                    .request
                                    .reply(EnvironmentChangeResult::rejected(reason.clone())),
                            )?;
                            environment_changes.remove(&session_id);
                        } else {
                            let reason = change.rollback(owner, true, &error)?;
                            graph_dirty = true;
                            if change.operation.previous_state == "ready" {
                                change.phase = EnvironmentPhase::Launching {
                                    failure: Some(reason),
                                };
                                continue;
                            }
                            send.send_blocking(
                                change
                                    .request
                                    .reply(EnvironmentChangeResult::rejected(reason)),
                            )?;
                            environment_changes.remove(&session_id);
                            continue;
                        }
                    }
                    claude_launch_targets.remove(&session_id);
                    pending_input.retain(|input| input.session_id != session_id);
                    let recovering = rebuilding && error.downcast_ref::<HookSetup>().is_none();
                    let failure = report_session_launch_issue(
                        owner,
                        send,
                        &session_id,
                        recovering,
                        fresh_codex,
                        if fresh_codex {
                            codex_launch::failure_message(&error)
                        } else {
                            fork_launch_error(&error)
                        },
                        error
                            .downcast_ref::<crate::subscription_service::LaunchMessage>()
                            .and_then(|message| message.1.clone()),
                    )?;
                    failed_launches.insert(session_id, failure);
                }
            }
        }
        // Only the submitted Shell's later input waits for its worker.
        let mut resolved_submissions = Vec::new();
        for (session_id, pending) in &shell_submissions {
            match pending.decision.try_recv() {
                Ok(decision) => {
                    if let Some(ShellSubmission {
                        launch,
                        standalone,
                        before,
                        cleared,
                    }) = decision
                    {
                        shell_promotions.insert(
                            session_id.clone(),
                            ShellPromotion {
                                memory_hint: None,
                                launch,
                                standalone,
                                phase: ShellPromotionPhase::Clearing {
                                    result: cleared,
                                    before,
                                },
                                promoted: false,
                                inputs: VecDeque::new(),
                            },
                        );
                        if pending.record_on_match
                            && record_terminal_interaction(
                                owner,
                                session_id,
                                "submit",
                                pending.defer_ordering,
                                send,
                            )?
                        {
                            tasks_dirty = true;
                            graph_dirty = true;
                        }
                    }
                    resolved_submissions.push(session_id.clone());
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    resolved_submissions.push(session_id.clone());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        retry_pending_input |= path_checked || started_shell || !resolved_submissions.is_empty();
        for id in resolved_submissions {
            if let Some(mut pending) = shell_submissions.remove(&id) {
                replay_shell_inputs.append(&mut pending.following);
            }
        }
        if !copies.iter().any(|(_, _, interrupt, _)| *interrupt)
            && std::mem::take(&mut retry_pending_input)
        {
            for _ in 0..pending_input.len() {
                let input = pending_input.pop_front().expect("queued terminal input");
                if !shell_submissions.contains_key(&input.session_id)
                    && (sessions.contains(&input.session_id)
                        || shell_promotions.contains_key(&input.session_id))
                    && !(foreground_sessions.contains(&input.session_id)
                        && deferred_recovery.contains(&input.session_id))
                    && owner
                        .workspace_path_state(&input.workspace_id)?
                        .is_some_and(|state| state.status == "valid")
                {
                    if send_input(
                        owner,
                        input,
                        &mut shell_promotions,
                        &mut shell_submissions,
                        &mut operations,
                        send,
                    )? {
                        tasks_dirty = true;
                        graph_dirty = true;
                    }
                } else {
                    pending_input.push_back(input);
                }
            }
        }
        if let Err(error) = wiring.poll_egress(owner) {
            send.send_blocking(Event::Diagnostic(format!("Egress recheck: {error:#}")))?;
        }
        let time_zone_changed = time_zone_changes.try_iter().last().is_some();
        if let Some(live) = &mut wiring.live_egress {
            if time_zone_changed {
                live.next_check = Instant::now();
            }
            let (replies, stopped) = match live.poll(owner, wiring.claude_accounts.as_ref()) {
                Ok(Some(result)) => (live.replies(result), false),
                Ok(None) => (Vec::new(), false),
                Err(error) => (live.replies(Err(error)), true),
            };
            if !replies.is_empty() {
                let graph = active_graph(owner, scene_id.as_deref(), window_id, &startup_deferred)?;
                for reply in replies {
                    send.send_blocking(with_graph_projection(reply, graph.clone()))?;
                }
            }
            if stopped {
                wiring.live_egress = None;
            }
        }
        if let Some(accounts) = &wiring.claude_accounts {
            for (request_id, state) in accounts.replies.try_iter() {
                let reply = wiring_result("claudeAccountsResult", request_id, Ok(json!(state)));
                let projection =
                    active_graph(owner, scene_id.as_deref(), window_id, &startup_deferred)?;
                send.send_blocking(with_graph_projection(reply, projection))?;
            }
        }
        if let Some(native) = &wiring.native_accounts {
            for reply_item in native.replies.try_iter() {
                let (kind, request_id, payload, switched_provider) = match reply_item {
                    crate::native_accounts::NativeAccountReply::Codex(request_id, state) => {
                        let switched = state
                            .switched
                            .then_some(crate::conversation::ProviderId::Codex);
                        ("codexAccountsResult", request_id, json!(state), switched)
                    }
                    crate::native_accounts::NativeAccountReply::Agy(request_id, state) => {
                        let switched = state
                            .switched
                            .then_some(crate::conversation::ProviderId::Antigravity);
                        ("agyAccountResult", request_id, json!(state), switched)
                    }
                };
                if let Some(provider) = switched_provider {
                    owner.schedule_native_account_reconnect(&data_root, provider);
                }
                let reply = wiring_result(kind, request_id, Ok(payload));
                let projection =
                    active_graph(owner, scene_id.as_deref(), window_id, &startup_deferred)?;
                send.send_blocking(with_graph_projection(reply, projection))?;
            }
        }
        let mut quota_replies = Vec::new();
        quota_reads.retain_mut(|(request, session, apply, receiver)| {
            let result = match receiver.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(_) => Err(anyhow!("账号列表读取失败，请重试")),
            };
            if let Some(command @ Command::CommitClaudeQuotaRecovery { .. }) = apply.take() {
                let Command::CommitClaudeQuotaRecovery { role, target, .. } = &command else {
                    unreachable!()
                };
                let valid = result.and_then(|result| {
                    ensure!(
                        result["applyAllowed"] == true
                            && result["role"] == *role
                            && result["options"]
                                .as_array()
                                .is_some_and(|rows| rows.iter().any(|row| row["available"]
                                    == true
                                    && ["providerId", "model", "effort"]
                                        .iter()
                                        .all(|k| row[*k] == target[*k]))),
                        "所选账号或模型已不可用，请重新选择"
                    );
                    Ok(Value::Null)
                });
                if valid.is_ok() {
                    replay_shell_inputs.push_back(command);
                } else {
                    quota_applies.remove(session);
                    quota_replies.push(("applyClaudeQuotaRecoveryResult", *request, valid));
                }
            } else {
                quota_replies.push(("claudeQuotaRecoveryResult", *request, result));
            }
            false
        });
        conversation_branches.poll(&mut replay_shell_inputs);
        let mut commands = (0..128).map(|_| {
            replay_shell_inputs
                .pop_front()
                .map_or_else(|| incoming.try_recv(), Ok)
        });
        let mut scroll_batch = VecDeque::new();
        loop {
            let command = match next_batched_command(
                &mut commands,
                &mut scroll_batch,
                &mut deferred_command,
                copies.iter().any(|(_, _, interrupt, _)| *interrupt),
            ) {
                Some(Ok(command)) => command,
                None | Some(Err(mpsc::TryRecvError::Empty)) => break,
                Some(Err(mpsc::TryRecvError::Disconnected)) => break 'running false,
            };
            if !StoragePhase::Writable.accepts(&command) {
                send.send_blocking(storage_command_rejected(
                    command,
                    "RECOVERY_NOT_PENDING",
                    DATABASE_RECOVERY_NOT_PENDING,
                ))?;
                continue;
            }
            let command = match command {
                Command::GetClaudeAccounts { request_id } => {
                    wiring.send_claude_account(
                        request_id,
                        crate::claude_accounts::ClaudeAccountCommand::List,
                        send,
                        || active_graph(owner, scene_id.as_deref(), window_id, &startup_deferred),
                    )?;
                    continue;
                }
                Command::ClaudeAccountCommand { request_id, action } => {
                    wiring.send_claude_account(request_id, action, send, || {
                        active_graph(owner, scene_id.as_deref(), window_id, &startup_deferred)
                    })?;
                    continue;
                }
                Command::GetCodexAccounts { request_id } => {
                    let ok = wiring.native_accounts.as_ref().is_some_and(|w| {
                        w.send_codex(
                            request_id,
                            crate::native_accounts::CodexAccountCommand::List,
                        )
                    });
                    if !ok {
                        let reply = wiring_result(
                            "codexAccountsResult",
                            request_id,
                            Err(anyhow!("Codex account service is unavailable")),
                        );
                        let projection = active_graph(
                            owner,
                            scene_id.as_deref(),
                            window_id,
                            &startup_deferred,
                        )?;
                        send.send_blocking(with_graph_projection(reply, projection))?;
                    }
                    continue;
                }
                Command::CodexAccountCommand { request_id, action } => {
                    let ok = wiring
                        .native_accounts
                        .as_ref()
                        .is_some_and(|w| w.send_codex(request_id, action));
                    if !ok {
                        let reply = wiring_result(
                            "codexAccountsResult",
                            request_id,
                            Err(anyhow!("Codex account service is unavailable")),
                        );
                        let projection = active_graph(
                            owner,
                            scene_id.as_deref(),
                            window_id,
                            &startup_deferred,
                        )?;
                        send.send_blocking(with_graph_projection(reply, projection))?;
                    }
                    continue;
                }
                Command::GetAgyAccount { request_id } => {
                    let ok = wiring.native_accounts.as_ref().is_some_and(|w| {
                        w.send_agy(
                            request_id,
                            crate::native_accounts::AgyAccountCommand::Status,
                        )
                    });
                    if !ok {
                        let reply = wiring_result(
                            "agyAccountResult",
                            request_id,
                            Err(anyhow!("Antigravity account service is unavailable")),
                        );
                        let projection = active_graph(
                            owner,
                            scene_id.as_deref(),
                            window_id,
                            &startup_deferred,
                        )?;
                        send.send_blocking(with_graph_projection(reply, projection))?;
                    }
                    continue;
                }
                Command::AgyAccountCommand { request_id, action } => {
                    let ok = wiring
                        .native_accounts
                        .as_ref()
                        .is_some_and(|w| w.send_agy(request_id, action));
                    if !ok {
                        let reply = wiring_result(
                            "agyAccountResult",
                            request_id,
                            Err(anyhow!("Antigravity account service is unavailable")),
                        );
                        let projection = active_graph(
                            owner,
                            scene_id.as_deref(),
                            window_id,
                            &startup_deferred,
                        )?;
                        send.send_blocking(with_graph_projection(reply, projection))?;
                    }
                    continue;
                }
                command => command,
            };
            if wiring
                .live_egress
                .as_mut()
                .is_some_and(|live| live.handle(&command))
            {
                continue;
            }
            if matches!(command, Command::GitPush { .. }) {
                let send = send.clone();
                let data_root = data_root.clone();
                thread::spawn(move || {
                    if let Some(reply) = run_git_command(&command, &data_root) {
                        let _ = send.send_blocking(reply);
                    }
                });
                continue;
            }
            if wiring.dispatch_live_update(&command, &data_root, send) {
                continue;
            }
            if let Some(request) = HandoffSubmission::from_command(&command, &data_root) {
                if rescues.contains_key(&request.request_id) {
                    continue;
                }
                let request_id = request.request_id;
                match start_handoff_submission(
                    owner,
                    &request,
                    generation,
                    window_id,
                    scene_id.as_deref(),
                ) {
                    Ok(RescueStart::Pending(pending)) => {
                        if pending.prompt.needs_launch() {
                            let mut result =
                                rescue_card_result(&pending.created, &pending.prompt.session);
                            if let Some(operation_id) = &pending.operation_id {
                                result["operationId"] = json!(operation_id);
                                result["phase"] = json!(HandoffPhase::CardCreated);
                            }
                            if pending.native_resume {
                                result["nativeResume"] = json!(true);
                            }
                            send.send_blocking(wiring_result(
                                "rescueSessionCreated",
                                request_id,
                                Ok(result),
                            ))?;
                            let workspace_id = pending.created["workspace"]["id"]
                                .as_str()
                                .context("Rescue card has no workspace")?
                                .to_owned();
                            if let Err(error) = checks.request(owner, &workspace_id) {
                                let message = format!("Rescue workspace validation: {error:#}");
                                if pending.native_resume {
                                    let failure = report_session_launch_failure(
                                        owner, send, &pending.prompt.session, false, false, message,
                                    )?;
                                    failed_launches.insert(pending.prompt.session.clone(), failure);
                                } else {
                                    send.send_blocking(Event::Diagnostic(message))?;
                                }
                            } else if !pending.native_resume
                                || owner.can_launch_provider(&pending.prompt.session)
                            {
                                failed_launches.remove(&pending.prompt.session);
                                launch_retries.entry(pending.prompt.session.clone())
                                    .or_insert(LaunchRetry {
                                        activity: LaunchActivity::Record,
                                        workspace_id,
                                        recovering: false,
                                        validated: false,
                                        fresh_codex: false,
                                        claude_rebuild: None,
                                    });
                            }
                            graph_dirty = true;
                        }
                        rescues.insert(request_id, pending);
                    }
                    result => {
                        let result = result.map(|result| match result {
                            RescueStart::Reply(reply) => reply,
                            RescueStart::Pending(_) => unreachable!("pending rescue started above"),
                        });
                        let reply =
                            wiring_result("rescueSessionWithHandoffResult", request_id, result);
                        let projection =
                            active_graph(owner, scene_id.as_deref(), window_id, &startup_deferred)?;
                        send.send_blocking(with_graph_projection(reply, projection))?;
                    }
                }
                continue;
            }
            let preview = match &command {
                Command::GetSessionHandoffBrief {
                    request_id,
                    session_id,
                    target_kind,
                    supplement,
                } => Some((
                    *request_id,
                    session_id,
                    target_kind,
                    supplement,
                    HandoffContentMode::Brief,
                )),
                Command::GetSessionHandoffPreview {
                    request_id,
                    session_id,
                    target_kind,
                    supplement,
                    content_mode,
                } => Some((
                    *request_id,
                    session_id,
                    target_kind,
                    supplement,
                    *content_mode,
                )),
                _ => None,
            };
            if let Some((request_id, session_id, target_kind, supplement, content_mode)) = preview {
                if latest_handoff_requests
                    .get(session_id)
                    .is_some_and(|latest| *latest > request_id)
                {
                    continue;
                }
                latest_handoff_requests.insert(session_id.clone(), request_id);
                let key = HandoffPreviewKey::new(
                    session_id,
                    target_kind.as_deref(),
                    supplement.as_deref(),
                    content_mode,
                    &data_root,
                );
                let result = if !owner.handoff_in_main_window(session_id)? {
                    Err(anyhow!("Handoff is available in the main window"))
                } else if let Some(brief) = owner.handoff_previews.by_key(&key, Instant::now()) {
                    Ok(handoff_brief_value(session_id, &brief))
                } else if let Some(snapshot) = owner.prepare_session_handoff(key.clone()) {
                    let complete = handoff_previews_send.clone();
                    thread::spawn(move || {
                        let _ =
                            complete.send((request_id, key, build_handoff_from_snapshot(snapshot)));
                    });
                    continue;
                } else {
                    Ok(Value::Null)
                };
                send.send_blocking(wiring_result(
                    "sessionHandoffBriefResult",
                    request_id,
                    result,
                ))?;
                continue;
            }
            if let Some(reply) = wiring.handle(&command, &data_root, Some(owner)) {
                if matches!(command, Command::GetHandoffCapabilities { .. }) {
                    // Graph projection can refresh Git status for the focused card.
                    send.send_blocking(reply)?;
                    continue;
                }
                let projection =
                    active_graph(owner, scene_id.as_deref(), window_id, &startup_deferred)?;
                send.send_blocking(with_graph_projection(reply, projection))?;
                continue;
            }
            if let Command::Input { session_id, .. } | Command::Resize { session_id, .. }
                | Command::Scroll { session_id, .. } | Command::ScrollTo { session_id, .. }
                | Command::CopySelection { session_id, .. } = &command
            {
                if let Some(picker) = pickers.get_mut(session_id) {
                    picker.interrupt();
                    // The UI normally locks input. Do not deliver already queued
                    // keystrokes to a hidden menu (especially Enter or a paste).
                    if matches!(command, Command::Input { .. } | Command::CopySelection { .. }) {
                        continue;
                    }
                }
                if let Some(switcher) = official_switchers.get_mut(session_id) {
                    switcher.interrupt();
                    if matches!(command, Command::Input { .. } | Command::CopySelection { .. }) {
                        continue;
                    }
                }
            }
            if let Command::Input { session_id, .. } | Command::CopySelection { session_id, .. } =
                &command
                && let Some(pending) = shell_submissions.get_mut(session_id)
            {
                pending.following.push_back(command);
                continue;
            }
            if matches!(
                &command,
                Command::CreateWorkspace { .. }
                    | Command::SelectWorkspace { .. }
                    | Command::RelinkWorkspace { .. }
                    | Command::SetWorkspacePinned { .. }
                    | Command::ReorderPinnedWorkspace { .. }
                    | Command::RemoveWorkspace { .. }
                    | Command::CreateTask { .. }
                    | Command::SelectTask { .. }
                    | Command::RenameTask { .. }
                    | Command::SetTaskPinned { .. }
                    | Command::ReorderPinnedTask { .. }
                    | Command::DeleteTask { .. }
                    | Command::CreateCanvas { .. }
                    | Command::CreateShellSibling { .. }
                    | Command::CreatePrimarySessionSibling { .. }
                    | Command::ReconfigureEmptyCard { .. }
                    | Command::StartFreshConversationInSameDir { .. }
                    | Command::CreateAgentSibling { .. }
                    | Command::ForkSession { .. }
                    | Command::RetryFork { .. }
                    | Command::SelectScene { .. }
                    | Command::RenameScene { .. }
                    | Command::ReorderScene { .. }
                    | Command::CloseScene { .. }
                    | Command::CloseSessionCard { .. }
                    | Command::RemoveSessionBranch { .. }
                    | Command::FocusSession { .. }
                    | Command::FocusSessionCard { .. }
            ) {
                // Each command mutates the authoritative domain before the view changes.
                // A failed launch leaves its real created structure available for recovery.
                let attempted_focus = match &command {
                    Command::FocusSession {
                        scene_id,
                        session_id,
                    } => Some((scene_id.clone(), session_id.clone())),
                    _ => None,
                };
                let card_focus_request = match &command {
                    Command::FocusSessionCard { request_id, .. } => Some(*request_id),
                    _ => None,
                };
                let rename = match &command {
                    Command::RenameTask { task_id, title } => {
                        Some((task_id.clone(), title.clone()))
                    }
                    _ => None,
                };
                let (fork_submission, fork_retry) = match &command {
                    Command::ForkSession {
                        submission_key,
                        placement,
                        ..
                    } => (Some((submission_key.clone(), *placement)), None),
                    Command::RetryFork { session_id } => (None, Some(session_id.clone())),
                    _ => (None, None),
                };
                let workspace_action = match &command {
                    Command::CreateWorkspace { .. } => Some(("create", None)),
                    Command::RelinkWorkspace { workspace_id, .. } => {
                        Some(("relink", Some(workspace_id.clone())))
                    }
                    Command::SetWorkspacePinned { workspace_id, .. } => {
                        Some(("pin", Some(workspace_id.clone())))
                    }
                    _ => None,
                };
                let check_target = matches!(
                    &command,
                    Command::CreateWorkspace { .. }
                        | Command::SelectWorkspace { .. }
                        | Command::RelinkWorkspace { .. }
                        | Command::CreateTask { .. }
                        | Command::SelectTask { .. }
                        | Command::CreateCanvas { .. }
                        | Command::CreateShellSibling { .. }
                        | Command::CreatePrimarySessionSibling { .. }
                        | Command::ReconfigureEmptyCard { .. }
                        | Command::StartFreshConversationInSameDir { .. }
                        | Command::CreateAgentSibling { .. }
                        | Command::RetryFork { .. }
                        | Command::SelectScene { .. }
                );
                let Some((command, checkout)) =
                    conversation_branches.dispatch(owner, command, &data_root)
                else {
                    continue;
                };
                let result = if let Command::CreateAgentSibling {
                    source_session_id,
                    text_history,
                    ..
                } = &command
                    && ConversationMode::agent_launch_mode(&data_root)
                        != ConversationMode::Conversation
                    && (text_history.is_some()
                        || owner.card_conversation_mode(&data_root, source_session_id)
                            != ConversationMode::Conversation)
                {
                    Err(anyhow!("当前界面设置已变化，请重新选择。"))
                } else {
                    checkout.and_then(|job|{
                        if job.is_some() && !matches!(&command, Command::CreateAgentSibling{scene_id:requested,..} if Some(requested)==scene_id.as_ref()){
                            anyhow::bail!("画布已切换，请在原卡重新确认。");
                        }
                        navigate(owner,window_id,command,job,&data_root)
                    })
                };
                match result {
                    Ok((hierarchy, disposed, action)) => {
                        let (card_action, fork_result) = match action {
                            Some(NavigationAction::Card(action)) => (Some(action), None),
                            Some(NavigationAction::Fork(mut result)) => {
                                if let Some((submission_key, _)) = &fork_submission {
                                    result["submissionKey"] = json!(submission_key);
                                }
                                if result["replayed"] == true {
                                    let mut graph = active_graph(
                                        owner,
                                        scene_id.as_deref(),
                                        window_id,
                                        &startup_deferred,
                                    )?;
                                    graph["forkSessionResult"] = result;
                                    send.send_blocking(Event::Graph(graph))?;
                                    continue;
                                }
                                (None, Some(result))
                            }
                            None => (None, None),
                        };
                        let wait_for_workers = card_action.is_some();
                        let defer_publication =
                            wait_for_workers || !navigation_publications.is_empty();
                        if !disposed.is_empty() {
                            for id in &disposed {
                                shell_submissions.remove(id);
                                shell_promotions.remove(id);
                                if let Some(load) = catalog_loads.remove(id) {
                                    if let Some(revision) = load.spawn_revision {
                                        owner.cancel_provider_catalog_load(
                                            id,
                                            load.provider,
                                            revision,
                                        )?;
                                    }
                                    let error =
                                        anyhow!("Card was closed while loading the conversation");
                                    if !load.antigravity_requests.is_empty() {
                                        let projection = active_graph(
                                            owner,
                                            scene_id.as_deref(),
                                            window_id,
                                            &startup_deferred,
                                        )?;
                                        for request_id in load.antigravity_requests {
                                            send.send_blocking(with_graph_projection(
                                                wiring_result(
                                                    "antigravitySessionLoadResult",
                                                    request_id,
                                                    Err(anyhow!("{error:#}")),
                                                ),
                                                projection.clone(),
                                            ))?;
                                        }
                                    }
                                    catalog_load_errors.push(catalog_load_error(
                                        id,
                                        &load.provider_session_id,
                                        &error,
                                    ));
                                }
                                if let Some(change) = permission_changes.remove(id) {
                                    if let Some(switch) = &change.switch {
                                        model_results.push(switch.result(id, "closed"));
                                    } else {
                                        permission_results.push(permission_result(
                                            id,
                                            &change.mode,
                                            Some(
                                                "Card was closed during permission respawn".into(),
                                            ),
                                        ));
                                        if let Err(error) = change.rollback_if_pending(owner, id) {
                                            send.send_blocking(Event::Diagnostic(format!(
                                                "{error:#}"
                                            )))?;
                                        }
                                    }
                                }
                                sessions.remove(id);
                                dirty.remove(id);
                                sequence.remove(id);
                                scroll_requests.remove(id);
                                views.remove(id);
                                frame_delivery.remove(id);
                                terminal_layouts.remove(id);
                                recovering.remove(id);
                                deferred_recovery.remove(id);
                                startup_deferred.remove(id);
                                failed_launches.remove(id);
                                launch_retries.remove(id);
                                launch_preparations.remove(id);
                                pending_background_stops.remove(id);
                                antigravity_stagger.remove(id);
                                claude_launch_targets.remove(id);
                            }
                            pending_input.retain(|input| !disposed.contains(&input.session_id));
                            operations.retain(|(id, _, _)| sessions.contains(id));
                            searches.retain(|(id, _, _)| !disposed.contains(id));
                            copies.retain(|(_, id, _, _)| !disposed.contains(id));
                            if !defer_publication {
                                send.send_blocking(Event::ScenesDisposed(disposed.clone()))?;
                            }
                        }
                        let next_scene = hierarchy.scene.as_ref().map(|scene| scene.id.clone());
                        let next_workspace = hierarchy
                            .workspace
                            .as_ref()
                            .map(|workspace| workspace.id.clone());
                        let workspace_changed = active_workspace != next_workspace;
                        let target_changed = scene_id != next_scene || workspace_changed;
                        if workspace_changed {
                            active_path_invalid =
                                workspace_is_invalid(&projected_paths, next_workspace.as_deref());
                        }
                        scene_id = next_scene;
                        active_task = hierarchy.task.as_ref().map(|task| task.id.clone());
                        active_workspace = next_workspace;
                        let mut graph =
                            active_graph(owner, scene_id.as_deref(), window_id, &startup_deferred)?;
                        let next_focus = graph["focusedSessionId"].as_str();
                        if !target_changed
                            && focused_session.as_deref() != next_focus
                            && let Some(pending) = focused_session
                                .as_ref()
                                .and_then(|id| shell_submissions.get_mut(id))
                        {
                            // The focus switch already flushed this card's deferred ordering.
                            pending.defer_ordering = false;
                        }
                        focused_session = next_focus.map(str::to_owned);
                        pending_launch = unstarted_sessions(owner, &graph, &sessions)?;
                        pending_launch.retain(|id| {
                            !startup_deferred.contains(id)
                                && !failed_launches.contains_key(id)
                                && !launch_retries.contains_key(id)
                                && !catalog_card_busy(&catalog_loads, id)
                                && !permission_changes.contains_key(id)
                                && !shell_promotions.contains_key(id)
                        });
                        foreground_sessions = launchable_ids(&graph).map(str::to_owned).collect();
                        if (target_changed || check_target || !pending_launch.is_empty())
                            && let Some(workspace_id) = &active_workspace
                        {
                            checks.request(owner, workspace_id)?;
                            launch_validated = false;
                            next_active_check =
                                Instant::now() + active_path_interval(active_path_invalid);
                        }
                        if let Some(result) = fork_result {
                            let child = result["sessionId"]
                                .as_str()
                                .context("Fork result has no session")?;
                            let workspace_id = active_workspace
                                .clone()
                                .context("Fork result has no workspace")?;
                            pending_launch.remove(child);
                            failed_launches.remove(child);
                            launch_retries.insert(
                                child.to_owned(),
                                LaunchRetry {
                                    activity: LaunchActivity::Record,
                                    workspace_id,
                                    recovering: false,
                                    validated: false,
                                    fresh_codex: false,
                                    claude_rebuild: None,
                                },
                            );
                            graph["forkSessionResult"] = result;
                        }
                        let scenes = hierarchy
                            .task
                            .as_ref()
                            .map(|task| owner.scenes(&task.id))
                            .transpose()?
                            .unwrap_or_default();
                        if !defer_publication {
                            last_sent_task_activity = send_sidebar(owner, window_id, send)?;
                        }
                        if let Some((action, workspace_id)) = workspace_action {
                            if action == "relink"
                                && let Some(workspace_id) = &workspace_id
                                && Some(workspace_id) != active_workspace.as_ref()
                            {
                                checks.request(owner, workspace_id)?;
                            }
                            let workspace_id = workspace_id.or_else(|| {
                                hierarchy
                                    .workspace
                                    .as_ref()
                                    .map(|workspace| workspace.id.clone())
                            });
                            send.send_blocking(Event::WorkspaceActionResult {
                                action: action.into(),
                                workspace_id,
                                error: None,
                            })?;
                        }
                        if let Some((task_id, title)) = rename {
                            send.send_blocking(Event::TaskRenameResult {
                                task_id,
                                title,
                                error: None,
                            })?;
                        }
                        if let Some(mut action) = card_action {
                            // The outer graph is already the affected canvas for foreground actions.
                            if action["sceneId"] == graph["sceneId"]
                                && let Some(action) = action.as_object_mut()
                            {
                                action.remove("graph");
                            }
                            graph["sessionCardAction"] = action;
                        }
                        if let Some(request_id) = card_focus_request {
                            graph["cardFocusRequestId"] = json!(request_id);
                        }
                        let event = Event::Navigation {
                            hierarchy,
                            scenes,
                            graph,
                            geometry: scene_id
                                .as_deref()
                                .map(|id| owner.geometry(id))
                                .transpose()?
                                .unwrap_or_default(),
                        };
                        if defer_publication {
                            navigation_publications.push_back((disposed, wait_for_workers, event));
                        } else {
                            send.send_blocking(event)?;
                        }
                        // Existing workers and terminal surfaces remain alive across tab changes.
                        dirty.extend(sessions.iter().cloned());
                    }
                    Err(error) => {
                        if fork_submission.is_some() || fork_retry.is_some() {
                            let mut graph = active_graph(
                                owner,
                                scene_id.as_deref(),
                                window_id,
                                &startup_deferred,
                            )?;
                            let mut result = json!({
                                "code": error.downcast_ref::<CanvasError>().map_or("FORK_CREATE_FAILED", |error| error.code),
                                "error": format!("{error:#}"),
                            });
                            if let Some(reason) = error
                                .downcast_ref::<CanvasError>()
                                .and_then(|error| error.fork_reason)
                            {
                                result["forkDisabledReason"] = json!(reason);
                            }
                            if let Some((submission_key, placement)) = fork_submission {
                                result["submissionKey"] = json!(submission_key);
                                if let Some(reason) = error
                                    .downcast_ref::<CanvasError>()
                                    .and_then(|error| error.fork_reason)
                                {
                                    let locale = current_interface_locale(read_locale_preference(
                                        &options.data_root,
                                    ));
                                    result["error"] = json!(
                                        reason.message(locale, placement == ForkPlacement::Sibling)
                                    );
                                }
                            }
                            if let Some(session_id) = fork_retry {
                                result["sessionId"] = json!(session_id);
                            }
                            graph["forkSessionResult"] = result;
                            send.send_blocking(Event::Graph(graph))?;
                        } else if let Some((action, workspace_id)) = workspace_action {
                            send.send_blocking(Event::WorkspaceActionResult {
                                action: action.into(),
                                workspace_id,
                                error: Some(format!("{error:#}")),
                            })?;
                        } else if let Some((task_id, title)) = rename {
                            send.send_blocking(Event::TaskRenameResult {
                                task_id,
                                title,
                                error: Some(format!("{error:#}")),
                            })?;
                        } else if let Some(request_id) = card_focus_request {
                            send.send_blocking(Event::CardFocusFailed {
                                request_id,
                                message: format!("{error:#}"),
                            })?;
                        } else {
                            send.send_blocking(Event::NavigationFailed {
                                message: format!("{error:#}"),
                                attempted_focus,
                            })?;
                        }
                    }
                }
                continue;
            }
            let (reply, result) = mpsc::channel();
            let (session_id, request, refresh) = match command {
                Command::SetTaskStatus {
                    request_id,
                    workspace_id,
                    task_id,
                    status,
                    before_task_id,
                } => {
                    let time = self::now();
                    let input = tasks::MoveTaskOnBoardInput {
                        workspace_id,
                        task_id,
                        status,
                        before_task_id,
                        now: time,
                    };
                    let result = owner.move_task_on_board(
                        &metadata(
                            "hierarchy.move-task-on-board",
                            &serde_json::to_value(&input)?,
                        ),
                        &input,
                        time,
                    );
                    let workspaces = owner.workspaces()?;
                    send.send_blocking(Event::Tasks(sidebar_tasks(
                        owner,
                        window_id,
                        &workspaces,
                    )?))?;
                    if result.is_ok() {
                        send.send_blocking(Event::Graph(active_graph(
                            owner,
                            scene_id.as_deref(),
                            window_id,
                            &startup_deferred,
                        )?))?;
                    }
                    send.send_blocking(wiring_result("taskStatusResult", request_id, result))?;
                    continue;
                }
                Command::DatabaseRecovery { .. } | Command::ReadOnlyQuery { .. } => {
                    unreachable!("storage-only commands cannot pass the writable gate");
                }
                Command::SetSessionTitle { session_id, title } => {
                    let error = match owner.set_session_title(&session_id, title.as_deref()) {
                        Ok(commit) => {
                            graph_dirty |= commit.is_some();
                            None
                        }
                        Err(error) => Some(format!("{error:#}")),
                    };
                    send.send_blocking(Event::SessionTitleResult {
                        session_id,
                        title,
                        error,
                    })?;
                    continue;
                }
                Command::GetClaudeModelCatalog { request_id } => {
                    if model_catalog_worker.is_err()
                        || model_catalog_requests.send(request_id).is_err()
                    {
                        model_catalog_results.send(ClaudeModelCatalogReply {
                            request_id,
                            result: ClaudeModelCatalogResult::Error(
                                "Claude model catalog worker is unavailable".into(),
                            ),
                        })?;
                    }
                    continue;
                }
                Command::GetClaudeRoleAssignments { request_id }
                | Command::GetClaudeModelPreferences { request_id } => {
                    role_requests.send(RoleAssignmentsRequest::Get {
                        request_id,
                        include_compaction: matches!(
                            command,
                            Command::GetClaudeModelPreferences { .. }
                        ),
                    })?;
                    continue;
                }
                Command::GetTimeZoneSettings { request_id } => {
                    role_requests.send(RoleAssignmentsRequest::TimeZone {
                        request_id,
                        setting: None,
                    })?;
                    continue;
                }
                Command::SetTimeZoneSettings {
                    request_id,
                    time_zone,
                } => {
                    role_requests.send(RoleAssignmentsRequest::TimeZone {
                        request_id,
                        setting: Some(time_zone),
                    })?;
                    continue;
                }
                Command::SaveClaudeAllocation {
                    request_id,
                    assignments,
                    web_search,
                    all_provider_id,
                } => {
                    role_requests.send(RoleAssignmentsRequest::Set {
                        request_id,
                        assignments,
                        web_search,
                        compaction: None,
                        allocation: Some(all_provider_id),
                        include_compaction: false,
                    })?;
                    continue;
                }
                Command::SetClaudeRoleAssignments {
                    request_id,
                    assignments,
                    web_search,
                } => {
                    role_requests.send(RoleAssignmentsRequest::Set {
                        request_id,
                        assignments,
                        web_search,
                        compaction: None,
                        allocation: None,
                        include_compaction: false,
                    })?;
                    continue;
                }
                Command::SetClaudeModelPreferences {
                    request_id,
                    assignments,
                    web_search,
                    compaction,
                } => {
                    role_requests.send(RoleAssignmentsRequest::Set {
                        request_id,
                        assignments,
                        web_search,
                        compaction,
                        allocation: None,
                        include_compaction: true,
                    })?;
                    continue;
                }
                Command::GetProviderSettings { request_id } => {
                    provider_settings.send(ProviderSettingsRequest::Get(request_id))?;
                    continue;
                }
                Command::CheckDshCompaction { request_id, choice } => {
                    provider_settings.send(ProviderSettingsRequest::CheckDshCompaction(
                        request_id,
                        choice,
                        owner.launch_environment(),
                    ))?;
                    continue;
                }
                Command::SaveAgentAllocation { request_id, agent, draft, revision, allocation } => {
                    let dsh_environment = (agent == "dsh" && !draft && allocation.is_some())
                        .then(|| owner.launch_environment());
                    provider_settings.send(ProviderSettingsRequest::SaveAllocation {
                        id: request_id, agent, draft, revision, allocation, dsh_environment,
                    })?;
                    continue;
                }
                Command::SaveAgentChoice {
                    request_id,
                    agent,
                    draft,
                    choice,
                } => {
                    let environment = (agent == "dsh"
                        && choice
                            .as_ref()
                            .is_some_and(|c| !draft || c.compaction.is_some()))
                    .then(|| owner.launch_environment());
                    provider_settings.send(ProviderSettingsRequest::SaveAgent(
                        request_id,
                        agent,
                        draft,
                        choice,
                        environment,
                    ))?;
                    continue;
                }
                Command::SaveProvider { request_id, input } => {
                    if permission_changes
                        .values()
                        .filter_map(|c| c.switch.as_ref())
                        .any(|switch| {
                            switch.references(
                                input["cli"].as_str().unwrap_or_default(),
                                input["id"].as_str().unwrap_or_default(),
                            )
                        })
                    {
                        provider_settings
                            .send(ProviderSettingsRequest::SwitchConflict(request_id))?;
                    } else {
                        provider_settings.send(ProviderSettingsRequest::Save(request_id, input))?;
                    }
                    continue;
                }
                Command::FetchProviderModels { request_id, input } => {
                    provider_settings
                        .send(ProviderSettingsRequest::FetchModels(request_id, input))?;
                    continue;
                }
                Command::DeleteProvider {
                    request_id,
                    cli,
                    id,
                } => {
                    if permission_changes
                        .values()
                        .filter_map(|c| c.switch.as_ref())
                        .any(|switch| switch.references(&cli, &id))
                    {
                        provider_settings
                            .send(ProviderSettingsRequest::SwitchConflict(request_id))?;
                    } else {
                        provider_settings
                            .send(ProviderSettingsRequest::Delete(request_id, cli, id))?;
                    }
                    continue;
                }
                Command::SetActiveProvider {
                    request_id,
                    cli,
                    id,
                } => {
                    provider_settings
                        .send(ProviderSettingsRequest::SetActive(request_id, cli, id))?;
                    continue;
                }
                Command::ConfirmAntigravityRisk { request_id } => {
                    provider_settings.send(ProviderSettingsRequest::ConfirmRisk(request_id))?;
                    continue;
                }
                Command::StartSubscriptionLogin {
                    request_id,
                    settings_id,
                    provider,
                    chinese,
                } => {
                    provider_settings.send(ProviderSettingsRequest::StartSubscriptionLogin(
                        request_id,
                        settings_id,
                        provider,
                        chinese,
                    ))?;
                    continue;
                }
                Command::GetSubscriptionLoginStatus {
                    request_id,
                    settings_id,
                    attempt_id,
                } => {
                    provider_settings.send(ProviderSettingsRequest::GetSubscriptionLoginStatus(
                        request_id,
                        settings_id,
                        attempt_id,
                    ))?;
                    continue;
                }
                Command::ReopenSubscriptionLogin {
                    request_id,
                    settings_id,
                    attempt_id,
                    system_browser,
                } => {
                    provider_settings.send(ProviderSettingsRequest::ReopenSubscriptionLogin(
                        request_id,
                        settings_id,
                        attempt_id,
                        system_browser,
                    ))?;
                    continue;
                }
                Command::CancelSubscriptionLogin {
                    request_id,
                    settings_id,
                    attempt_id,
                } => {
                    provider_settings.send(ProviderSettingsRequest::CancelSubscriptionLogin(
                        request_id,
                        settings_id,
                        attempt_id,
                    ))?;
                    continue;
                }
                Command::CommitSubscriptionDraft {
                    request_id,
                    settings_id,
                    attempt_id,
                    input,
                    activate,
                } => {
                    provider_settings.send(ProviderSettingsRequest::CommitSubscriptionDraft(
                        request_id,
                        settings_id,
                        attempt_id,
                        input,
                        activate,
                    ))?;
                    continue;
                }
                Command::OpenSubscriptionSettings {
                    request_id,
                    settings_id,
                } => {
                    provider_settings.send(ProviderSettingsRequest::OpenSubscriptionSettings(
                        request_id,
                        settings_id,
                    ))?;
                    continue;
                }
                Command::CloseSubscriptionSettings {
                    request_id,
                    settings_id,
                } => {
                    // Release a ready settings lease even if a pending OAuth
                    // cancellation is still draining on the settings worker.
                    if let Some(service) = &subscriptions {
                        service.close_settings(settings_id);
                    }
                    provider_settings.send(ProviderSettingsRequest::CloseSubscriptionSettings(
                        request_id,
                        settings_id,
                    ))?;
                    continue;
                }
                Command::RefreshSubscriptionModels {
                    request_id,
                    settings_id,
                    provider_id,
                } => {
                    provider_settings.send(ProviderSettingsRequest::RefreshSubscriptionModels(
                        request_id,
                        settings_id,
                        provider_id,
                    ))?;
                    continue;
                }
                Command::RefreshSubscriptionAccounts {
                    request_id,
                    settings_id,
                    provider_id,
                } => {
                    provider_settings.send(ProviderSettingsRequest::RefreshSubscriptionAccounts(
                        request_id,
                        settings_id,
                        provider_id,
                    ))?;
                    continue;
                }
                Command::SwitchSubscriptionAccount {
                    request_id,
                    settings_id,
                    provider_id,
                    account_id,
                } => {
                    provider_settings.send(ProviderSettingsRequest::SwitchSubscriptionAccount(
                        request_id,
                        settings_id,
                        provider_id,
                        account_id,
                    ))?;
                    continue;
                }
                Command::RemoveSubscriptionAccount {
                    request_id,
                    settings_id,
                    provider_id,
                    account_id,
                } => {
                    provider_settings.send(ProviderSettingsRequest::RemoveSubscriptionAccount(
                        request_id,
                        settings_id,
                        provider_id,
                        account_id,
                    ))?;
                    continue;
                }
                Command::AgentSetupInput {session_id,request_id,bytes} => {
                    // A delayed setup key must never be interpreted as a chat submission.
                    if let Some(change)=permission_changes.get(&session_id)
                        && change.switch.as_ref().is_some_and(|s|s.request_id==request_id)
                        && let PermissionPhase::AwaitingIdentity{run_id,consent_shown:true,..}=&change.phase
                        && let Err(error)=owner.send_agy_setup_input(&session_id,run_id,bytes) {
                        send.send_blocking(Event::Diagnostic(format!("{error:#}")))?;
                    }
                    continue;
                }
                Command::Input {
                    session_id,
                    bytes,
                    defer_ordering,
                } => {
                    if !(owner.starting_agent_terminal(&session_id)
                        && shell_promotions.contains_key(&session_id))
                        && (owner.suppress_terminal_write(&session_id)
                            || owner.suppress_terminal_launch(&data_root, &session_id))
                    {
                        continue;
                    }
                    // Navigating the Codex startup dialog is separate from
                    // composing the first message in the new conversation.
                    let trust_navigation = owner.codex_handoff_waiting_for_trust(&session_id)
                        && matches!(
                            bytes.as_slice(),
                            b"\r" | b"\n" | b"\x1b" | b"\x1b[A" | b"\x1b[B" | b"\x1bOA" | b"\x1bOB"
                        );
                    if !trust_navigation
                        && let Some(pending) = rescues
                            .values_mut()
                            .find(|pending| pending.prompt.session == session_id)
                    {
                        pending.prompt.yield_to_user_input();
                    }
                    if let Some(change) = permission_changes.get(&session_id) {
                        if change.switch.is_some() || (change.fresh_route.is_some() && change.profile==LaunchProfile::Antigravity) {
                            if let PermissionPhase::AwaitingIdentity { run_id, consent_shown: true, .. } = &change.phase
                                && let Err(error) = owner.send_agy_setup_input(&session_id, run_id, bytes)
                            {
                                send.send_blocking(Event::Diagnostic(format!("{error:#}")))?;
                            }
                            continue;
                        }
                        if let Err(error) = owner.send_permission_consent_input(&session_id, bytes)
                        {
                            send.send_blocking(Event::Diagnostic(format!("{error:#}")))?;
                        }
                        continue;
                    }
                    if failed_launches.contains_key(&session_id)
                        || launch_retries.contains_key(&session_id)
                        || catalog_loads
                            .get(&session_id)
                            .is_some_and(|load| load.stopping.is_some())
                        || (!sessions.contains(&session_id)
                            && !shell_promotions.contains_key(&session_id)
                            && !pending_launch.contains(&session_id)
                            && owner
                                .claude_binding(&session_id)?
                                .is_some_and(|binding| binding.restore_state == "failed"))
                    {
                        continue;
                    }
                    let Some(workspace_id) = owner.session_workspace(&session_id)? else {
                        continue;
                    };
                    let state = owner.workspace_path_state(&workspace_id)?;
                    if state
                        .as_ref()
                        .is_some_and(|state| state.status == "invalid")
                    {
                        send.send_blocking(Event::Diagnostic(WORKSPACE_PATH_INVALID.into()))?;
                        continue;
                    }
                    let input = PendingInput {
                        workspace_id,
                        session_id,
                        bytes,
                        defer_ordering,
                    };
                    if !shell_promotions.contains_key(&input.session_id)
                        && (state.is_none()
                            || !sessions.contains(&input.session_id)
                            || (foreground_sessions.contains(&input.session_id)
                                && deferred_recovery.contains(&input.session_id)))
                    {
                        checks.request(owner, &input.workspace_id)?;
                        pending_input.push_back(input);
                    } else if send_input(
                        owner,
                        input,
                        &mut shell_promotions,
                        &mut shell_submissions,
                        &mut operations,
                        send,
                    )? {
                        tasks_dirty = true;
                        graph_dirty = true;
                    }
                    continue;
                }
                Command::Resize {
                    session_id,
                    cols,
                    rows,
                    cell_width_px,
                    cell_height_px,
                } => {
                    let live = sessions.contains(&session_id);
                    if live || owner.session_workspace(&session_id)?.is_some() {
                        let options = terminal_layouts
                            .entry(session_id.clone())
                            .or_insert_with(default_terminal_options);
                        options.cols = cols;
                        options.rows = rows;
                        options.cell_width_px = cell_width_px;
                        options.cell_height_px = cell_height_px;
                    }
                    if !live {
                        continue;
                    }
                    (
                        session_id,
                        WorkerCommand::Resize {
                            cols,
                            rows,
                            cell_width_px,
                            cell_height_px,
                            reply,
                        },
                        true,
                    )
                }
                Command::Conversation { card_id, action } => {
                    use crate::protocol::{ConversationAction, ConversationUpdate};
                    if owner.unified_agent_view()
                        && failed_launches.contains_key(&card_id)
                        && matches!(action, ConversationAction::Inspect)
                        && owner.card_conversation_mode(&data_root, &card_id) == ConversationMode::Terminal
                    {
                        // Changing tabs is not an explicit recovery request.
                        send.send_blocking(Event::Conversation {
                            card_id,
                            update: ConversationUpdate::Mode(ConversationMode::Terminal),
                        })?;
                        continue;
                    }
                    if owner.agent_view_busy()
                        && matches!(
                            &action,
                            ConversationAction::SetMode { .. }
                                | ConversationAction::ConfirmSwitch { .. }
                        )
                    {
                        send.send_blocking(Event::Conversation {
                            card_id,
                            update: ConversationUpdate::SwitchFailed(
                                crate::conversation::switching::SwitchError::Unavailable(
                                    "正在统一切换所有 Agent 界面，请稍候。".into(),
                                ),
                            ),
                        })?;
                        continue;
                    }
                    if matches!(
                        &action,
                        ConversationAction::SetMode { .. }
                            | ConversationAction::ConfirmSwitch { .. }
                    ) && (environment_changes.contains_key(&card_id)
                        || catalog_card_busy(&catalog_loads, &card_id)
                        || permission_changes.contains_key(&card_id)
                        || shell_promotions.contains_key(&card_id)
                        || shell_submissions.contains_key(&card_id)
                        || provider_starting.contains_key(&card_id))
                    {
                        send.send_blocking(Event::Conversation {
                            card_id,
                            update: ConversationUpdate::SwitchFailed(
                                crate::conversation::switching::SwitchError::WaitingForIdentity,
                            ),
                        })?;
                        continue;
                    }
                    owner.conversation_action(&data_root, &card_id, action);
                    if owner.shell_worker_is_retiring(&card_id)
                        && owner.suppress_terminal_write(&card_id)
                    {
                        sessions.remove(&card_id);
                    }
                    continue;
                }
                Command::History(request) => {
                    if matches!(
                        request,
                        HistoryRequest::Search { .. } | HistoryRequest::Context { .. }
                    ) && let Some(session) = owner.session(request.session_id())?
                        && session.kind == "claude-code"
                        && let Some(binding) =
                            owner.environment_provider_binding(&session.id, &session.kind)?
                    {
                        history.send_claude(request, session.cwd, binding.provider_session_id)?;
                    } else {
                        history.send(request)?;
                    }
                    continue;
                }
                Command::Search {
                    session_id,
                    request,
                } => {
                    if sessions.contains(&session_id) {
                        let sequence = request.sequence;
                        let (reply, receive) = mpsc::channel();
                        owner.send(&session_id, WorkerCommand::Search { request, reply })?;
                        searches.push((session_id, sequence, receive));
                    }
                    continue;
                }
                Command::ClearSearch { session_id } => {
                    if !sessions.contains(&session_id) {
                        continue;
                    }
                    (session_id, WorkerCommand::ClearSearch { reply }, true)
                }
                Command::CopySelection {
                    session_id,
                    request_id,
                    interrupt_if_empty,
                } => {
                    if sessions.contains(&session_id) {
                        let (reply, receive) = mpsc::channel();
                        // Starting/Verifying use the current PTY for copy and empty-selection interrupts.
                        // Suppress interrupts only in Clearing/Stopping/Preparing/RollingBack/RestoringShell.
                        let interrupt_if_empty = interrupt_if_empty
                            && !permission_changes.contains_key(&session_id)
                            && shell_promotions
                                .get(&session_id)
                                .is_none_or(ShellPromotion::attached);
                        owner.send(
                            &session_id,
                            WorkerCommand::CopySelection {
                                reply,
                                interrupt_if_empty,
                            },
                        )?;
                        copies.push((request_id, session_id, interrupt_if_empty, receive));
                    } else if shell_promotions.contains_key(&session_id) {
                        send.send_blocking(Event::Copied {
                            request_id,
                            text: String::new(),
                        })?;
                    }
                    continue;
                }
                Command::ScrollSelection { session_id, lines } => {
                    if !sessions.contains(&session_id) {
                        continue;
                    }
                    (
                        session_id,
                        WorkerCommand::ScrollSelection { lines, reply },
                        true,
                    )
                }
                Command::Select { session_id, action } => {
                    if !sessions.contains(&session_id) {
                        continue;
                    }
                    (session_id, WorkerCommand::Select { action, reply }, true)
                }
                Command::Scroll { session_id, lines } => {
                    if !sessions.contains(&session_id) {
                        continue;
                    }
                    (session_id, WorkerCommand::Scroll { lines, reply }, true)
                }
                Command::ScrollTo {
                    session_id,
                    row,
                    request_id,
                    pixel_target,
                } => {
                    if !sessions.contains(&session_id) {
                        continue;
                    }
                    scroll_requests.insert(session_id.clone(), request_id);
                    (
                        session_id,
                        WorkerCommand::ScrollTo {
                            row,
                            pixel_target,
                            reply,
                        },
                        false,
                    )
                }
                Command::Theme { session_id, theme } => {
                    let live = sessions.contains(&session_id);
                    if live || owner.session_workspace(&session_id)?.is_some() {
                        terminal_layouts
                            .entry(session_id.clone())
                            .or_insert_with(default_terminal_options)
                            .theme = theme;
                    }
                    if !live {
                        continue;
                    }
                    (session_id, WorkerCommand::SetTheme { theme, reply }, true)
                }
                Command::Applied {
                    session_id,
                    sequence,
                } => {
                    if !sessions.contains(&session_id)
                        || !frame_delivery
                            .get_mut(&session_id)
                            .is_some_and(|delivery| delivery.acknowledge(sequence))
                    {
                        continue;
                    }
                    (
                        session_id,
                        WorkerCommand::Acknowledge { sequence, reply },
                        false,
                    )
                }
                Command::SwitchClaudeInPlace { request_id, session_id, run_id, binding_id, revision, model, effort } => {
                    let result = (|| -> Result<()> {
                        ensure!(sessions.contains(&session_id)
                            && !pickers.contains_key(&session_id)
                            && !official_switchers.contains_key(&session_id)
                            && !permission_changes.contains_key(&session_id)
                            && !environment_changes.contains_key(&session_id)
                            && !recovering.contains_key(&session_id)
                            && !pending_input.iter().any(|input| input.session_id == session_id),
                            "会话正在变化，请稍后重试");
                        let menu = agent_switch::inspect(owner, &options, &switch_store, &session_id)?;
                        ensure!(menu["revision"] == revision, "配置已变化，请重新选择");
                        let picker=claude_picker::Picker::start(owner,&session_id,&menu,request_id,run_id,binding_id,model,effort,sequence.get(&session_id).copied().unwrap_or(0))?;
                        pickers.insert(session_id.clone(),picker);
                        Ok(())
                    })();
                    if let Err(e)=result {
                        model_results.push(json!({"requestId":request_id,"sessionId":session_id,"state":"blocked","error":e.to_string()}));
                    }
                    continue;
                }
                Command::InspectAgentModels {
                    request_id,
                    session_id,
                } => {
                    let mut result =
                        agent_switch::inspect(owner, &options, &switch_store, &session_id)
                            .unwrap_or_else(|_| json!({"reason":"unavailable"}));
                    result["requestId"] = json!(request_id);
                    result["sessionId"] = json!(session_id);
                    result["state"] = json!("menu");
                    model_results.push(result);
                    continue;
                }
                command @ (Command::SetProviderPermissionMode { .. }
                | Command::AutoCompactAgentSession { .. }
                | Command::CompactAgentSession { .. }
                | Command::SetSessionEffort { .. }
                | Command::ConfirmAgentModelSwitch { .. }) => {
                    let mut effort_change = None;
                    let auto_turn = match &command {
                        Command::AutoCompactAgentSession { turn_id, .. } => Some(*turn_id),
                        _ => None,
                    };
                    let compact = auto_turn.is_some() || matches!(command, Command::CompactAgentSession { .. });
                    let (session_id, mode, model_request) = match command {
                        Command::SetProviderPermissionMode { session_id, mode } => {
                            (session_id, mode, None)
                        }
                        Command::AutoCompactAgentSession { session_id, run_id, binding_id, revision, target, .. } => (
                            session_id, "default".to_owned(), Some((0, run_id, binding_id, revision, target)),
                        ),
                        Command::SetSessionEffort {request_id,session_id,run_id,binding_id,revision,target,role,level} => {
                            effort_change = Some((role,level));
                            (session_id,"default".into(),Some((request_id,run_id,binding_id,revision,target)))
                        }
                        Command::CompactAgentSession {request_id,session_id,run_id,binding_id,revision,target}
                        | Command::ConfirmAgentModelSwitch {
                            request_id,
                            session_id,
                            run_id,
                            binding_id,
                            revision,
                            target,
                        } => (
                            session_id,
                            "default".to_owned(),
                            Some((request_id, run_id, binding_id, revision, target)),
                        ),
                        _ => unreachable!(),
                    };
                    if auto_turn.is_some() && permission_changes.get(&session_id)
                        .and_then(|c| c.switch.as_ref())
                        .is_some_and(|switch| switch.request_id == 0 && switch.checkpoint.is_some())
                    {
                        // A duplicate acknowledgement must not unlock a restart in flight.
                        continue;
                    }
                    let model_id = model_request.as_ref().map(|r| r.0);
                    if model_id.is_none()
                        && permission_changes.get(&session_id).is_some_and(|c| {
                            c.switch.is_none()
                                && normalize_provider_permission(c.profile, &mode)
                                    == Some(c.mode.as_str())
                        })
                    {
                        continue;
                    }
                    enum SwitchOutcome {
                        Restart(PermissionChange),
                        OfficialInPlace(official_switcher::OfficialSwitcher),
                        Done,
                    }
                    let changing_effort = effort_change.is_some();
                    let attempt = (|| -> Result<SwitchOutcome> {
                        ensure!(
                            !permission_changes.contains_key(&session_id)
                                && !pickers.contains_key(&session_id)
                                && !official_switchers.contains_key(&session_id)
                                && !pending_launch.contains(&session_id)
                                && !recovering.contains_key(&session_id)
                                && !launch_retries.contains_key(&session_id)
                                && !shell_promotions.contains_key(&session_id)
                                && !catalog_card_busy(&catalog_loads, &session_id),
                            "AI Session is already stopping or recovering"
                        );
                        if let Some((request, run, binding, revision, target)) = model_request {
                            // Do not retire a worker while it is still receiving input.
                            ensure!(
                                sessions.contains(&session_id)
                                    && !environment_changes.contains_key(&session_id)
                                    && !pending_input.iter().any(|input| input.session_id == session_id)
                                    && !shell_submissions.contains_key(&session_id)
                                    && !operations.iter().any(|(id, _, kind)| {
                                        id == &session_id && matches!(kind, WorkerOperationKind::Input)
                                    }),
                                "请等待会话空闲"
                            );
                            if let Some(turn) = auto_turn {
                                ensure!(
                                    focused_session.as_ref() == Some(&session_id)
                                        && !agy_auto_failed.contains(&binding)
                                        && owner.agy_auto_turn(&session_id, Some(turn)).is_some()
                                        && owner.antigravity_binding(&session_id)?.is_some_and(|b| {
                                            b.id == binding && b.metadata["agentAutoCompaction"] == true
                                        })
                                        && switch_store.agy_auto_compaction(&target)?,
                                    "Automatic compaction is no longer safe"
                                );
                            }
                            let preinspected = if effort_change.is_some() || !compact {
                                Some(agent_switch::inspect(
                                    owner,
                                    &options,
                                    &switch_store,
                                    &session_id,
                                )?)
                            } else {
                                None
                            };
                            if let Some((role, level)) = effort_change {
                                let menu = preinspected
                                    .as_ref()
                                    .expect("effort change always inspects menu once");
                                if let Some(switcher) =
                                    official_switcher::OfficialSwitcher::try_start_effort(
                                        owner,
                                        &options,
                                        menu,
                                        &session_id,
                                        request,
                                        &run,
                                        &binding,
                                        revision,
                                        &target,
                                        level.as_deref(),
                                        sequence.get(&session_id).copied().unwrap_or(0),
                                    )?
                                {
                                    return Ok(SwitchOutcome::OfficialInPlace(switcher));
                                }
                                return match agent_switch::effort::change(
                                    owner,
                                    &options,
                                    &switch_store,
                                    menu,
                                    &session_id,
                                    request,
                                    &run,
                                    &binding,
                                    revision,
                                    target,
                                    role,
                                    level,
                                )? {
                                    Some(change) => Ok(SwitchOutcome::Restart(change)),
                                    None => Ok(SwitchOutcome::Done),
                                };
                            }
                            if let Some(menu) = preinspected.as_ref() {
                                if let Some(switcher) =
                                    official_switcher::OfficialSwitcher::try_start_model(
                                        owner,
                                        &options,
                                        menu,
                                        &session_id,
                                        request,
                                        &run,
                                        &binding,
                                        revision,
                                        &target,
                                        sequence.get(&session_id).copied().unwrap_or(0),
                                    )?
                                {
                                    return Ok(SwitchOutcome::OfficialInPlace(switcher));
                                }
                                if agent_switch::hot::try_switch_model(
                                    owner,
                                    &switch_store,
                                    menu,
                                    &session_id,
                                    &run,
                                    &binding,
                                    revision,
                                    &target,
                                )?
                                .is_some()
                                {
                                    return Ok(SwitchOutcome::Done);
                                }
                                if target.source == "claude-code"
                                    && menu["agent"] == "claude-code"
                                    && menu["liveModel"] == true
                                {
                                    return agent_switch::direct::change(
                                        owner,
                                        &switch_store,
                                        menu,
                                        &session_id,
                                        &run,
                                        &binding,
                                        revision,
                                        &target,
                                        request,
                                        None,
                                    )
                                    .map(SwitchOutcome::Restart);
                                }
                            }
                            return ModelSwitch::begin(
                                owner,
                                &options,
                                &switch_store,
                                preinspected.as_ref(),
                                &session_id,
                                request,
                                &run,
                                &binding,
                                revision,
                                target,
                                compact,
                            )
                            .map(SwitchOutcome::Restart);
                        }
                        let profile = owner.session(&session_id)?.and_then(|session| {
                            match session.kind.as_str() {
                                "antigravity" => Some(LaunchProfile::Antigravity),
                                "codex" => Some(LaunchProfile::Codex),
                                "claude-code" => Some(LaunchProfile::ClaudeCode),
                                _ => None,
                            }
                        });
                        let Some((profile, normalized)) = profile.and_then(|profile| {
                            normalize_provider_permission(profile, &mode)
                                .map(|mode| (profile, mode))
                        }) else {
                            if profile.is_none() && CLAUDE_PERMISSION_MODES.contains(&mode.as_str())
                            {
                                bail!("active AI Session is required for permission respawn");
                            }
                            bail!("invalid permission mode");
                        };
                        let mode = normalized.to_owned();
                        let binding = owner.permission_binding(&session_id)?;
                        if binding.as_ref().is_some_and(|binding| {
                            binding.metadata["permissionMode"]
                                .as_str()
                                .and_then(|mode| normalize_provider_permission(profile, mode))
                                .unwrap_or("default")
                                == mode
                        }) {
                            return Ok(SwitchOutcome::Done);
                        }
                        let fresh_route = if binding.is_none() && matches!(profile, LaunchProfile::Antigravity | LaunchProfile::Codex) {
                            owner.route_for_permission_change(&session_id, &mode)?
                        } else {None};
                        let claude_carry = if profile==LaunchProfile::ClaudeCode {
                            binding.as_ref().map(|b|owner.claude_permission_state(&session_id,b)).transpose()?
                        } else {None};
                        let stopped = owner.stop_for_permission_change(&session_id)?;
                        Ok(SwitchOutcome::Restart(PermissionChange {
                            claude_carry,
                            fresh_route,
                            switch: None,
                            profile,
                            mode: mode.clone(),
                            binding,
                            phase: PermissionPhase::Stopping(stopped),
                        }))
                    })();
                    match attempt {
                        Ok(SwitchOutcome::Restart(change)) => {
                            if change.binding.is_none() {
                                failed_launches.remove(&session_id);
                            }
                            sessions.remove(&session_id);
                            dirty.remove(&session_id);
                            sequence.remove(&session_id);
                            scroll_requests.remove(&session_id);
                            views.remove(&session_id);
                            frame_delivery.remove(&session_id);
                            pending_input.retain(|input| input.session_id != session_id);
                            operations.retain(|(id, _, _)| id != &session_id);
                            searches.retain(|(id, _, _)| id != &session_id);
                            copies.retain(|(_, id, _, _)| id != &session_id);
                            if let Some(switch) = &change.switch {
                                model_results.push(switch.result(&session_id, "switching"));
                            }
                            permission_changes.insert(session_id.clone(), change);
                            send.send_blocking(Event::Recovery {
                                session_id,
                                state: RecoveryState::Restoring,
                                history_gap: None,
                            })?;
                        }
                        Ok(SwitchOutcome::OfficialInPlace(switcher)) => {
                            views.remove(&session_id);
                            dirty.insert(session_id.clone());
                            official_switchers.insert(session_id, switcher);
                        }
                        Ok(SwitchOutcome::Done) if model_id.is_some() => {
                            graph_dirty = true;
                            model_results.push(json!({"requestId":model_id,"sessionId":session_id,"state":if changing_effort {"effort-set"} else {"model-set"}}));
                        }
                        Ok(SwitchOutcome::Done) => {
                            permission_results.push(permission_result(&session_id, &mode, None))
                        }
                        Err(error) if model_id.is_some() => model_results.push(json!({
                            "sessionId":session_id,"requestId":model_id,"state":"blocked","error":error.to_string()
                        })),
                        Err(error) => permission_results.push(permission_result(
                            &session_id,
                            &mode,
                            Some(format!("{error:#}")),
                        )),
                    }
                    continue;
                }
                Command::ListProviderSessions {
                    cwd,
                    workspace_root,
                } => {
                    if let Err(
                        mpsc::TrySendError::Full(CatalogRequest::Index { cwd, .. })
                        | mpsc::TrySendError::Disconnected(CatalogRequest::Index { cwd, .. }),
                    ) = catalog_requests.try_send(CatalogRequest::Index {
                        cwd,
                        workspace_root,
                        load: None,
                    }) {
                        catalog_lists.push(json!({"cwd": cwd, "error": CATALOG_BUSY}));
                    }
                    continue;
                }
                Command::GetProviderSession {
                    request_id,
                    cwd,
                    workspace_root,
                    provider_session_id,
                    start_event_index,
                    limit,
                } => {
                    if let Err(
                        mpsc::TrySendError::Full(CatalogRequest::Detail(request))
                        | mpsc::TrySendError::Disconnected(CatalogRequest::Detail(request)),
                    ) = catalog_requests.try_send(CatalogRequest::Detail(CatalogDetailRequest {
                        request_id,
                        cwd,
                        workspace_root,
                        provider_session_id,
                        start_event_index,
                        limit,
                    })) {
                        catalog_details.push(request.result(Err(CATALOG_BUSY)));
                    }
                    continue;
                }
                Command::ProjectSessionCatalog {
                    request_id,
                    provider,
                    cwd,
                    workspace_root,
                    operation,
                } => {
                    let mut request = ProjectCatalogRequest {
                        request_id,
                        provider,
                        cwd,
                        workspace_root,
                        operation,
                        title_overrides: HashMap::new(),
                    };
                    if request.is_list() {
                        match owner
                            .provider_session_manual_titles(provider.kind())
                            .context("Could not read manual session titles")
                        {
                            Ok(titles) => request.title_overrides = titles,
                            Err(error) => {
                                catalog_lists.push(request.reply(Err(error)));
                                continue;
                            }
                        }
                    }
                    if let Err(error) = catalog_requests.try_send(CatalogRequest::Project(request))
                    {
                        let request = match error {
                            mpsc::TrySendError::Full(CatalogRequest::Project(request))
                            | mpsc::TrySendError::Disconnected(CatalogRequest::Project(request)) => {
                                request
                            }
                            _ => unreachable!(),
                        };
                        let rows = if request.is_list() {
                            &mut catalog_lists
                        } else {
                            &mut catalog_details
                        };
                        rows.push(request.reply(Err(anyhow!(CATALOG_BUSY))));
                    }
                    continue;
                }
                Command::ListCodexSessions {
                    request_id,
                    cwd,
                    query,
                    full_text,
                    offset,
                    limit,
                } => {
                    let title_overrides = match owner.provider_session_manual_titles("codex") {
                        Ok(titles) => titles,
                        Err(_) => {
                            catalog_lists.push(codex_catalog_result(
                                request_id,
                                &cwd,
                                Err("无法读取 Codex 会话的手动标题"),
                            ));
                            continue;
                        }
                    };
                    let request = CatalogRequest::CodexList {
                        request_id,
                        cwd: cwd.clone(),
                        options: codex_catalog::ListOptions {
                            query,
                            full_text,
                            offset,
                            limit,
                            title_overrides,
                        },
                    };
                    if catalog_requests.try_send(request).is_err() {
                        catalog_lists.push(codex_catalog_result(
                            request_id,
                            &cwd,
                            Err(CODEX_CATALOG_BUSY),
                        ));
                    }
                    continue;
                }
                Command::GetCodexSession {
                    request_id,
                    cwd,
                    provider_session_id,
                    start_event_index,
                    around_event_index,
                    limit,
                } => {
                    let request = CatalogRequest::CodexDetail {
                        request_id,
                        cwd: cwd.clone(),
                        provider_session_id,
                        start: start_event_index,
                        around: around_event_index,
                        limit,
                    };
                    if catalog_requests.try_send(request).is_err() {
                        catalog_details.push(codex_catalog_result(
                            request_id,
                            &cwd,
                            Err(CODEX_CATALOG_BUSY),
                        ));
                    }
                    continue;
                }
                Command::SearchCodexSession {
                    request_id,
                    cwd,
                    provider_session_id,
                    query,
                    offset,
                    limit,
                } => {
                    let request = CatalogRequest::CodexSearch {
                        request_id,
                        cwd: cwd.clone(),
                        provider_session_id,
                        query,
                        offset,
                        limit,
                    };
                    if catalog_requests.try_send(request).is_err() {
                        let mut result =
                            codex_catalog_result(request_id, &cwd, Err(CODEX_CATALOG_BUSY));
                        result["search"] = json!(true);
                        catalog_details.push(result);
                    }
                    continue;
                }
                Command::GetDeferredRecoveryPreview { session_id } => {
                    if !startup_deferred.contains(&session_id)
                        || !foreground_sessions.contains(&session_id)
                    {
                        continue;
                    }
                    let Some(session) = owner.session(&session_id)? else {
                        continue;
                    };
                    let cwd = session.cwd;
                    let binding = owner.claude_binding(&session_id)?;
                    if let Some(binding) =
                        binding.filter(|binding| !binding.provider_session_id.is_empty())
                    {
                        let request = CatalogRecentRequest {
                            session_id,
                            cwd,
                            provider_session_id: binding.provider_session_id,
                        };
                        if let Err(
                            mpsc::TrySendError::Full(CatalogRequest::Recent(request))
                            | mpsc::TrySendError::Disconnected(CatalogRequest::Recent(request)),
                        ) = catalog_requests.try_send(CatalogRequest::Recent(request))
                        {
                            send.send_blocking(request.event(None))?;
                        }
                    } else {
                        send.send_blocking(Event::DeferredRecoveryPreview {
                            session_id,
                            cwd,
                            preview: None,
                        })?;
                    }
                    continue;
                }
                command @ (Command::LoadProviderSession { .. }
                | Command::LoadCodexSession { .. }
                | Command::LoadDshSession { .. }
                | Command::LoadAntigravitySession { .. }) => {
                    let (provider, session_id, provider_session_id, request_id, takeover_from) =
                        match command {
                            Command::LoadProviderSession {
                                session_id,
                                provider_session_id,
                                takeover_from,
                            } => (
                                "claude-code",
                                session_id,
                                provider_session_id,
                                None,
                                takeover_from,
                            ),
                            Command::LoadCodexSession {
                                session_id,
                                provider_session_id,
                            } => (
                                "codex",
                                session_id,
                                provider_session_id.to_ascii_lowercase(),
                                None,
                                None,
                            ),
                            Command::LoadDshSession {
                                request_id,
                                session_id,
                                provider_session_id,
                            } => (
                                "dsh",
                                session_id,
                                provider_session_id,
                                Some(request_id),
                                None,
                            ),
                            Command::LoadAntigravitySession {
                                request_id,
                                session_id,
                                provider_session_id,
                            } => (
                                "antigravity",
                                session_id,
                                provider_session_id,
                                Some(request_id),
                                None,
                            ),
                            _ => unreachable!(),
                        };
                    let attempt = (|| -> Result<()> {
                        anyhow::ensure!(
                            foreground_sessions.contains(&session_id),
                            "Card is no longer available in this scene"
                        );
                        ensure!(
                            !permission_changes.contains_key(&session_id)
                                && !shell_promotions.contains_key(&session_id),
                            "AI Session is already stopping or recovering"
                        );
                        ensure!(
                            !owner.suppress_terminal_launch(&data_root, &session_id),
                            "Switch the target card to terminal before loading a session"
                        );
                        ensure!(
                            takeover_from.as_ref().is_none_or(|source| !owner.suppress_terminal_launch(&data_root, source)),
                            "Switch the source card to terminal before taking over its session"
                        );
                        if provider == "codex" {
                            owner.ensure_codex_catalog_available(
                                &session_id,
                                &provider_session_id,
                            )?;
                            ensure_codex_catalog_not_pending(
                                &catalog_loads,
                                &session_id,
                                &provider_session_id,
                            )?;
                        }
                        if let Some(loading) = catalog_loads.get_mut(&session_id) {
                            anyhow::ensure!(
                                loading.provider == provider
                                    && loading.provider_session_id == provider_session_id
                                    && loading.takeover_from == takeover_from,
                                "Another conversation is already loading"
                            );
                            if provider == "antigravity"
                                && let Some(request_id) = request_id
                            {
                                if loading.spawn_revision.is_some() {
                                    return Err(anyhow!(
                                        "The Antigravity conversation is already restoring"
                                    ));
                                }
                                loading.antigravity_requests.push(request_id);
                            }
                            return Ok(());
                        }
                        anyhow::ensure!(
                            !catalog_card_busy(&catalog_loads, &session_id)
                                && takeover_from.as_ref().is_none_or(|source| {
                                    !catalog_card_busy(&catalog_loads, source)
                                }),
                            "A card is already taking part in a conversation load"
                        );
                        if provider == "claude-code" {
                            anyhow::ensure!(
                                !catalog_loads.values().any(|load| {
                                    load.provider == provider
                                        && load.provider_session_id == provider_session_id
                                }),
                                "This session is already loading in another card"
                            );
                            let source = owner.claude_catalog_source(
                                scene_id.as_deref().context("No active scene")?,
                                &session_id,
                                &provider_session_id,
                                takeover_from.as_deref(),
                            )?;
                            if source.is_none() && takeover_from.is_some() {
                                let binding = owner
                                    .claude_binding(&session_id)?
                                    .context("The completed takeover is no longer available")?;
                                provider_identity_events.push(json!({
                                    "result": "confirmed", "reason": "already-loaded", "provider": "claude-code",
                                    "sessionId": session_id, "providerSessionId": provider_session_id,
                                    "bindingId": binding.id, "spawnRevision": binding.metadata["spawnRevision"]
                                }));
                                return Ok(());
                            }
                            if let Some(identity) = owner.already_loaded_catalog_identity(
                                &session_id,
                                &provider_session_id,
                            )? {
                                provider_identity_events.push(identity);
                                return Ok(());
                            }
                        }
                        if launch_retries.contains_key(&session_id)
                            || owner.waiting_for_provider_restore(&session_id)
                        {
                            let duplicate = provider == "claude-code"
                                && owner.claude_binding(&session_id)?.is_some_and(|binding| {
                                    binding.resumable
                                        && binding.provider_session_id == provider_session_id
                                        && binding.metadata["loadedFromCatalog"] == true
                                });
                            anyhow::ensure!(
                                duplicate,
                                "Card already has a running or starting process"
                            );
                            return Ok(());
                        }
                        anyhow::ensure!(
                            !pending_launch.contains(&session_id)
                                && !recovering.contains_key(&session_id),
                            "Card already has a starting process"
                        );
                        anyhow::ensure!(
                            owner.can_launch_provider(&session_id)
                                || (owner.can_replace_catalog_run(&session_id)
                                    && !owner.claude_binding(&session_id)?.is_some_and(
                                        |binding| { binding.restore_state == "failed" }
                                    )
                                    && !owner.codex_binding(&session_id)?.is_some_and(|binding| {
                                        binding.restore_state == "failed"
                                    })),
                            "Card already has a running or starting process"
                        );
                        let stored = owner
                            .session(&session_id)?
                            .filter(|session| {
                                session.archived_at.is_none()
                                    && matches!(
                                        session.kind.as_str(),
                                        "shell" | "claude-code" | "codex" | "dsh" | "antigravity"
                                    )
                            })
                            .context("Card is no longer available")?;
                        let workspace_root = owner
                            .session_workspace(&session_id)?
                            .map(|workspace_id| owner.workspace_path_target(&workspace_id))
                            .transpose()?;
                        catalog_requests
                            .try_send(CatalogRequest::Index {
                                cwd: stored.cwd,
                                workspace_root,
                                load: Some(CatalogLoadTarget {
                                    provider,
                                    scene_id: scene_id.clone().context("No active scene")?,
                                    session_id: session_id.clone(),
                                    provider_session_id: provider_session_id.clone(),
                                }),
                            })
                            .map_err(|_| {
                                anyhow!(if provider == "codex" {
                                    CODEX_CATALOG_BUSY
                                } else {
                                    CATALOG_BUSY
                                })
                            })?;
                        catalog_loads.insert(
                            session_id.clone(),
                            CatalogLoad {
                                provider,
                                provider_session_id: provider_session_id.clone(),
                                spawn_revision: None,
                                stopping: None,
                                takeover_from,
                                source_stopped: false,
                                target_stopped: false,
                                failed_target_retiring: false,
                                antigravity_requests: request_id
                                    .filter(|_| provider == "antigravity")
                                    .into_iter()
                                    .collect(),
                            },
                        );
                        Ok(())
                    })();
                    if let Some(request_id) = request_id
                        && (provider != "antigravity" || attempt.is_err())
                    {
                        let result = match &attempt {
                            Ok(()) => Ok(json!({
                                "sessionId": session_id, "providerSessionId": provider_session_id, "status": "queued",
                            })),
                            Err(error) => Err(anyhow!("{error:#}")),
                        };
                        let projection =
                            active_graph(owner, scene_id.as_deref(), window_id, &startup_deferred)?;
                        send.send_blocking(with_graph_projection(
                            wiring_result(
                                if provider == "antigravity" {
                                    "antigravitySessionLoadResult"
                                } else {
                                    "dshSessionLoadResult"
                                },
                                request_id,
                                result,
                            ),
                            projection,
                        ))?;
                    }
                    if let Err(error) = attempt {
                        catalog_load_errors.push(catalog_load_error(
                            &session_id,
                            &provider_session_id,
                            &error,
                        ));
                    }
                    continue;
                }
                Command::GetClaudeQuotaRecovery {
                    request_id,
                    ref session_id,
                }
                | Command::ApplyClaudeQuotaRecovery {
                    request_id,
                    ref session_id,
                    ..
                } => {
                    let apply = matches!(command, Command::ApplyClaudeQuotaRecovery { .. });
                    let result = (|| -> Result<()> {
                        let binding = owner
                            .claude_binding(session_id)?
                            .filter(|b| {
                                b.restore_state == "failed"
                                    && b.metadata["restoreIssue"].is_object()
                            })
                            .context("这张卡没有可处理的账号恢复问题")?;
                        let commit = if let Command::ApplyClaudeQuotaRecovery {
                            ref role,
                            ref provider_id,
                            ref model,
                            ref effort,
                            ..
                        } = command
                        {
                            ensure!(
                                !quota_applies.contains(session_id)
                                    && !provider_starting.contains_key(session_id)
                                    && !permission_changes.contains_key(session_id)
                                    && !shell_promotions.contains_key(session_id)
                                    && !catalog_card_busy(&catalog_loads, session_id)
                                    && !environment_changes.contains_key(session_id)
                                    && !launch_retries.contains_key(session_id)
                                    && !pending_launch.contains(session_id)
                                    && !recovering.contains_key(session_id),
                                "卡片正在恢复或切换环境，请稍后重试"
                            );
                            ensure!(
                                binding.metadata["modelSelection"] != "exact"
                                    && binding.metadata["restoreIssue"]["role"] == *role,
                                "无法确定失败档位，请打开设置"
                            );
                            Some(Command::CommitClaudeQuotaRecovery {
                                request_id,
                                session_id: session_id.clone(),
                                role: role.clone(),
                                target: json!({"providerId":provider_id,"model":model,"effort":effort}),
                                binding_id: binding.id.clone(),
                                issue: binding.metadata["restoreIssue"].clone(),
                            })
                        } else {
                            None
                        };
                        let (reply, rx) = mpsc::channel();
                        let selected = match &command {
                            Command::ApplyClaudeQuotaRecovery { provider_id, .. } => {
                                Some(provider_id.clone())
                            }
                            _ => None,
                        };
                        provider_settings.send(ProviderSettingsRequest::QuotaRecovery(
                            binding, selected, reply,
                        ))?;
                        if apply {
                            quota_applies.insert(session_id.clone());
                        }
                        quota_reads.push((request_id, session_id.clone(), commit, rx));
                        Ok(())
                    })();
                    if let Err(error) = result {
                        let kind = if apply {
                            "applyClaudeQuotaRecoveryResult"
                        } else {
                            "claudeQuotaRecoveryResult"
                        };
                        quota_replies.push((kind, request_id, Err(error)));
                    }
                    continue;
                }
                Command::CommitClaudeQuotaRecovery { ref session_id, .. }
                | Command::RetryProviderRestore { ref session_id }
                | Command::StartFreshProviderSession { ref session_id } => {
                    let Some(stored) = owner
                        .session(session_id)?
                        .filter(|session| session.archived_at.is_none())
                    else {
                        if let Command::CommitClaudeQuotaRecovery { request_id, .. } = command {
                            quota_applies.remove(session_id);
                            quota_replies.push((
                                "applyClaudeQuotaRecoveryResult",
                                request_id,
                                Err(anyhow!("卡片已关闭")),
                            ));
                        }
                        continue;
                    };
                    let codex = stored.kind == "codex";
                    let antigravity = stored.kind == "antigravity";
                    let fresh = matches!(command, Command::StartFreshProviderSession { .. });
                    let change = if fresh {
                        ClaudeRestore::Fresh
                    } else {
                        ClaudeRestore::Retry
                    };
                    let blocked = !foreground_sessions.contains(session_id)
                        || environment_changes.contains_key(session_id)
                        || permission_changes.contains_key(session_id)
                        || shell_promotions.contains_key(session_id)
                        || catalog_card_busy(&catalog_loads, session_id)
                        || pending_launch.contains(session_id)
                        || ((codex || antigravity) && recovering.contains_key(session_id))
                        || launch_retries.contains_key(session_id)
                        || (!owner.can_launch_provider(session_id)
                            && !((codex || antigravity)
                                && owner.shell_worker_is_retiring(session_id)));
                    if let Command::CommitClaudeQuotaRecovery {
                        request_id,
                        ref role,
                        ref target,
                        ref binding_id,
                        ref issue,
                        ..
                    } = command
                    {
                        let result = (|| -> Result<()> {
                            ensure!(
                                !blocked
                                    && !recovering.contains_key(session_id)
                                    && !provider_starting.contains_key(session_id),
                                "卡片正在恢复或切换环境，请稍后重试"
                            );
                            ensure!(
                                stored.kind == "claude-code"
                                    && owner
                                        .claude_binding(session_id)?
                                        .is_some_and(|b| b.id == *binding_id
                                            && b.restore_state == "failed"
                                            && b.metadata["restoreIssue"] == *issue),
                                "卡片状态已变化，请重新选择账号"
                            );
                            let (reply, rx) = mpsc::channel();
                            role_requests.send(RoleAssignmentsRequest::Recover(
                                role.clone(),
                                target.clone(),
                                reply,
                            ))?;
                            rx.recv()?
                                .map_err(|_| anyhow!("档位表保存失败，原设置已保留，请重试"))?;
                            Ok(())
                        })();
                        if let Err(error) = result {
                            quota_applies.remove(session_id);
                            quota_replies.push((
                                "applyClaudeQuotaRecoveryResult",
                                request_id,
                                Err(error),
                            ));
                            continue;
                        }
                    }
                    if codex
                        && !fresh
                        && !blocked
                        && let Some(binding) = owner
                            .codex_binding(session_id)?
                            .filter(|binding| binding.restore_state == "failed")
                    {
                        let id = &binding.provider_session_id;
                        if let Err(error) = owner
                            .ensure_codex_catalog_available(session_id, id)
                            .and_then(|_| {
                                ensure_codex_catalog_not_pending(&catalog_loads, session_id, id)
                            })
                        {
                            provider_identity_events.push(json!({
                                "result": "rejected", "provider": "codex", "sessionId": session_id,
                                "reason": "catalog-identity-occupied", "error": error.to_string(),
                            }));
                            continue;
                        }
                    }
                    let workspace_id = if let Command::CommitClaudeQuotaRecovery {
                        request_id,
                        ..
                    } = command
                    {
                        let workspace = owner.session_workspace(session_id);
                        let Some(workspace_id) = quota_retry_workspace(
                            session_id,
                            request_id,
                            workspace,
                            || owner.change_claude_restore(session_id, change),
                            &mut quota_applies,
                            &mut quota_replies,
                        ) else {
                            continue;
                        };
                        workspace_id
                    } else {
                        let accepted = if blocked {
                            false
                        } else if codex {
                            owner.change_codex_restore(session_id, change)?
                        } else if antigravity {
                            owner.change_antigravity_restore(session_id, change)?
                        } else if stored.kind == "dsh" {
                            owner.change_dsh_restore(session_id, change)?
                        } else {
                            stored.kind == "claude-code"
                                && owner.change_claude_restore(session_id, change)?
                        };
                        if !accepted {
                            if codex {
                                provider_identity_events.push(json!({
                                    "result": "rejected", "provider": "codex", "sessionId": session_id,
                                    "reason": "restore-action-not-available", "error": codex_resume::action_error(fresh),
                                }));
                            }
                            continue;
                        }
                        let Some(workspace_id) = owner.session_workspace(session_id)? else {
                            continue;
                        };
                        workspace_id
                    };
                    failed_launches.remove(session_id);
                    sessions.remove(session_id);
                    dirty.remove(session_id);
                    sequence.remove(session_id);
                    scroll_requests.remove(session_id);
                    views.remove(session_id);
                    frame_delivery.remove(session_id);
                    pending_input.retain(|input| input.session_id != *session_id);
                    operations.retain(|(id, _, _)| id != session_id);
                    searches.retain(|(id, _, _)| id != session_id);
                    copies.retain(|(_, id, _, _)| id != session_id);
                    if codex || antigravity {
                        // Retire immediately, then let the shared queue wait for
                        // the old worker's exit before it launches a new run.
                        owner.retire_sessions(std::slice::from_ref(session_id));
                        send.send_blocking(Event::Recovery {
                            session_id: session_id.clone(),
                            state: RecoveryState::Restoring,
                            history_gap: None,
                        })?;
                    }
                    if let Command::CommitClaudeQuotaRecovery {
                        request_id,
                        ref role,
                        ref target,
                        ..
                    } = command
                    {
                        quota_retry_results.insert(
                            session_id.clone(),
                            (request_id, role.clone(), target.clone()),
                        );
                    }
                    checks.request(owner, &workspace_id)?;
                    launch_retries.insert(
                        session_id.clone(),
                        LaunchRetry {
                            activity: LaunchActivity::Record,
                            workspace_id,
                            recovering: matches!(change, ClaudeRestore::Retry),
                            validated: false,
                            fresh_codex: codex && fresh,
                            claude_rebuild: None,
                        },
                    );
                    continue;
                }
                Command::RestoreSessionEnvironment { .. }
                | Command::LocateSessionEnvironment { .. }
                | Command::HandoffSessionEnvironment { .. } => {
                    let request = EnvironmentChangeRequest::from_command(&command).unwrap();
                    let id = &request.session_id;
                    if environment_changes.contains_key(id)
                        || pending_launch.contains(id)
                        || recovering.contains_key(id)
                        || launch_retries.contains_key(id)
                        || owner.shell_worker_is_retiring(id)
                        || permission_changes.contains_key(id)
                        || shell_promotions.contains_key(id)
                        || shell_submissions.contains_key(id)
                        || catalog_card_busy(&catalog_loads, id)
                        || provider_starting.contains_key(id)
                    {
                        send.send_blocking(request.reply(EnvironmentChangeResult::rejected(
                            "environment-transition-in-progress",
                        )))?;
                        continue;
                    }
                    let session_id = id.clone();
                    match request.begin(owner) {
                        Ok(Ok(change)) => {
                            environment_changes.insert(session_id, change);
                            graph_dirty = true;
                        }
                        Ok(Err(result)) => send.send_blocking(request.reply(result))?,
                        Err(error) => {
                            send.send_blocking(request.reply(EnvironmentChangeResult::rejected(
                                environment_runtime::change_failure(request.kind, &error),
                            )))?
                        }
                    }
                    continue;
                }
                Command::RetryRecovery { ref session_id }
                | Command::RestartSession { ref session_id } => {
                    let rebuilding = matches!(command, Command::RetryRecovery { .. });
                    let codex = owner
                        .session(session_id)?
                        .is_some_and(|session| session.kind == "codex");
                    if environment_changes.contains_key(session_id)
                        || catalog_card_busy(&catalog_loads, session_id)
                        || permission_changes.contains_key(session_id)
                        || shell_promotions.contains_key(session_id)
                        || launch_retries.contains_key(session_id)
                        || owner
                            .claude_binding(session_id)?
                            .is_some_and(|binding| binding.restore_state == "failed")
                    {
                        continue;
                    }
                    let parked = rebuilding && startup_deferred.contains(session_id);
                    if parked && !foreground_sessions.contains(session_id) {
                        continue;
                    }
                    let failed = failed_launches.get(session_id);
                    if codex
                        && (owner
                            .codex_binding(session_id)?
                            .is_some_and(|binding| binding.restore_state == "failed")
                            || (!parked && matches!(failed, Some(RecoveryState::Failed(_)))))
                    {
                        continue;
                    }
                    let state = if rebuilding {
                        if !parked && !matches!(failed, Some(RecoveryState::Failed(_))) {
                            continue;
                        }
                        RecoveryState::Restoring
                    } else {
                        let reason = match failed {
                            Some(RecoveryState::StartFailed(reason)) => Some(reason),
                            Some(_) => continue,
                            None => None,
                        };
                        if !foreground_sessions.contains(session_id)
                            || pending_launch.contains(session_id)
                            || recovering.contains_key(session_id)
                            || !owner.can_restart_session(session_id, reason.is_some())?
                        {
                            continue;
                        }
                        RecoveryState::Restarting(reason.cloned().unwrap_or_default())
                    };
                    let Some(workspace_id) = owner.session_workspace(session_id)? else {
                        continue;
                    };
                    let fresh_codex = codex && owner.prepare_fresh_codex_start(session_id)?;
                    let recovering = rebuilding
                        && !fresh_codex
                        && !owner.unbound_provider_can_start_fresh(session_id, "antigravity")?;
                    startup_deferred.remove(session_id);
                    send.send_blocking(Event::Recovery {
                        session_id: session_id.clone(),
                        state,
                        history_gap: None,
                    })?;
                    match checks.request(owner, &workspace_id) {
                        Ok(()) => {
                            if !rebuilding {
                                shell_submissions.remove(session_id);
                                deferred_recovery.remove(session_id);
                                sessions.remove(session_id);
                                dirty.remove(session_id);
                                sequence.remove(session_id);
                                scroll_requests.remove(session_id);
                                views.remove(session_id);
                                frame_delivery.remove(session_id);
                                pending_input.retain(|input| input.session_id != *session_id);
                                operations.retain(|(id, _, _)| id != session_id);
                                searches.retain(|(id, _, _)| id != session_id);
                                copies.retain(|(_, id, _, _)| id != session_id);
                            }
                            launch_retries.insert(
                                session_id.clone(),
                                LaunchRetry {
                                    activity: LaunchActivity::Record,
                                    workspace_id,
                                    validated: false,
                                    recovering,
                                    fresh_codex,
                                    claude_rebuild: None,
                                },
                            );
                        }
                        Err(error) => {
                            claude_launch_targets.remove(session_id);
                            let failure = report_launch_failure(
                                send,
                                session_id,
                                recovering,
                                format!("{error:#}"),
                            )?;
                            failed_launches.insert(session_id.clone(), failure);
                        }
                    }
                    continue;
                }
                Command::RetryStorage { session_id } => {
                    if !sessions.contains(&session_id) {
                        continue;
                    }
                    // A failed retry re-emits the scoped fault with the current
                    // retained byte count. A successful retry emits Recovered.
                    if let Err(error) =
                        owner.send(&session_id, WorkerCommand::RetryStorage { reply })
                    {
                        send.send_blocking(Event::Diagnostic(format!("{error:#}")))?;
                    }
                    continue;
                }
                Command::EndStorage { session_id } => {
                    if let Err(error) = owner.send(&session_id, WorkerCommand::EndStorage) {
                        send.send_blocking(Event::StorageEndResult {
                            session_id,
                            result: Err(format!("{error:#}")),
                        })?;
                    }
                    continue;
                }
                Command::PutGeometry { sequence, update } => {
                    let error = owner
                        .put_geometry(&update)
                        .err()
                        .map(|error| format!("{error:#}"));
                    send.send_blocking(Event::GeometryResult {
                        sequence,
                        update,
                        error,
                    })?;
                    continue;
                }
                Command::SetCardDynamicSort {
                    request_id,
                    enabled,
                } => {
                    let result = owner.set_card_dynamic_sort(enabled);
                    graph_dirty |= result.is_ok() && scene_id.is_some();
                    let (enabled, error) = match result {
                        Ok(saved) => (saved, None),
                        Err(error) => (enabled, Some(format!("{error:#}"))),
                    };
                    send.send_blocking(Event::CardDynamicSortResult {
                        request_id,
                        enabled,
                        error,
                    })?;
                    continue;
                }
                Command::AnswerAgentFolder { token, approve } => {
                    if owner.answer_ag_folder(&token, approve).is_err() && approve {
                        send.send_blocking(Event::AgentFolderResult { confirmed: false })?;
                    }
                    continue;
                }
                Command::SetAgentView { mode } => {
                    let mut host_busy: HashSet<String> = environment_changes
                        .keys()
                        .chain(permission_changes.keys())
                        .chain(shell_promotions.keys())
                        .chain(shell_submissions.keys())
                        .chain(provider_starting.keys())
                        .cloned()
                        .collect();
                    for (id, load) in &catalog_loads {
                        host_busy.insert(id.clone());
                        if let Some(source) = &load.takeover_from {
                            host_busy.insert(source.clone());
                        }
                    }
                    // Include scheduled canvases even before their first Inspect.
                    let scheduled = pending_launch
                        .iter()
                        .filter(|_| launch_validated)
                        .chain(launch_retries.iter().filter_map(|(id, retry)| {
                            retry.validated.then_some(id)
                        }))
                        .chain(recovering.keys())
                        .map(|id| (id.clone(), RecoveryState::Restoring))
                        .chain(failed_launches.iter().map(|(id, state)| (id.clone(), state.clone())))
                        .collect();
                    let result =
                        owner.begin_agent_view_change_with_busy(&data_root, mode, &scheduled, &host_busy);
                    if let Err(error) = result {
                        send.send_blocking(Event::AgentViewResult {
                            mode,
                            folder: None,
                            error: Some(error.to_string()),
                        })?;
                    }
                    continue;
                }
                Command::SetCardSortMode { request_id, mode } => {
                    let result = owner.set_card_sort_mode(mode);
                    graph_dirty |= result.is_ok() && scene_id.is_some();
                    let (mode, error) = match result {
                        Ok(saved) => (saved, None),
                        Err(error) => (mode, Some(format!("{error:#}"))),
                    };
                    let event = Event::CardSortModeResult {
                        request_id,
                        mode,
                        error,
                    };
                    if navigation_publications.is_empty() {
                        send.send_blocking(event)?;
                    } else {
                        // Earlier navigation snapshots still carry the old preference.
                        navigation_publications.push_back((Vec::new(), false, event));
                    }
                    continue;
                }
                Command::ReorderSessionCards {
                    scene_id: target_scene,
                    parent_session_id,
                    ordered_session_ids,
                } => {
                    match owner.reorder_session_cards(
                        target_scene,
                        parent_session_id,
                        ordered_session_ids,
                        window_id,
                    ) {
                        Ok(()) => graph_dirty = true,
                        Err(error) => {
                            send.send_blocking(Event::Diagnostic(format!("{error:#}")))?
                        }
                    }
                    continue;
                }
                Command::SetSessionCardWidth {
                    scene_id: target_scene,
                    session_id,
                    custom_width,
                } => {
                    match owner.set_session_card_width(
                        target_scene,
                        session_id,
                        custom_width,
                        window_id,
                    ) {
                        Ok(()) => graph_dirty = true,
                        Err(error) => {
                            send.send_blocking(Event::Diagnostic(format!("{error:#}")))?
                        }
                    }
                    continue;
                }
                Command::PreviewSceneClose { scene_id } => {
                    let event = match owner.scene_close_preview(window_id, &scene_id) {
                        Ok((graph, is_last)) => Event::SceneClosePreview {
                            scene_id,
                            graph,
                            is_last,
                        },
                        Err(error) => Event::NavigationFailed {
                            message: format!("{error:#}"),
                            attempted_focus: None,
                        },
                    };
                    if navigation_publications.is_empty() {
                        send.send_blocking(event)?;
                    } else {
                        navigation_publications.push_back((Vec::new(), false, event));
                    }
                    continue;
                }
                Command::Refresh => {
                    dirty.extend(sessions.iter().cloned());
                    for id in &sessions {
                        frame_delivery.entry(id.clone()).or_default().viewport_dirty = true;
                    }
                    let graph =
                        active_graph(owner, scene_id.as_deref(), window_id, &startup_deferred)?;
                    pending_launch = unstarted_sessions(owner, &graph, &sessions)?;
                    pending_launch.retain(|id| {
                        !startup_deferred.contains(id)
                            && !failed_launches.contains_key(id)
                            && !launch_retries.contains_key(id)
                            && !catalog_card_busy(&catalog_loads, id)
                            && !permission_changes.contains_key(id)
                            && !shell_promotions.contains_key(id)
                    });
                    foreground_sessions = launchable_ids(&graph).map(str::to_owned).collect();
                    if let Some(workspace_id) = &active_workspace {
                        checks.request(owner, workspace_id)?;
                        launch_validated = false;
                    }
                    if navigation_publications.is_empty() {
                        send.send_blocking(Event::Graph(graph))?;
                    } else {
                        graph_dirty = true;
                    }
                    continue;
                }
                Command::CreateWorkspace { .. }
                | Command::SelectWorkspace { .. }
                | Command::RelinkWorkspace { .. }
                | Command::SetWorkspacePinned { .. }
                | Command::ReorderPinnedWorkspace { .. }
                | Command::RemoveWorkspace { .. }
                | Command::CreateTask { .. }
                | Command::SelectTask { .. }
                | Command::RenameTask { .. }
                | Command::SetTaskPinned { .. }
                | Command::ReorderPinnedTask { .. }
                | Command::DeleteTask { .. }
                | Command::CreateCanvas { .. }
                | Command::CreateShellSibling { .. }
                | Command::CreatePrimarySessionSibling { .. }
                | Command::ReconfigureEmptyCard { .. }
                | Command::StartFreshConversationInSameDir { .. }
                | Command::CreateAgentSibling { .. }
                | Command::ForkSession { .. }
                | Command::RetryFork { .. }
                | Command::SelectScene { .. }
                | Command::RenameScene { .. }
                | Command::ReorderScene { .. }
                | Command::CloseScene { .. }
                | Command::CloseSessionCard { .. }
                | Command::RemoveSessionBranch { .. }
                | Command::FocusSession { .. }
                | Command::FocusSessionCard { .. } => unreachable!("navigation handled above"),
                #[cfg(all(test, target_os = "macos"))]
                Command::TestPause { paused, resume } => {
                    paused.send(())?;
                    resume.recv_timeout(Duration::from_secs(8))?;
                    continue;
                }
                #[cfg(all(test, target_os = "macos"))]
                Command::TestPauseShellWorker {
                    session_id,
                    paused,
                    resume,
                } => {
                    owner.send(&session_id, WorkerCommand::TestPause { paused, resume })?;
                    continue;
                }
                Command::ListDshSessions { .. }
                | Command::GetDshSession { .. }
                | Command::SearchDshSession { .. }
                | Command::ListAntigravitySessions { .. }
                | Command::GetAntigravitySession { .. }
                | Command::SearchAntigravitySession { .. }
                | Command::GetEnvironmentDiagnostics { .. }
                | Command::CheckGitRepo { .. }
                | Command::GitStatusDetail { .. }
                | Command::GitCheckout { .. }
                | Command::GitCreateBranch { .. }
                | Command::GitCommit { .. }
                | Command::GitPush { .. }
                | Command::GitWorktreeCreate { .. }
                | Command::GitWorktreeRemove { .. }
                | Command::GetEgressStatus { .. }
                | Command::RecheckEgress { .. }
                | Command::SetEgressExemption { .. }
                | Command::SetEgressRuleMode { .. }
                | Command::SetEgressProtectionEnabled { .. }
                | Command::AcceptEgressBaseline { .. }
                | Command::GetBrowserDiagnostics { .. }
                | Command::EvaluateExternalLink { .. }
                | Command::GetUpdateStatus { .. }
                | Command::CheckForUpdate { .. }
                | Command::DownloadUpdate { .. }
                | Command::InstallUpdate { .. }
                | Command::RunRetentionCleanup { .. }
                | Command::GetAccountSummary { .. }
                | Command::GetClaudeAccounts { .. }
                | Command::ClaudeAccountCommand { .. }
                | Command::GetCodexAccounts { .. }
                | Command::CodexAccountCommand { .. }
                | Command::GetAgyAccount { .. }
                | Command::AgyAccountCommand { .. }
                | Command::GetAgentHud { .. }
                | Command::GetSessionHandoffBrief { .. }
                | Command::GetSessionHandoffPreview { .. }
                | Command::GetHandoffCapabilities { .. }
                | Command::SubmitHandoffPreview { .. }
                | Command::RescueSessionWithHandoff { .. } => {
                    unreachable!("Runtime wiring command handled above")
                }
                #[cfg(all(test, target_os = "macos"))]
                Command::TestFreezeShellWrites {
                    session_id,
                    frozen,
                    reply,
                } => {
                    owner.send(
                        &session_id,
                        WorkerCommand::SetEgressFrozen { frozen, reply },
                    )?;
                    continue;
                }
                #[cfg(all(test, target_os = "macos"))]
                Command::TestFailPromotionClear { session_id } => {
                    owner.send(&session_id, WorkerCommand::TestFailPromotionClear)?;
                    continue;
                }
                Command::Shutdown => {
                    break 'running shutdown_requested.get() == Some(&true);
                }
            };
            let viewport_changed = matches!(
                request,
                WorkerCommand::ScrollTo { .. }
                    | WorkerCommand::Scroll { .. }
                    | WorkerCommand::ScrollSelection { .. }
                    | WorkerCommand::Select { .. }
                    | WorkerCommand::ClearSearch { .. }
            );
            if let Err(error) = owner.send(&session_id, request) {
                send.send_blocking(Event::Diagnostic(format!("{error:#}")))?;
                continue;
            }
            // SelectedView enters the same worker queue after the viewport command.
            if viewport_changed {
                frame_delivery
                    .entry(session_id.clone())
                    .or_default()
                    .viewport_dirty = true;
                dirty.insert(session_id.clone());
            }
            // A frame acknowledgement can arrive in the same batch as a model
            // switch. Only queued input needs to finish before retiring the PTY.
            let kind = if refresh && !viewport_changed {
                WorkerOperationKind::Refresh
            } else {
                WorkerOperationKind::NoRefresh
            };
            operations.push((session_id, result, kind));
        }
        // Revalidate a selected card after the background read, after any queued
        // navigation/close commands have had a chance to change its authority.
        let stopped_loads: Vec<_> = catalog_loads
            .values_mut()
            .filter_map(|load| {
                let stopped = match load.stopping.as_ref()?.completion.try_recv() {
                    Ok(result) => result,
                    Err(mpsc::TryRecvError::Empty) => return None,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        Err(anyhow!("Shell worker did not report its retirement"))
                    }
                };
                let stopping = load.stopping.take().unwrap();
                Some((stopping.selection, Some((stopping.source, stopped))))
            })
            .collect();
        for (reply, stopped) in stopped_loads
            .into_iter()
            .chain(catalog_replies.try_iter().map(|reply| (reply, None)))
        {
            let (cwd, target, result) = match reply {
                CatalogReply::Detail(result) => {
                    catalog_details.push(result);
                    continue;
                }
                CatalogReply::Project { list, mut result } => {
                    if list {
                        annotate_project_catalog_owners(owner, &catalog_loads, &mut result);
                        owner.mark_text_imports(&mut result);
                        catalog_lists.push(result);
                    } else {
                        catalog_details.push(result);
                    }
                    continue;
                }
                CatalogReply::Recent(event) => {
                    send.send_blocking(event)?;
                    continue;
                }
                CatalogReply::Index { cwd, result } => {
                    let result = result.and_then(|mut catalog| {
                        let mut titles = owner
                            .provider_session_manual_titles("claude-code")
                            .map_err(|_| "Could not read manual Claude Code session titles")?;
                        let ids: Vec<_> = catalog
                            .entries
                            .iter()
                            .map(|entry| entry.provider_session_id.as_str())
                            .collect();
                        let mut owners = owner
                            .catalog_binding_owners("claude-code", &ids)
                            .map_err(|_| "Could not read provider session bindings")?;
                        for entry in &mut catalog.entries {
                            entry.loaded_by = owners.remove(&entry.provider_session_id);
                            if let Some(title) = titles.remove(&entry.provider_session_id) {
                                entry.title = title;
                            }
                        }
                        Ok(catalog)
                    });
                    let mut list = match result {
                        Ok(catalog) => json!({
                            "cwd": cwd, "projectRoot": catalog.project_root, "sessions": catalog.entries
                        }),
                        Err(error) => json!({"cwd": cwd, "error": error}),
                    };
                    owner.mark_text_imports(&mut list);
                    catalog_lists.push(list);
                    continue;
                }
                CatalogReply::CodexList {
                    request_id,
                    cwd,
                    result,
                } => {
                    let result = result.and_then(|mut page| {
                        let ids: Vec<_> = page
                            .items
                            .iter()
                            .map(|entry| entry.provider_session_id.as_str())
                            .collect();
                        let mut owners = owner
                            .catalog_binding_owners("codex", &ids)
                            .map_err(|_| "无法读取 Codex 会话占用状态")?;
                        for (session_id, load) in &catalog_loads {
                            if load.provider == "codex"
                                && ids.contains(&load.provider_session_id.as_str())
                                && let Some(session) = owner
                                    .session(session_id)
                                    .map_err(|_| "无法读取 Codex 会话占用状态")?
                            {
                                owners
                                    .entry(load.provider_session_id.clone())
                                    .or_insert_with(
                                        || json!({"sessionId": session_id, "title": session.title}),
                                    );
                            }
                        }
                        for entry in &mut page.items {
                            entry.loaded_by = owners.remove(&entry.provider_session_id);
                        }
                        let mut result = json!(page.window);
                        result["sessions"] = json!(page.items);
                        Ok(result)
                    });
                    catalog_lists.push(codex_catalog_result(request_id, &cwd, result));
                    continue;
                }
                CatalogReply::Load {
                    cwd,
                    target,
                    result,
                } => (cwd, target, result),
            };
            let CatalogLoadTarget {
                provider,
                scene_id: requested_scene,
                session_id,
                provider_session_id,
            } = target;
            let Some(load) = catalog_loads.get_mut(&session_id).filter(|load| {
                load.provider == provider && load.provider_session_id == provider_session_id
            }) else {
                // The navigation command already rejected and disposed this load.
                continue;
            };
            let target_stop = stopped.as_ref().is_some_and(|(source, _)| !source);
            let attempt = (|| -> Result<Option<(String, i64)>> {
                if let Some((source, result)) = stopped {
                    result?;
                    if source {
                        load.source_stopped = true;
                    } else {
                        load.target_stopped = true;
                    }
                }
                anyhow::ensure!(
                    scene_id.as_ref() == Some(&requested_scene)
                        && foreground_sessions.contains(&session_id),
                    "Card is no longer available in this scene"
                );
                anyhow::ensure!(
                    !pending_launch.contains(&session_id)
                        && !recovering.contains_key(&session_id)
                        && !launch_retries.contains_key(&session_id)
                        && !environment_changes.contains_key(&session_id)
                        && !owner.waiting_for_provider_restore(&session_id),
                    "Card already has a running or starting process"
                );
                let entry = result.map_err(|error| anyhow!(error))?;
                let source = entry.source_cwd.as_str();
                let source_cwd = (source != cwd
                    && std::fs::canonicalize(&cwd).ok().as_deref() != Some(Path::new(source)))
                .then_some(source);
                if let Some(source) = source_cwd {
                    ensure!(
                        Path::new(source).is_dir(),
                        "The conversation's original directory is no longer available"
                    );
                }
                anyhow::ensure!(
                    owner.session(&session_id)?.is_some_and(|session| {
                        session.archived_at.is_none() && session.cwd == cwd
                    }),
                    "Card is no longer available in this working directory"
                );
                if provider == "codex" {
                    owner.ensure_codex_catalog_available(&session_id, &provider_session_id)?;
                }
                if provider == "claude-code" {
                    let source = owner.claude_catalog_source(
                        &requested_scene,
                        &session_id,
                        &provider_session_id,
                        load.takeover_from.as_deref(),
                    )?;
                    if source.is_some() {
                        let source = load
                            .takeover_from
                            .as_deref()
                            .expect("confirmed source card");
                        anyhow::ensure!(
                            !pending_launch.contains(source)
                                && !recovering.contains_key(source)
                                && !launch_retries.contains_key(source)
                                && !permission_changes.contains_key(source)
                                && !shell_promotions.contains_key(source)
                                && !environment_changes.contains_key(source)
                                && !owner.waiting_for_provider_restore(source),
                            "The source card is already stopping or recovering"
                        );
                        owner.retry_catalog_exit(source)?;
                        if !owner.can_launch_provider(source) {
                            anyhow::ensure!(
                                !load.source_stopped && owner.can_replace_catalog_run(source),
                                "The source card could not be stopped"
                            );
                            let completion = owner.stop_for_catalog_load(source)?;
                            load.stopping = Some(CatalogStop {
                                selection: CatalogReply::Load {
                                    cwd,
                                    target: CatalogLoadTarget {
                                        provider,
                                        scene_id: requested_scene,
                                        session_id: session_id.clone(),
                                        provider_session_id: provider_session_id.clone(),
                                    },
                                    result: Ok(entry),
                                },
                                completion,
                                source: true,
                            });
                            return Ok(None);
                        }
                    }
                }
                owner.retry_catalog_exit(&session_id)?;
                if !owner.can_launch_provider(&session_id) {
                    anyhow::ensure!(
                        !load.target_stopped,
                        "Card already has a running or starting process"
                    );
                    let completion = owner.stop_for_catalog_load(&session_id)?;
                    load.stopping = Some(CatalogStop {
                        selection: CatalogReply::Load {
                            cwd,
                            target: CatalogLoadTarget {
                                provider,
                                scene_id: requested_scene,
                                session_id: session_id.clone(),
                                provider_session_id: provider_session_id.clone(),
                            },
                            result: Ok(entry),
                        },
                        completion,
                        source: false,
                    });
                    return Ok(None);
                }
                let workspace_id = owner
                    .session_workspace(&session_id)?
                    .context("Card is no longer available")?;
                checks.request(owner, &workspace_id)?;
                let revision = owner.load_provider_catalog_binding(
                    &ClaudeCatalogLoad {
                        binding_id: &id(),
                        session_id: &session_id,
                        scene_id: &requested_scene,
                        cwd: &cwd,
                        provider_session_id: &entry.provider_session_id,
                        title: &entry.title,
                        model: entry.model.as_deref(),
                        permission_mode: &entry.permission_mode,
                    },
                    provider,
                    entry.completed_turn,
                    (source_cwd.is_some()
                        || (provider == "claude-code"
                            && (load.takeover_from.is_some() || load.target_stopped)))
                        .then_some(CatalogReplacement {
                            takeover_from: load.takeover_from.as_deref(),
                            source_cwd,
                        }),
                )?;
                Ok(Some((workspace_id, revision)))
            })();
            if !matches!(attempt, Ok(None)) && !load.antigravity_requests.is_empty() {
                let projection =
                    active_graph(owner, scene_id.as_deref(), window_id, &startup_deferred)?;
                for request_id in std::mem::take(&mut load.antigravity_requests) {
                    let result = match &attempt {
                        Ok(_) => Ok(json!({
                            "sessionId": session_id, "providerSessionId": provider_session_id, "status": "restoring",
                        })),
                        Err(error) => Err(anyhow!("{error:#}")),
                    };
                    send.send_blocking(with_graph_projection(
                        wiring_result("antigravitySessionLoadResult", request_id, result),
                        projection.clone(),
                    ))?;
                }
            }
            match attempt {
                Ok(None) if load.stopping.as_ref().is_some_and(|stop| stop.source) => {}
                Ok(launch) => {
                    failed_launches.remove(&session_id);
                    deferred_recovery.remove(&session_id);
                    sessions.remove(&session_id);
                    dirty.remove(&session_id);
                    sequence.remove(&session_id);
                    scroll_requests.remove(&session_id);
                    views.remove(&session_id);
                    frame_delivery.remove(&session_id);
                    pending_input.retain(|input| input.session_id != session_id);
                    operations.retain(|(id, _, _)| id != &session_id);
                    searches.retain(|(id, _, _)| id != &session_id);
                    copies.retain(|(_, id, _, _)| id != &session_id);
                    if let Some((workspace_id, revision)) = launch {
                        claude_launch_targets.remove(&session_id);
                        load.spawn_revision = Some(revision);
                        launch_retries.insert(
                            session_id,
                            LaunchRetry {
                                activity: LaunchActivity::Record,
                                workspace_id,
                                recovering: true,
                                validated: false,
                                fresh_codex: false,
                                claude_rebuild: None,
                            },
                        );
                    }
                }
                Err(error) => {
                    if target_stop || load.target_stopped {
                        claude_launch_targets.remove(&session_id);
                        let failure =
                            report_launch_failure(send, &session_id, true, error.to_string())?;
                        failed_launches.insert(session_id.clone(), failure);
                    }
                    catalog_loads.remove(&session_id);
                    catalog_load_errors.push(catalog_load_error(
                        &session_id,
                        &provider_session_id,
                        &error,
                    ));
                }
            }
        }
        for id in owner.reserved_terminals() {
            if !shell_promotions.contains_key(&id)
                && let Err(error) = owner.advance_terminal_reservation(&data_root, &id)
            {
                let _ = owner.cancel_terminal_reservation(&data_root, &id);
                // A validated startup retry also bypasses failed_launches.
                // Consume it here just as the regular PTY launch does.
                launch_retries.remove(&id);
                failed_launches.insert(
                    id.clone(),
                    report_launch_failure(send, &id, true, error.to_string())?,
                );
            }
        }
        for session_id in owner.advance_conversation_switches(&data_root, |owner, id, expected| {
            launch_terminal_relaunch(
                owner,
                &options,
                id,
                expected,
                &terminal_layouts,
                &role_requests,
            )
        }) {
            pending_launch.remove(&session_id);
            startup_order.remove(&session_id);
            startup_deferred.remove(&session_id);
            failed_launches.remove(&session_id);
            deferred_recovery.remove(&session_id);
            recovering.remove(&session_id);
            launch_retries.remove(&session_id);
            pending_input.retain(|input| input.session_id != session_id);
            sequence.remove(&session_id);
            views.remove(&session_id);
            scroll_requests.remove(&session_id);
            frame_delivery.remove(&session_id);
            sessions.insert(session_id.clone());
            dirty.insert(session_id.clone());
            graph_dirty = true;
            send.send_blocking(Event::Recovery {
                history_gap: owner.recovery_history_gap(&session_id),
                session_id,
                state: RecoveryState::Ready,
            })?;
        }
        if let Some((mode, error)) = owner.finish_agent_view_change(&data_root) {
            let folder = if mode == ConversationMode::Terminal && error.is_some() {
                owner.pending_ag_folder()
            } else {
                None
            };
            send.send_blocking(Event::AgentViewResult { mode, error, folder })?;
        }
        if let Some(confirmed) = owner.poll_ag_folder() {
            send.send_blocking(Event::AgentFolderResult { confirmed })?;
        }
        for event in owner.poll(Duration::from_millis(4))? {
            match event {
                OwnerEvent::Conversation { card_id, update } => {
                    if owner.starting_agent_terminal(&card_id) {
                        continue;
                    }
                    if matches!(
                        &update,
                        crate::protocol::ConversationUpdate::SwitchStarted
                            | crate::protocol::ConversationUpdate::Mode(
                                crate::owner::ConversationMode::Conversation
                            )
                    ) {
                        pending_launch.remove(&card_id);
                        startup_order.remove(&card_id);
                        startup_deferred.remove(&card_id);
                        failed_launches.remove(&card_id);
                        deferred_recovery.remove(&card_id);
                        recovering.remove(&card_id);
                        launch_retries.remove(&card_id);
                        pending_input.retain(|input| input.session_id != card_id);
                        sessions.remove(&card_id);
                        dirty.remove(&card_id);
                        sequence.remove(&card_id);
                        views.remove(&card_id);
                        scroll_requests.remove(&card_id);
                        frame_delivery.remove(&card_id);
                        operations.retain(|(id, _, _)| id != &card_id);
                        searches.retain(|(id, _, _)| id != &card_id);
                        copies.retain(|(_, id, _, _)| id != &card_id);
                    }
                    send.send_blocking(Event::Conversation { card_id, update })?;
                }
                OwnerEvent::Domain(mut commit) => {
                    graph_dirty = true;
                    let metadata = &commit.result["metadata"];
                    if commit.result["provider"] == "claude-code"
                        && (metadata["modelSelection"] == "exact"
                            || metadata["assignedRole"].is_string())
                        && let Some(id) = commit.result["sessionId"].as_str()
                        && let Some(target) = claude_launch_targets.get_mut(id)
                    {
                        for key in [
                            "providerConfigId",
                            "model",
                            "assignedRole",
                            "effort",
                            "modelSelection",
                        ] {
                            target[key] = metadata[key].clone();
                        }
                    }
                    // The persisted exit arrives even when terminal delivery is paused.
                    // Keep the target during intentional retirement for permission changes.
                    if commit.result["profile"] == "claude-code"
                        && commit.result["status"] == "exited"
                        && (commit.result["exitCode"]
                            .as_i64()
                            .is_some_and(|code| code != 0)
                            || commit.result["signal"]
                                .as_i64()
                                .is_some_and(|signal| signal != 0))
                        && let Some(id) = commit.result["sessionId"].as_str()
                        && claude_launch_targets.contains_key(id)
                        && !permission_changes.contains_key(id)
                        && !catalog_loads.contains_key(id)
                        && owner
                            .claude_binding(id)?
                            .is_none_or(|binding| !binding.resumable)
                    {
                        claude_launch_targets.remove(id);
                    }
                    if !commit.replayed
                        && let Some(notification) = commit
                            .result
                            .as_object_mut()
                            .and_then(|result| result.remove("agentNotification"))
                    {
                        agent_notifications.push(notification);
                    }
                }
                OwnerEvent::ProviderIdentity(result) => {
                    if let Some(change) = result["sessionId"]
                        .as_str()
                        .and_then(|id| permission_changes.get_mut(id))
                    {
                        change.observe_identity(&result);
                    }
                    if matches!(
                        result["result"].as_str(),
                        Some("confirmed" | "restore-failed")
                    ) && let Some(session_id) = result["sessionId"].as_str()
                        && catalog_loads.get(session_id).is_some_and(|load| {
                            load.spawn_revision.is_some()
                                && load.spawn_revision == result["spawnRevision"].as_i64()
                                && result["providerSessionId"] == load.provider_session_id
                                && result["provider"] == load.provider
                        })
                    {
                        let load = catalog_loads
                            .get_mut(session_id)
                            .expect("checked catalog load");
                        if result["result"] == "restore-failed"
                            && load.takeover_from.is_some()
                            && !owner.can_launch_provider(session_id)
                        {
                            // Ownership rolled back, but retain the source
                            // reservation until the failed worker is reaped.
                            load.failed_target_retiring = true;
                        } else {
                            catalog_loads.remove(session_id);
                        }
                    }
                    if matches!(
                        result["result"].as_str(),
                        Some("restore-failed" | "fork-failed")
                    ) && let (Some(id), Some(error)) = (
                        result["sessionId"].as_str(),
                        result["restoreError"]
                            .as_str()
                            .or_else(|| result["forkError"].as_str()),
                    ) {
                        claude_launch_targets.remove(id);
                        pending_input.retain(|input| input.session_id != id);
                        let switching = permission_changes
                            .get(id)
                            .is_some_and(|c| c.switch.is_some());
                        if !switching {
                            failed_launches
                                .insert(id.to_owned(), RecoveryState::Failed(error.to_owned()));
                        }
                        if result.get("runId").is_some() {
                            sessions.remove(id);
                            dirty.remove(id);
                            // A retry starts with a fresh PTY output credit window.
                            sequence.remove(id);
                            views.remove(id);
                            scroll_requests.remove(id);
                            frame_delivery.remove(id);
                            operations.retain(|(session, _, _)| session != id);
                            searches.retain(|(session, _, _)| session != id);
                            copies.retain(|(_, session, _, _)| session != id);
                            if !switching && !environment_changes.contains_key(id) {
                                send.send_blocking(Event::Recovery {
                                    session_id: id.to_owned(),
                                    state: RecoveryState::Failed(error.to_owned()),
                                    history_gap: None,
                                })?;
                            }
                        }
                    }
                    provider_identity_events.push(result);
                }
                OwnerEvent::ReopenProvider {
                    session_id,
                    rebuild,
                } => {
                    provider_starting.remove(&session_id);
                    sessions.remove(&session_id);
                    dirty.remove(&session_id);
                    sequence.remove(&session_id);
                    scroll_requests.remove(&session_id);
                    views.remove(&session_id);
                    frame_delivery.remove(&session_id);
                    pending_input.retain(|input| input.session_id != session_id);
                    operations.retain(|(id, _, _)| id != &session_id);
                    searches.retain(|(id, _, _)| id != &session_id);
                    copies.retain(|(_, id, _, _)| id != &session_id);
                    if let Some(workspace_id) = owner.session_workspace(&session_id)? {
                        checks.request(owner, &workspace_id)?;
                        launch_retries.insert(
                            session_id,
                            LaunchRetry {
                                activity: rebuild.as_ref().map_or(LaunchActivity::Record, |r| r.activity),
                                workspace_id,
                                recovering: true,
                                validated: false,
                                fresh_codex: false,
                                claude_rebuild: rebuild,
                            },
                        );
                    }
                }
                OwnerEvent::Diagnostic { message, .. } => {
                    send.send_blocking(Event::Diagnostic(message))?
                }
                OwnerEvent::Terminal(event) => {
                    let session_id = event.session_id;
                    if let SessionEvent::StorageEndResult { result, .. } = event.event {
                        send.send_blocking(Event::StorageEndResult { session_id, result })?;
                        continue;
                    }
                    if !sessions.contains(&session_id) {
                        continue;
                    }
                    match event.event {
                        SessionEvent::Output { sequence: next, .. } => {
                            sequence.insert(session_id.clone(), next);
                            dirty.insert(session_id);
                        }
                        // The display credit window accounts for output only;
                        // start/resize/exit records are not acknowledged as bytes.
                        SessionEvent::Started { .. }
                        | SessionEvent::Resized { .. }
                        | SessionEvent::Exited { .. } => {
                            dirty.insert(session_id);
                        }
                        SessionEvent::SearchUpdated { result } => {
                            dirty.insert(session_id.clone());
                            send.send_blocking(Event::SearchResults {
                                session_id,
                                sequence: result.sequence,
                                result: Ok(result),
                            })?;
                        }
                        SessionEvent::ClipboardWrite { text } => {
                            send.send_blocking(Event::ClipboardWrite { session_id, text })?;
                        }
                        SessionEvent::ScreenInvalidated => {
                            dirty.insert(session_id);
                        }
                        SessionEvent::StorageFault {
                            message,
                            retained_bytes,
                            ..
                        } => send.send_blocking(Event::StorageFault {
                            session_id,
                            message,
                            retained_bytes,
                        })?,
                        SessionEvent::StorageRecovered { .. } => {
                            dirty.insert(session_id.clone());
                            send.send_blocking(Event::StorageRecovered { session_id })?;
                        }
                        SessionEvent::Diagnostic { message } => {
                            send.send_blocking(Event::Diagnostic(message))?
                        }
                        _ => {}
                    }
                }
            }
        }
        catalog_loads
            .retain(|id, load| !load.failed_target_retiring || !owner.can_launch_provider(id));
        let mut finished_promotions = Vec::new();
        for (id, promotion) in &mut shell_promotions {
            let progress = promotion.advance(
                owner,
                &options,
                id,
                &terminal_layouts,
                &role_requests,
                &mut claude_launch_targets,
            );
            owner.prepared_memory = None;
            match progress {
                Ok(ShellPromotionProgress::Pending) => continue,
                Ok(ShellPromotionProgress::Attached) => {
                    if promotion.launch.profile == LaunchProfile::Antigravity {
                        antigravity_stagger.record_launch(id.clone(), Instant::now());
                    }
                    sessions.insert(id.clone());
                    dirty.insert(id.clone());
                    graph_dirty = true;
                    continue;
                }
                Ok(ShellPromotionProgress::Ready) => {
                    if matches!(promotion.phase, ShellPromotionPhase::Verifying { .. })
                        && let Some((opening, catalog)) = promotion.memory_hint.take()
                        && let Ok(Some(workspace)) = owner.session_workspace(id)
                    {
                        send.send_blocking(Event::Graph(serde_json::json!({"type":"projectMemoryReady","workspace":workspace,"opening":opening,"catalog":catalog})))?;
                    }
                    sessions.insert(id.clone());
                    dirty.insert(id.clone());
                    pending_input.append(&mut promotion.inputs);
                    retry_pending_input = true;
                    finished_promotions.push(id.clone());
                    graph_dirty = true;
                    continue;
                }
                Ok(ShellPromotionProgress::Conversation) => {
                    // Never replay queued PTY keystrokes into a conversation.
                    pending_input.retain(|input| &input.session_id != id);
                    finished_promotions.push(id.clone());
                }
                Ok(ShellPromotionProgress::Detached) => {}
                Err(error) => {
                    eprintln!("[session.shell-promote-agent:{id}] {error:#}");
                    claude_launch_targets.remove(id);
                    let clearing = matches!(promotion.phase, ShellPromotionPhase::Clearing { .. });
                    if clearing
                        || matches!(
                            promotion.phase,
                            ShellPromotionPhase::RestoringShell(_)
                                | ShellPromotionPhase::RollingBack
                        )
                    {
                        owner.retire_sessions(std::slice::from_ref(id));
                        let message = format!("Shell promotion for {id}: {error:#}");
                        let failure = if clearing {
                            let rebuilding = owner.has_shell_run(id)?;
                            report_session_launch_failure(
                                owner, send, id, rebuilding, false, message,
                            )?
                        } else {
                            report_launch_failure(send, id, true, message)?
                        };
                        failed_launches.insert(id.clone(), failure);
                        pending_input.retain(|input| &input.session_id != id);
                        finished_promotions.push(id.clone());
                    } else {
                        let message = shell_promotion_failure_message(
                            promotion.launch.profile,
                            &error,
                            std::env::var("MATOU_LOCALE").as_deref() == Ok("en"),
                        );
                        if promotion.launch.profile == LaunchProfile::Codex {
                            // Keep the failure attached to the card while the
                            // old Shell is restored. A toast alone disappears
                            // before the user can inspect the recovered card.
                            send.send_blocking(Event::Recovery {
                                session_id: id.clone(),
                                state: RecoveryState::StartFailed(message.clone()),
                                history_gap: None,
                            })?;
                        }
                        send.send_blocking(Event::Diagnostic(message))?;
                        owner.retire_sessions(std::slice::from_ref(id));
                        promotion.phase = ShellPromotionPhase::RollingBack;
                    }
                }
            }
            sessions.remove(id);
            dirty.remove(id);
            sequence.remove(id);
            scroll_requests.remove(id);
            views.remove(id);
            frame_delivery.remove(id);
            operations.retain(|(session_id, _, _)| session_id != id);
            searches.retain(|(session_id, _, _)| session_id != id);
            graph_dirty = true;
        }
        for id in finished_promotions {
            shell_promotions.remove(&id);
        }
        let mut completed_changes = Vec::new();
        for (id, change) in &mut permission_changes {
            let terminal = terminal_layouts
                .get(id)
                .copied()
                .unwrap_or_else(default_terminal_options);
            match change.advance(
                owner,
                &options,
                id,
                terminal,
                &role_requests,
                &mut claude_launch_targets,
                &catalog_loads,
            ) {
                Ok(PermissionProgress::Pending) => {}
                Ok(PermissionProgress::Launched) => {
                    if change.profile == LaunchProfile::Antigravity {
                        antigravity_stagger.record_launch(id.clone(), Instant::now());
                    }
                    sessions.insert(id.clone());
                    dirty.insert(id.clone());
                    graph_dirty = true;
                }
                Ok(PermissionProgress::ConsentPrompt) => {
                    if change.profile == LaunchProfile::Antigravity && let Some(switch)=&change.switch {
                        model_results.push(switch.result(id, "setup"));
                        graph_dirty=true;
                    }
                    // The terminal already knows how to accept keystrokes in Ready.
                    // The host continues to gate which bytes reach the replacement.
                    send.send_blocking(Event::Recovery {
                        session_id: id.clone(),
                        state: RecoveryState::Ready,
                        history_gap: owner.recovery_history_gap(id),
                    })?;
                }
                result => completed_changes.push((id.clone(), result)),
            }
        }
        for (id, result) in completed_changes {
            let mut change = permission_changes
                .remove(&id)
                .expect("completed permission respawn");
            if let Some(switch) = &mut change.switch {
                graph_dirty = true;
                if let Some(binding) = &change.binding && switch.checkpoint.is_some() {
                    if switch.checkpoint == Some(true) && matches!(result, Ok(PermissionProgress::Confirmed)) {
                        agy_auto_failed.remove(&binding.id);
                    } else if switch.request_id == 0 {
                        agy_auto_failed.insert(binding.id.clone());
                    }
                }
                if matches!(result, Ok(PermissionProgress::Confirmed)) {
                    failed_launches.remove(&id);
                    let state = if switch.reverting {
                        "restored"
                    } else {
                        "switched"
                    };
                    model_results.push(switch.result(&id, state));
                    send.send_blocking(Event::Recovery {
                        session_id: id.clone(),
                        state: RecoveryState::Ready,
                        history_gap: owner.recovery_history_gap(&id),
                    })?;
                } else {
                    if let Err(error) = &result {
                        let _ = send.send_blocking(Event::Diagnostic(format!(
                            "Model switch failed: {error:#}"
                        )));
                    }
                    sessions.remove(&id);
                    dirty.remove(&id);
                    views.remove(&id);
                    sequence.remove(&id);
                    frame_delivery.remove(&id);
                    if !switch.reverting && !matches!(change.phase, PermissionPhase::Stopping(_)) {
                        switch.reverting = true;
                        let stop = if owner.has_shell_worker(&id) {
                            owner.stop_for_provider_relaunch(&id).map(Some)
                        } else {
                            Ok(None)
                        };
                        if let Ok(stop) = stop {
                            model_results.push(switch.result(&id, "restoring-original"));
                            change.phase = PermissionPhase::Stopping(stop);
                            permission_changes.insert(id, change);
                            continue;
                        }
                    }
                    owner.retire_sessions(std::slice::from_ref(&id));
                    model_results.push(switch.result(&id, "unconfirmed"));
                    let state = RecoveryState::Failed("Original model recovery unconfirmed".into());
                    failed_launches.insert(id.clone(), state.clone());
                    send.send_blocking(Event::Recovery {
                        session_id: id.clone(),
                        state,
                        history_gap: None,
                    })?;
                    if change.profile == LaunchProfile::Codex
                        && let Some(binding) = &change.binding
                        && owner.codex_binding(&id)?.is_some_and(|b| b.id == binding.id
                            && b.provider_session_id == binding.provider_session_id
                            && b.restore_state == "restoring")
                    {
                        owner.change_codex_restore(&id, ClaudeRestore::Fail {
                            binding_id: &binding.id,
                            error: "Original model recovery unconfirmed",
                        })?;
                    }
                    if let Some(binding) = &change.binding
                        && owner
                            .antigravity_binding(&id)?
                            .is_some_and(|b| b.id == binding.id)
                    {
                        owner.change_antigravity_restore(
                            &id,
                            ClaudeRestore::Fail {
                                binding_id: &binding.id,
                                error: "Original model recovery unconfirmed",
                            },
                        )?;
                    }
                }
                continue;
            }
            let error = match result {
                Ok(PermissionProgress::Confirmed) => {
                    send.send_blocking(Event::Recovery {
                        session_id: id.clone(),
                        state: RecoveryState::Ready,
                        history_gap: owner.recovery_history_gap(&id),
                    })?;
                    None
                }
                Ok(PermissionProgress::RestoreFailed(error)) => {
                    if change.profile == LaunchProfile::Antigravity
                        && let Err(rollback) = change.rollback_if_pending(owner, &id)
                    {
                        send.send_blocking(Event::Diagnostic(format!(
                            "rollback permission mode: {rollback:#}"
                        )))?;
                    }
                    Some(error)
                }
                Err(error) => {
                    claude_launch_targets.remove(&id);
                    if let Err(rollback) = change.rollback_if_pending(owner, &id) {
                        send.send_blocking(Event::Diagnostic(format!(
                            "rollback permission mode: {rollback:#}"
                        )))?;
                    }
                    owner.retire_sessions(std::slice::from_ref(&id));
                    sessions.remove(&id);
                    dirty.remove(&id);
                    sequence.remove(&id);
                    views.remove(&id);
                    scroll_requests.remove(&id);
                    frame_delivery.remove(&id);
                    let message = format!("{error:#}");
                    let failure = if change.profile == LaunchProfile::Codex {
                        report_session_launch_failure(
                            owner,
                            send,
                            &id,
                            true,
                            false,
                            message.clone(),
                        )?
                    } else {
                        report_launch_failure(send, &id, false, message.clone())?
                    };
                    failed_launches.insert(id.clone(), failure);
                    Some(message)
                }
                _ => unreachable!("permission respawn still in progress"),
            };
            permission_results.push(permission_result(&id, &change.mode, error));
            graph_dirty = true;
        }
        while let Ok((request_id, key, brief)) = handoff_previews_receive.try_recv() {
            if latest_handoff_requests.get(&key.session_id) != Some(&request_id) {
                continue;
            }
            let session_id = key.session_id.clone();
            let result = if owner.handoff_in_main_window(&session_id)? {
                let brief = owner.handoff_previews.insert(key, brief, Instant::now());
                Ok(handoff_brief_value(&session_id, &brief))
            } else {
                Err(anyhow!("Handoff is available in the main window"))
            };
            send.send_blocking(wiring_result(
                "sessionHandoffBriefResult",
                request_id,
                result,
            ))?;
        }
        let mut rescue_results = Vec::new();
        for (&request, pending) in &mut rescues {
            let prompt = &mut pending.prompt;
            let has_worker = owner.has_shell_worker(&prompt.session);
            let failed = failed_launches.contains_key(&prompt.session)
                || (!has_worker && !launch_retries.contains_key(&prompt.session));
            let known_unsent = pending.operation_id.is_some() && failed
                && if pending.native_resume {
                    prompt.may_retry_launch()
                } else {
                    !has_worker && prompt.needs_launch()
                };
            if let Some(delivery) = prompt.poll(owner, failed, Instant::now(), self::now()) {
                let mut result = rescue_card_result(&pending.created, &prompt.session);
                result["refreshed"] = json!(!pending.native_resume && pending.brief_id.is_none());
                if pending.native_resume {
                    result["nativeResume"] = json!(true);
                }
                let phase = match delivery {
                    RescueDelivery::Delivered => HandoffPhase::Delivered,
                    RescueDelivery::ClipboardFallback | RescueDelivery::NotSent
                        if known_unsent
                            && owner
                                .release_unsent_handoff(&prompt.session)
                                .unwrap_or(false) =>
                    {
                        HandoffPhase::CardCreated
                    }
                    RescueDelivery::ClipboardFallback => HandoffPhase::Uncertain,
                    RescueDelivery::NotSent => HandoffPhase::NotSent,
                };
                if let Some(operation_id) = &pending.operation_id {
                    if let Some(operation) = owner.handoff_operations.get_mut(operation_id) {
                        operation.phase = phase;
                        result["briefId"] = json!(operation.brief_id);
                    }
                    result["operationId"] = json!(operation_id);
                    result["phase"] = json!(phase);
                    result["delivery"] = json!(phase);
                } else if phase == HandoffPhase::Uncertain && pending.brief_id.is_none() {
                    result["delivery"] = json!("clipboard_fallback");
                    result["markdown"] = json!(prompt.markdown);
                } else {
                    result["delivery"] = json!(phase);
                    result["briefId"] = json!(pending.brief_id);
                }
                if phase == HandoffPhase::Delivered
                    && let Some(source) = pending.source.take()
                {
                    result["handoffSource"] = json!(source);
                    owner.show_handoff_source(prompt.session.clone(), source);
                }
                rescue_results.push((request, result));
            }
        }
        for (request, result) in rescue_results {
            rescues.remove(&request);
            let reply = wiring_result("rescueSessionWithHandoffResult", request, Ok(result));
            let projection =
                active_graph(owner, scene_id.as_deref(), window_id, &startup_deferred)?;
            send.send_blocking(with_graph_projection(reply, projection))?;
        }
        let released: Vec<_> = provider_starting
            .keys()
            .filter(|id| {
                if let Some(change) = environment_changes.get(*id)
                    && let EnvironmentPhase::Confirming { started_at, .. } = change.phase
                {
                    if !owner.environment_worker_active(id) || failed_launches.contains_key(*id) {
                        return true;
                    }
                    if started_at.elapsed() < *PERMISSION_STARTUP_WINDOW {
                        return false;
                    }
                    if owner.waiting_for_permission_consent(id)
                        || started_at.elapsed() >= crate::provider_hook::IDENTITY_TIMEOUT
                    {
                        return true;
                    }
                }
                !owner.waiting_for_provider_restore(id)
            })
            .cloned()
            .collect();
        for session_id in released {
            provider_starting.remove(&session_id);
            if let Some(change) = environment_changes.get_mut(&session_id)
                && let EnvironmentPhase::Confirming { failure, .. } = &mut change.phase
            {
                let original_failure = failure.take();
                let startup_error = failed_launches
                    .get(&session_id)
                    .and_then(|failure| match failure {
                        RecoveryState::Failed(error) | RecoveryState::StartFailed(error) => {
                            Some(error.clone())
                        }
                        _ => None,
                    })
                    .or_else(|| {
                        (!owner.environment_worker_active(&session_id)).then(|| {
                            "process exited before confirming the restored session".to_owned()
                        })
                    });
                let startup_error = startup_error.or_else(|| {
                    (owner.waiting_for_provider_restore(&session_id)
                        && !owner.waiting_for_permission_consent(&session_id))
                    .then(|| "provider identity confirmation timed out".to_owned())
                });
                let result = if let Some(error) = startup_error {
                    owner.retire_sessions(std::slice::from_ref(&session_id));
                    sessions.remove(&session_id);
                    dirty.remove(&session_id);
                    sequence.remove(&session_id);
                    views.remove(&session_id);
                    frame_delivery.remove(&session_id);
                    scroll_requests.remove(&session_id);
                    pending_input.retain(|input| input.session_id != session_id);
                    graph_dirty = true;
                    if let Some(reason) = original_failure {
                        let failure = report_launch_failure(send, &session_id, true, error)?;
                        failed_launches.insert(session_id.clone(), failure);
                        EnvironmentChangeResult::rejected(reason)
                    } else {
                        let reason = change.rollback(owner, true, &anyhow!(error))?;
                        if change.operation.previous_state == "ready" {
                            change.phase = EnvironmentPhase::Launching {
                                failure: Some(reason),
                            };
                            continue;
                        }
                        EnvironmentChangeResult::rejected(reason)
                    }
                } else {
                    change.launch_result(owner, original_failure)?
                };
                send.send_blocking(change.request.reply(result))?;
                environment_changes.remove(&session_id);
                graph_dirty = true;
            }
            if !failed_launches.contains_key(&session_id) && sessions.contains(&session_id) {
                send.send_blocking(Event::Recovery {
                    history_gap: owner.recovery_history_gap(&session_id),
                    session_id,
                    state: RecoveryState::Ready,
                })?;
            }
        }
        while let Some(reply) = history.try_recv()? {
            send.send_blocking(Event::History(reply))?;
        }
        let mut completed = Vec::new();
        for (session, (id, _, _)) in &quota_retry_results {
            if launch_retries.contains_key(session)
                || launch_preparations.contains_key(session)
                || provider_starting.contains_key(session)
            {
                continue;
            }
            let binding = owner.claude_binding(session)?;
            let issue = binding.as_ref().map(|b| &b.metadata["restoreIssue"]);
            let error = failed_launches.get(session).and_then(|s| match s {
                RecoveryState::Failed(s) | RecoveryState::StartFailed(s) => Some(s.as_str()),
                _ => None,
            });
            let success = error.is_none()
                && sessions.contains(session)
                && binding
                    .as_ref()
                    .is_some_and(|b| b.resumable && b.restore_state == "none");
            let result = json!({"restored":success,"issue":issue,"error":if success {None} else {Some(error.unwrap_or("恢复未完成，请重试"))}});
            quota_replies.push(("applyClaudeQuotaRecoveryResult", *id, Ok(result)));
            completed.push(session.clone());
        }
        for session in completed {
            quota_retry_results.remove(&session);
            quota_applies.remove(&session);
        }
        for (kind, request, result) in quota_replies {
            let projection =
                active_graph(owner, scene_id.as_deref(), window_id, &startup_deferred)?;
            send.send_blocking(with_graph_projection(
                wiring_result(kind, request, result),
                projection,
            ))?;
        }
        let role_graph_replies = role_replies
            .try_iter()
            .map(|reply| ("claudeRoleAssignmentsResult", serde_json::to_value(reply)));
        let provider_graph_replies = provider_settings
            .replies
            .try_iter()
            .map(|reply| ("providerSettingsResult", serde_json::to_value(reply)));
        let model_catalog_graph_replies = model_catalog_replies
            .try_iter()
            .map(|reply| ("claudeModelCatalogResult", serde_json::to_value(reply)));
        for (field, reply) in role_graph_replies
            .chain(provider_graph_replies)
            .chain(model_catalog_graph_replies)
        {
            let mut graph = active_graph(owner, scene_id.as_deref(), window_id, &startup_deferred)?;
            graph[field] = reply?;
            let event = Event::Graph(graph);
            if navigation_publications.is_empty() {
                send.send_blocking(event)?;
            } else {
                navigation_publications.push_back((Vec::new(), false, event));
            }
        }
        searches.retain(|(session_id, sequence, receive)| {
            let result = match receive.try_recv() {
                Ok(result) => result.map_err(|error| format!("{error:#}")),
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) => Err("Shell search disconnected".into()),
            };
            frame_delivery
                .entry(session_id.clone())
                .or_default()
                .viewport_dirty = true;
            dirty.insert(session_id.clone());
            let _ = send.send_blocking(Event::SearchResults {
                session_id: session_id.clone(),
                sequence: *sequence,
                result,
            });
            false
        });
        copies.retain(
            |(request_id, session_id, _, receive)| match receive.try_recv() {
                Ok(Ok(SelectionCopy { text, interrupted })) => {
                    if interrupted && owner.provider_allows_derivation(session_id) {
                        match owner.record_interaction(session_id, "control", true) {
                            Ok(_) => {
                                graph_dirty = true;
                                tasks_dirty = true;
                            }
                            Err(error) => {
                                let _ = send.send_blocking(Event::Diagnostic(format!("{error:#}")));
                            }
                        }
                    }
                    if sessions.contains(session_id) {
                        dirty.insert(session_id.clone());
                    }
                    let _ = send.send_blocking(Event::Copied {
                        request_id: *request_id,
                        text,
                    });
                    false
                }
                Ok(Err(error)) => {
                    let _ = send.send_blocking(Event::Diagnostic(format!("{error:#}")));
                    false
                }
                Err(mpsc::TryRecvError::Empty) => true,
                Err(mpsc::TryRecvError::Disconnected) => {
                    let _ = send.send_blocking(Event::Diagnostic("Shell copy disconnected".into()));
                    false
                }
            },
        );
        operations.retain(|(session_id, result, kind)| match result.try_recv() {
            Ok(Ok(())) => {
                if !matches!(kind, WorkerOperationKind::NoRefresh) {
                    dirty.insert(session_id.clone());
                }
                false
            }
            Ok(Err(error)) => {
                let _ = send.send_blocking(Event::Diagnostic(format!("{error:#}")));
                false
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => {
                let _ = send.send_blocking(Event::Diagnostic("Shell request disconnected".into()));
                false
            }
        });
        // Keep processing other Shell traffic while the existing owner loop
        // drains SavedExit and joins each retired worker. Publish in command order.
        while navigation_publications
            .front()
            .is_some_and(|(disposed, wait, _)| {
                !wait || disposed.iter().all(|id| !owner.has_shell_worker(id))
            })
        {
            let (disposed, _, event) = navigation_publications
                .pop_front()
                .expect("navigation result");
            if !disposed.is_empty() {
                send.send_blocking(Event::ScenesDisposed(disposed))?;
            }
            if matches!(event, Event::Navigation { .. }) {
                last_sent_task_activity = send_sidebar(owner, window_id, send)?;
            }
            send.send_blocking(event)?;
        }
        if shutdown_requested.get().is_none()
            && navigation_publications.is_empty()
            && let Some(control) = &mut control
            && let Some(update) = control.poll(owner, window_id)
        {
            // The owner has processed worker exits and older navigation publications.
            // Commit exactly one resolved path before resolving another control request.
            use crate::host_control::{ControlUpdate, NavigationPath};
            let (navigation, disposed) = match update {
                ControlUpdate::Navigation(navigation) => (Some(navigation), Vec::new()),
                ControlUpdate::Changed(disposed, launches) => {
                    for session in launches {
                        if let Some(workspace_id) = owner.session_workspace(&session)? {
                            checks.request(owner, &workspace_id)?;
                            failed_launches.remove(&session);
                            launch_retries.insert(
                                session,
                                LaunchRetry {
                                    activity: LaunchActivity::Record,
                                    workspace_id,
                                    recovering: false,
                                    validated: false,
                                    fresh_codex: false,
                                    claude_rebuild: None,
                                },
                            );
                        }
                    }
                    (None, disposed)
                }
            };
            let refresh = |path: Option<&NavigationPath>| -> Result<()> {
                if let Some(path) = path {
                    owner.focus_session(
                        window_id,
                        &path.scene_id,
                        &path.session_id,
                        self::now(),
                        "会话不在当前画布中",
                    )?;
                }
                if !disposed.is_empty() {
                    for id in &disposed {
                        shell_submissions.remove(id);
                        shell_promotions.remove(id);
                        if let Some(load) = catalog_loads.remove(id) {
                            if let Some(revision) = load.spawn_revision {
                                owner.cancel_provider_catalog_load(id, load.provider, revision)?;
                            }
                            let error = anyhow!("Card was closed while loading the conversation");
                            if !load.antigravity_requests.is_empty() {
                                let projection = active_graph(
                                    owner,
                                    scene_id.as_deref(),
                                    window_id,
                                    &startup_deferred,
                                )?;
                                for request_id in load.antigravity_requests {
                                    send.send_blocking(with_graph_projection(
                                        wiring_result(
                                            "antigravitySessionLoadResult",
                                            request_id,
                                            Err(anyhow!("{error:#}")),
                                        ),
                                        projection.clone(),
                                    ))?;
                                }
                            }
                            catalog_load_errors.push(catalog_load_error(
                                id,
                                &load.provider_session_id,
                                &error,
                            ));
                        }
                        if let Some(change) = permission_changes.remove(id) {
                            if let Some(switch) = &change.switch {
                                model_results.push(switch.result(id, "closed"));
                            } else {
                                permission_results.push(permission_result(
                                    id,
                                    &change.mode,
                                    Some("Card was closed during permission respawn".into()),
                                ));
                                if let Err(error) = change.rollback_if_pending(owner, id) {
                                    send.send_blocking(Event::Diagnostic(format!("{error:#}")))?;
                                }
                            }
                        }

                        sessions.remove(id);
                        dirty.remove(id);
                        sequence.remove(id);
                        scroll_requests.remove(id);
                        views.remove(id);
                        frame_delivery.remove(id);
                        terminal_layouts.remove(id);
                        recovering.remove(id);
                        deferred_recovery.remove(id);
                        startup_deferred.remove(id);
                        failed_launches.remove(id);
                        launch_retries.remove(id);
                        launch_preparations.remove(id);
                        pending_background_stops.remove(id);
                        antigravity_stagger.remove(id);
                        claude_launch_targets.remove(id);
                    }
                    pending_input.retain(|input| !disposed.contains(&input.session_id));
                    operations.retain(|(id, _, _)| sessions.contains(id));
                    searches.retain(|(id, _, _)| !disposed.contains(id));
                    copies.retain(|(_, id, _, _)| !disposed.contains(id));
                    send.send_blocking(Event::ScenesDisposed(disposed))?;
                }
                let hierarchy = owner.hierarchy(window_id)?;
                let next_workspace = hierarchy.workspace.as_ref().map(|item| item.id.clone());
                let next_scene = hierarchy.scene.as_ref().map(|item| item.id.clone());
                let target_changed = active_workspace != next_workspace || scene_id != next_scene;
                if active_workspace != next_workspace {
                    active_path_invalid =
                        workspace_is_invalid(&projected_paths, next_workspace.as_deref());
                }
                active_workspace = next_workspace;
                active_task = hierarchy.task.as_ref().map(|item| item.id.clone());
                scene_id = next_scene;
                let graph = active_graph(owner, scene_id.as_deref(), window_id, &startup_deferred)?;
                if !target_changed
                    && focused_session.as_deref() != graph["focusedSessionId"].as_str()
                    && let Some(pending) = focused_session
                        .as_ref()
                        .and_then(|id| shell_submissions.get_mut(id))
                {
                    pending.defer_ordering = false;
                }
                focused_session = graph["focusedSessionId"].as_str().map(str::to_owned);
                pending_launch = unstarted_sessions(owner, &graph, &sessions)?;
                pending_launch.retain(|id| {
                    !startup_deferred.contains(id)
                        && !failed_launches.contains_key(id)
                        && !launch_retries.contains_key(id)
                        && !catalog_card_busy(&catalog_loads, id)
                        && !permission_changes.contains_key(id)
                        && !shell_promotions.contains_key(id)
                });
                foreground_sessions = launchable_ids(&graph).map(str::to_owned).collect();
                if (target_changed || !pending_launch.is_empty())
                    && let Some(workspace_id) = &active_workspace
                {
                    checks.request(owner, workspace_id)?;
                    launch_validated = false;
                    next_active_check = Instant::now() + active_path_interval(active_path_invalid);
                }
                let scenes = active_task
                    .as_deref()
                    .map(|id| owner.scenes(id))
                    .transpose()?
                    .unwrap_or_default();
                last_sent_task_activity = send_sidebar(owner, window_id, send)?;
                send.send_blocking(Event::Navigation {
                    hierarchy,
                    scenes,
                    graph: graph.clone(),
                    geometry: scene_id
                        .as_deref()
                        .map(|id| owner.geometry(id))
                        .transpose()?
                        .unwrap_or_default(),
                })?;
                send.send_blocking(Event::Graph(graph))?;
                dirty.extend(sessions.iter().cloned());
                Ok(())
            };
            if let Some(navigation) = navigation {
                navigation.complete(window_id, |path| refresh(Some(path)));
            } else {
                refresh(None)?;
            }
        }
        graph_dirty |= owner.poll_codex_hud();
        graph_dirty |= owner.take_context_card_changes();
        if owner.take_egress_membership_change() {
            let status = owner.egress().status();
            if status
                .session_families
                .values()
                .any(|families| families.contains(&Family::ChatgptSubscription))
                && let Some(live) = &mut wiring.live_egress
            {
                live.next_check = Instant::now();
            }
            send.send_blocking(wiring_result(
                "egressStatusChanged",
                0,
                Ok(egress_projection(status)),
            ))?;
        }
        // A fresh high-water sample only proposes a restart. The desktop
        // must lock input before acknowledging it on the same command FIFO.
        if let Some(id) = focused_session.as_ref()
            && sessions.contains(id)
            && !permission_changes.contains_key(id)
            && !environment_changes.contains_key(id)
            && !pending_input.iter().any(|input| &input.session_id == id)
            && let Some(turn) = owner.agy_auto_turn(id, None)
            && let Ok(offer) = agent_switch::auto_offer(owner, &options, &switch_store, id, turn)
            && offer["bindingId"].as_str().is_some_and(|binding| !agy_auto_failed.contains(binding))
        {
            model_results.push(offer);
        }
        if let Some(id) = focused_session.as_ref()
            && sessions.contains(id)
            && !agy_catalog_warmed.contains(id)
            && let Ok(Some(session)) = owner.session(id)
            && session.kind == "antigravity"
            && let Ok(plan) = agent_switch::official_agy::status_plan(
                owner,
                &options,
                Path::new(&session.cwd),
            )
        {
            agy_catalog_warmed.insert(id.clone());
            if let Some(digest) = owner.agy_oauth_identity(id) {
                let _ = agent_switch::official_agy::lookup_or_refresh_catalog(
                    &plan,
                    &options.shell_home,
                    &options.data_root,
                    &digest,
                );
            } else {
                agent_switch::official_agy::warm_oauth_and_catalog(
                    &plan,
                    &options.shell_home,
                    &options.data_root,
                );
            }
        }
        let next_agy_catalog_rev = agent_switch::official_agy::catalog_revision();
        if next_agy_catalog_rev != agy_catalog_rev {
            agy_catalog_rev = next_agy_catalog_rev;
            model_results.push(json!({"requestId": 0, "sessionId": "*", "state": "catalog-updated"}));
        }
        if (graph_dirty
            || !provider_identity_events.is_empty()
            || !model_results.is_empty()
            || !permission_results.is_empty()
            || !catalog_lists.is_empty()
            || !catalog_details.is_empty()
            || !catalog_load_errors.is_empty())
            && navigation_publications.is_empty()
        {
            let mut graph = active_graph(owner, scene_id.as_deref(), window_id, &startup_deferred)?;
            if !provider_identity_events.is_empty() {
                graph["providerIdentityEvents"] =
                    json!(std::mem::take(&mut provider_identity_events));
            }
            if !agent_notifications.is_empty() {
                for notification in &mut agent_notifications {
                    if let Some(session_id) = notification["sessionId"].as_str() {
                        match owner.notification_scene_id(window_id, session_id) {
                            Ok(Some(scene_id)) => notification["sceneId"] = json!(scene_id),
                            Ok(None) => {}
                            Err(error) => eprintln!("Resolve notification scene: {error:#}"),
                        }
                    }
                }
                graph["agentNotifications"] =
                    Value::Array(std::mem::take(&mut agent_notifications));
            }
            if !model_results.is_empty() {
                graph["agentModelResults"] = json!(std::mem::take(&mut model_results));
            }
            if !permission_results.is_empty() {
                graph["providerPermissionModeResults"] =
                    json!(std::mem::take(&mut permission_results));
            }
            if !catalog_lists.is_empty() {
                graph["providerSessionCatalogResults"] = json!(std::mem::take(&mut catalog_lists));
            }
            if !catalog_details.is_empty() {
                graph["providerSessionDetailResults"] =
                    Value::Array(std::mem::take(&mut catalog_details));
            }
            if !catalog_load_errors.is_empty() {
                graph["providerSessionLoadErrors"] =
                    json!(std::mem::take(&mut catalog_load_errors));
            }
            send.send_blocking(Event::Graph(graph))?;
            // The sidebar snapshot below already publishes the same activity this cycle.
            if !tasks_dirty {
                send_task_activity_if_changed(owner, &mut last_sent_task_activity, send)?;
            }
            graph_dirty = false;
        }
        if tasks_dirty && navigation_publications.is_empty() {
            last_sent_task_activity = send_sidebar(owner, window_id, send)?;
            tasks_dirty = false;
        }
        pickers.retain(|id, picker| {
            let active = owner.claude_picker_ready(id,&picker.run);
            let latest = sequence.get(id).copied().unwrap_or(0);
            if active { picker.cancel_if_visible(owner,id,latest); }
            let confirmed = active && picker.submitted && picker.clean_frame && owner.claude_binding(id).ok().flatten()
                .filter(|b|b.id == picker.binding)
                .is_some_and(|b| {
                    if let Some(role) = picker.role.as_deref() {
                        return owner.claude_live_role(id,&picker.run,&b.provider_session_id)
                            .is_some_and(|(r,_,m)| r == role && m == picker.model)
                            && picker.effort.as_deref().is_none_or(|level| owner.confirm_claude_role_effort(
                                id, &picker.run, &b.provider_session_id, role, level,
                            ));
                    }
                    owner.direct_claude_gateway(id,&picker.run,&b.provider_session_id)
                        .is_some_and(|(gateway,selector,native,_)| native == picker.model && picker.effort.as_ref()
                            .is_none_or(|level|gateway.direct_effort(selector).flatten().as_ref()==Some(level)))
                });
            if confirmed || !active || (picker.cancelled && picker.clean_frame) || Instant::now() >= picker.deadline {
                if active && !confirmed {
                    picker.abort(owner,id,latest);
                    // A different dialog can temporarily hide the picker.
                    // Never turn that into a restart on the next click.
                }
                // Discard a stale in-flight SelectedView. The next read fetches
                // current contents without acknowledging an unseen sequence.
                views.remove(id);
                if sessions.contains(id) && owner.model_run(id)==Some(&picker.run) {
                    dirty.insert(id.clone());
                }
                model_results.push(picker.result(id,confirmed));
                return false;
            }
            true
        });
        let mut finished_official = Vec::new();
        views.retain(|session_id, pending| match pending.receive.try_recv() {
            Ok(Ok((screen, modes, selection))) => {
                if let Some(picker)=pickers.get_mut(session_id) {
                    // Keep consuming PTY output on this card only. The desktop
                    // keeps its last frame, so no synthetic Applied is necessary.
                    picker.frame(owner,session_id,&screen,pending.sequence);
                    return false;
                }
                if let Some(switcher) = official_switchers.get_mut(session_id) {
                    switcher.frame(owner, session_id, &screen, pending.sequence);
                    if switcher.is_finished() {
                        finished_official.push(session_id.clone());
                    }
                    return false;
                }
                if send
                    .send_blocking(Event::Frame {
                        session_id: session_id.clone(),
                        screen,
                        selection,
                        modes,
                        sequence: pending.sequence,
                        scroll_request_id: pending.scroll_request_id,
                    })
                    .is_ok()
                    && pending.sequence > 0
                {
                    let delivery = frame_delivery.entry(session_id.clone()).or_default();
                    delivery.sent_sequence = delivery.sent_sequence.max(pending.sequence);
                }
                false
            }
            Ok(Err(error)) => {
                let _ = send.send_blocking(Event::Diagnostic(format!("{error:#}")));
                false
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => {
                let _ = send.send_blocking(Event::Diagnostic("Shell view disconnected".into()));
                false
            }
        });
        for (id, switcher) in &mut official_switchers {
            switcher.tick(owner, id);
            if switcher.is_finished() {
                if !finished_official.contains(id) {
                    finished_official.push(id.clone());
                }
            } else if sessions.contains(id) && switcher.needs_screen_poll() {
                dirty.insert(id.clone());
            }
        }
        for id in finished_official {
            if let Some(switcher) = official_switchers.remove(&id) {
                let run = switcher.run().to_owned();
                let (succeeded, result) = switcher.finish(owner, &id);
                views.remove(&id);
                if sessions.contains(&id) && owner.model_run(&id) == Some(run.as_str()) {
                    dirty.insert(id.clone());
                }
                if succeeded {
                    graph_dirty = true;
                }
                model_results.push(result);
            }
        }
        for session_id in dirty.clone() {
            let bypass_delivery = official_switchers.contains_key(&session_id)
                || pickers.contains_key(&session_id);
            if views.contains_key(&session_id)
                || (!bypass_delivery
                    && frame_delivery
                        .get(&session_id)
                        .is_some_and(FrameDelivery::blocks_view))
            {
                continue;
            }
            let (reply, receive) = mpsc::channel();
            owner.send(&session_id, WorkerCommand::SelectedView { reply })?;
            if let Some(delivery) = frame_delivery.get_mut(&session_id) {
                delivery.viewport_dirty = false;
            }
            views.insert(
                session_id.clone(),
                PendingView {
                    receive,
                    sequence: sequence.get(&session_id).copied().unwrap_or(0),
                    scroll_request_id: scroll_requests.get(&session_id).copied().unwrap_or(0),
                },
            );
            dirty.remove(&session_id);
        }
    };
    drop(official_switchers);
    drop(pending_background_stops);
    drop(environment_changes);
    drop(wiring.live_egress.take());
    drop(control);
    shell_promotions.retain(|id, promotion| !promotion.started_at_shutdown(owner, id));
    for (id, change) in permission_changes {
        if let Err(error) = change.rollback_if_pending(owner, &id) {
            eprintln!("[permission-respawn:{id}] {error:#}");
        }
    }
    drop(model_catalog_requests);
    drop(model_catalog_replies);
    drop(role_requests);
    let role_worker = role_worker
        .join()
        .map_err(|_| anyhow!("Claude role assignment worker panicked"));
    if let Some(service) = &subscriptions {
        service.shutdown();
    }
    let provider_worker = provider_settings.shutdown();
    let drafts = if clean_exit {
        owner.save_quit_drafts(&data_root)
    } else {
        Ok(())
    };
    let conversations = owner.shutdown_conversations(clean_exit);
    let mut sessions = owner.shutdown().context("stop native runtime sessions");
    if let Ok(worker) = model_catalog_worker {
        let _ = worker.join();
    }
    for (id, promotion) in shell_promotions {
        if !promotion.promoted {
            continue;
        }
        let restored = promotion.restore_kind(owner, &id).and_then(|()| {
            // The old Shell was stopped for the handoff, not an explicit exit.
            owner.mark_shell_promotion_interrupted(&id)
        });
        if let Err(error) = restored {
            eprintln!("[session.shell-promote-rollback:{id}] {error:#}");
            sessions = sessions.and(Err(error));
        }
    }
    #[cfg(unix)]
    let clean_exit = clean_exit
        && !sessions
            .as_ref()
            .is_err_and(|error| error.is::<crate::session::PtyShutdownIncomplete>());
    let stopped = sessions.map(|_| ()).and(role_worker).and(provider_worker).and(drafts);
    let result = match (stopped, conversations) {
        (Err(other), Err(conversations)) => Err(other.context(conversations)),
        (other, conversations) => other.and(conversations),
    };
    Ok((result, clean_exit))
}

fn shutdown_result(sessions: Result<()>, backup: Option<Result<()>>) -> Result<()> {
    match (sessions, backup) {
        (Err(sessions), Some(Err(backup))) => Err(sessions.context(format!(
            "session shutdown and clean exit backup both failed ({backup:#})"
        ))),
        (Err(sessions), Some(Ok(()))) => Err(sessions.context("clean exit backup completed")),
        (Ok(()), Some(backup)) => backup,
        (sessions, None) => sessions,
    }
}

fn workspace_path_error(state: &WorkspacePathState) -> String {
    format!("{WORKSPACE_PATH_INVALID} ({})", state.reason)
}

const CATALOG_BUSY: &str = "Claude Code catalog is busy or unavailable";
const CODEX_CATALOG_BUSY: &str = "Codex 会话目录暂时不可用";
// Process contract tests can allow more time for the provider stub to exit.
static PERMISSION_STARTUP_WINDOW: LazyLock<Duration> = LazyLock::new(|| {
    let millis = std::env::var("MATOU_PERMISSION_STARTUP_WINDOW_MS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(150);
    Duration::from_millis(millis)
});

// Preserve the Claude handoff even if its process stays quiet at launch.
const SHELL_PROMOTION_SILENT_STARTUP_WINDOW: Duration = Duration::from_secs(2);

struct PendingAgentLaunch {
    result: Receiver<Result<PreparedLaunch>>,
    memory: Option<crate::project_memory::Preparation>,
    ready: Option<crate::project_memory::Grant>,
}

impl PendingAgentLaunch {
    fn poll(&mut self) -> Option<Result<PreparedLaunch>> {
        if let Some(job) = &self.memory {
            self.ready = job.poll()?;
            self.memory = None;
        }
        match self.result.try_recv() {
            Ok(launch) => Some(launch),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err(anyhow!("session launch preparation disconnected")))
            }
        }
    }
}

struct ShellPromotion {
    memory_hint: Option<(usize, usize)>,
    launch: InteractiveLaunch,
    standalone: bool,
    phase: ShellPromotionPhase,
    promoted: bool,
    inputs: VecDeque<PendingInput>,
}

enum ShellPromotionPhase {
    Clearing {
        result: Receiver<Result<bool>>,
        before: ShellInput,
    },
    Stopping(Receiver<Result<()>>),
    ReservingTerminal,
    Preparing(PendingAgentLaunch),
    Starting {
        run_id: String,
        started_at: Instant,
    },
    Verifying {
        run_id: String,
    },
    RollingBack,
    RestoringShell(Receiver<Result<PreparedLaunch>>),
}

enum ShellPromotionProgress {
    Pending,
    Detached,
    Conversation,
    Attached,
    Ready,
}

impl ShellPromotion {
    fn advance(
        &mut self,
        owner: &mut ShellOwner,
        options: &LaunchOptions,
        session_id: &str,
        terminal_layouts: &HashMap<String, TerminalOptions>,
        role_requests: &Sender<RoleAssignmentsRequest>,
        claude_launch_targets: &mut HashMap<String, Value>,
    ) -> Result<ShellPromotionProgress> {
        match &mut self.phase {
            ShellPromotionPhase::Clearing { result, before } => {
                let result = poll_promotion_result(result);
                if result.is_err() {
                    owner.restore_shell_input(session_id, std::mem::take(before));
                }
                let Some(cleared) = result? else {
                    return Ok(ShellPromotionProgress::Pending);
                };
                if !cleared {
                    return Ok(ShellPromotionProgress::Ready);
                }
                self.phase =
                    ShellPromotionPhase::Stopping(owner.stop_for_provider_relaunch(session_id)?);
                Ok(ShellPromotionProgress::Detached)
            }
            ShellPromotionPhase::Stopping(result) => {
                if owner.agent_view_busy() {
                    return Ok(ShellPromotionProgress::Pending);
                }
                let Some(()) = poll_promotion_result(result)? else {
                    return Ok(ShellPromotionProgress::Pending);
                };
                owner.promote_shell_to_agent(session_id, self.launch.profile)?;
                self.promoted = true;
                if self.standalone
                    && self.launch.mode != "dsh-tui"
                    && ConversationMode::agent_launch_mode(&options.data_root)
                        == ConversationMode::Conversation
                {
                    owner.open_promoted_agent_in_conversation(
                        &options.data_root,
                        session_id,
                        self.launch.mode,
                    )?;
                    return Ok(ShellPromotionProgress::Conversation);
                }
                if self.standalone
                    && owner.unified_agent_view()
                    && (self.launch.profile == LaunchProfile::ClaudeCode
                        || self.launch.mode == "default"
                            && matches!(self.launch.profile, LaunchProfile::Codex | LaunchProfile::Dsh))
                    && owner
                        .reserve_terminal(&options.data_root, session_id, self.launch.mode, true)
                        .is_ok()
                {
                    self.phase = ShellPromotionPhase::ReservingTerminal;
                    return Ok(ShellPromotionProgress::Pending);
                }
                let result = prepare_launch(
                    owner,
                    options,
                    session_id,
                    LaunchIntent::ShellPromotion(self.launch),
                    role_requests,
                )?;
                self.phase = ShellPromotionPhase::Preparing(PendingAgentLaunch {
                    result,
                    memory: crate::project_memory::Preparation::start(owner, options, session_id),
                    ready: None,
                });
                Ok(ShellPromotionProgress::Pending)
            }
            ShellPromotionPhase::ReservingTerminal => {
                match owner.advance_terminal_reservation(&options.data_root, session_id) {
                    Ok(true) => Ok(ShellPromotionProgress::Ready),
                    Ok(false) => Ok(ShellPromotionProgress::Pending),
                    Err(_) => {
                        // An unconfigured CLI must still be able to show its
                        // sign-in flow. Only an unused reservation may fall back.
                        owner.cancel_terminal_reservation(&options.data_root, session_id)?;
                        let result = prepare_launch(
                            owner,
                            options,
                            session_id,
                            LaunchIntent::ShellPromotion(self.launch),
                            role_requests,
                        )?;
                        self.phase = ShellPromotionPhase::Preparing(PendingAgentLaunch {
                            result,
                            memory: crate::project_memory::Preparation::start(owner, options, session_id),
                            ready: None,
                        });
                        Ok(ShellPromotionProgress::Pending)
                    }
                }
            }
            ShellPromotionPhase::Preparing(pending) => {
                let Some(launch) = pending.poll() else {
                    return Ok(ShellPromotionProgress::Pending);
                };
                let launch = launch?;
                owner.prepared_memory = pending.ready.take();
                let terminal = terminal_layouts
                    .get(session_id)
                    .copied()
                    .unwrap_or_else(default_terminal_options);
                let run_id = match launch {
                    PreparedLaunch::ClaudeCode {
                        launch,
                        fork_source: None,
                        rebuild: None,
                        continuation: None,
                        catalog_revision: None,
                    } => {
                        claude_launch_targets.insert(
                            session_id.to_owned(),
                            claude_target_metadata(&launch.launch),
                        );
                        owner.launch_promoted_claude(session_id, terminal, launch)?
                    }
                    PreparedLaunch::Antigravity(launch, permission) => owner.launch_antigravity(
                        session_id,
                        terminal,
                        &options.data_root,
                        launch,
                        permission,
                        true,
                        LaunchActivity::Record,
                    )?,
                    PreparedLaunch::Dsh(launch) => owner.launch_dsh(
                        session_id,
                        terminal,
                        &options.data_root,
                        launch,
                        true,
                        LaunchActivity::Record,
                    )?,
                    PreparedLaunch::Codex(launch, None) => owner.launch_codex(
                        session_id,
                        terminal,
                        launch,
                        None,
                        true,
                        LaunchActivity::Record,
                    )?,
                    _ => bail!("promotion requires a fresh provider launch"),
                };
                owner.mark_promoted_terminal(session_id, &run_id, self.launch.mode);
                self.memory_hint = owner.memory_hint.take();
                self.phase = ShellPromotionPhase::Starting {
                    run_id,
                    started_at: Instant::now(),
                };
                Ok(ShellPromotionProgress::Attached)
            }
            ShellPromotionPhase::Starting { run_id, started_at } => {
                let has_output = owner.check_provider_startup(session_id, run_id)?;
                let elapsed = started_at.elapsed();
                let ready = codex_launch::first_screen_ready(elapsed, has_output)
                    || (matches!(
                        self.launch.profile,
                        LaunchProfile::ClaudeCode | LaunchProfile::Dsh | LaunchProfile::Antigravity
                    ) && elapsed >= SHELL_PROMOTION_SILENT_STARTUP_WINDOW);
                if !ready {
                    return Ok(ShellPromotionProgress::Pending);
                }
                owner.begin_promotion_process_check(session_id)?;
                self.phase = ShellPromotionPhase::Verifying {
                    run_id: run_id.clone(),
                };
                Ok(ShellPromotionProgress::Pending)
            }
            ShellPromotionPhase::Verifying { run_id } => {
                if !owner.finish_promotion_startup(session_id, run_id)? {
                    return Ok(ShellPromotionProgress::Pending);
                }
                Ok(ShellPromotionProgress::Ready)
            }
            ShellPromotionPhase::RollingBack => {
                if owner.has_shell_worker(session_id) {
                    return Ok(ShellPromotionProgress::Pending);
                }
                self.restore_kind(owner, session_id)?;
                // A directory can disappear while the provider is starting. Use
                // the usual Shell directory selection, including its fallback.
                self.phase = ShellPromotionPhase::RestoringShell(prepare_launch(
                    owner,
                    options,
                    session_id,
                    LaunchIntent::Start {
                        allow_continuation: false,
                    },
                    role_requests,
                )?);
                Ok(ShellPromotionProgress::Pending)
            }
            ShellPromotionPhase::RestoringShell(result) => {
                let Some(launch) = poll_promotion_result(result)? else {
                    return Ok(ShellPromotionProgress::Pending);
                };
                let PreparedLaunch::Shell(directory) = launch else {
                    bail!("promotion rollback requires a Shell launch");
                };
                launch_shell(
                    owner,
                    options,
                    session_id,
                    directory,
                    terminal_layouts,
                    LaunchActivity::Record,
                )?;
                Ok(ShellPromotionProgress::Ready)
            }
        }
    }

    fn attached(&self) -> bool {
        matches!(
            self.phase,
            ShellPromotionPhase::Starting { .. } | ShellPromotionPhase::Verifying { .. }
        )
    }

    fn started_at_shutdown(&self, owner: &mut ShellOwner, session_id: &str) -> bool {
        matches!(&self.phase, ShellPromotionPhase::ReservingTerminal)
            || matches!(&self.phase, ShellPromotionPhase::Verifying { run_id }
            if owner.keep_promotion_at_shutdown(session_id, run_id))
    }

    fn restore_kind(&self, owner: &mut ShellOwner, session_id: &str) -> Result<()> {
        // RestoringShell has already rolled the kind back, but the handoff
        // still happened and counts when shutting down that pending restart.
        if self.promoted && !matches!(self.phase, ShellPromotionPhase::RestoringShell(_)) {
            owner.return_promoted_agent_to_shell(session_id, self.launch.profile)?;
        }
        Ok(())
    }
}

fn poll_promotion_result<T>(result: &Receiver<Result<T>>) -> Result<Option<T>> {
    match result.try_recv() {
        Ok(result) => result.map(Some),
        Err(mpsc::TryRecvError::Empty) => Ok(None),
        Err(error) => Err(error).context("Shell promotion worker disconnected"),
    }
}

fn shell_promotion_failure_message(
    profile: LaunchProfile,
    error: &anyhow::Error,
    english: bool,
) -> String {
    if profile == LaunchProfile::Codex {
        return codex_launch::failure_message(error);
    }
    for cause in error.chain() {
        let text = cause.to_string();
        let line = text.lines().next().unwrap_or_default().trim();
        if [
            "未检测到 Claude Code",
            "未检测到 Codex",
            "未检测到 Antigravity CLI",
            "未检测到 DSH",
            "启动准备失败：",
            "Launch preparation failed:",
            "Codex 启动失败：",
            "Codex failed to start:",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix))
            || ["Claude Code", "Codex", "Antigravity", "DSH"]
                .iter()
                .any(|provider| {
                    line.strip_prefix(provider).is_some_and(|suffix| {
                        (suffix.starts_with(" CLI (") || suffix.starts_with(" ("))
                            && suffix.contains(") was not found.")
                    })
                })
        {
            return text;
        }
    }
    if english {
        format!("Launch preparation failed: {error}")
    } else {
        format!("启动准备失败：{error}")
    }
}

struct PermissionChange {
    claude_carry: Option<crate::owner::ClaudePermissionState>,
    // An untouched card has no durable binding yet. Freeze its verified route
    // before stopping the worker; permission changes must not select a default.
    fresh_route: Option<Value>,
    switch: Option<ModelSwitch>,
    profile: LaunchProfile,
    mode: String,
    binding: Option<ProviderBinding>,
    phase: PermissionPhase,
}

enum PermissionPhase {
    Stopping(Option<Receiver<Result<()>>>),
    Compacting(Receiver<bool>),
    Preparing(Option<Receiver<Result<PreparedLaunch>>>),
    StoppingClaudeBackground {
        stop: BackgroundStop,
        plan: Box<PreparedClaudeLaunch>,
    },
    AwaitingIdentity {
        run_id: String,
        startup_until: Option<Instant>,
        consent_shown: bool,
        outcome: Option<Result<(), String>>,
    },
}

enum PermissionProgress {
    Pending,
    Launched,
    ConsentPrompt,
    Confirmed,
    RestoreFailed(String),
}

impl PermissionChange {
    fn advance(
        &mut self,
        owner: &mut ShellOwner,
        options: &LaunchOptions,
        session_id: &str,
        terminal: TerminalOptions,
        role_requests: &Sender<RoleAssignmentsRequest>,
        claude_launch_targets: &mut HashMap<String, Value>,
        catalog_loads: &HashMap<String, CatalogLoad>,
    ) -> Result<PermissionProgress> {
        match &mut self.phase {
            PermissionPhase::Compacting(receive) => {
                let checkpoint=match receive.try_recv() {
                    Ok(done)=>done,
                    Err(mpsc::TryRecvError::Empty)=>return Ok(PermissionProgress::Pending),
                    Err(_)=>false,
                };
                self.switch.as_mut().context("Missing compaction")?.checkpoint=Some(checkpoint);
                self.phase=PermissionPhase::Stopping(None);
                return Ok(PermissionProgress::Pending);
            }
            PermissionPhase::Stopping(stopped) => {
                if let Some(stopped) = stopped {
                    match stopped.try_recv() {
                        Ok(result) => result?,
                        Err(mpsc::TryRecvError::Empty) => return Ok(PermissionProgress::Pending),
                        Err(error) => {
                            return Err(error).context("wait for the current AI Session to stop");
                        }
                    }
                }
                if let Some(switch) = &mut self.switch {
                    if let Some(original) = &switch.fresh_original {
                        let agent = original["provider"].as_str().context("Unknown card")?;
                        ensure!(
                            owner
                                .environment_provider_binding(session_id, agent)?
                                .is_none(),
                            "Conversation already started"
                        );
                        let settings = if switch.reverting {
                            original
                        } else {
                            &switch.requested_settings
                        };
                        let (target, hash) = switch.selected();
                        self.phase = PermissionPhase::Preparing(None);
                        let intent = LaunchIntent::ModelRestart(target, hash, settings);
                        self.phase = PermissionPhase::Preparing(Some(prepare_launch(
                            owner,
                            options,
                            session_id,
                            intent,
                            role_requests,
                        )?));
                        return Ok(PermissionProgress::Pending);
                    }
                    let binding = self.binding.as_ref().context("Missing original binding")?;
                    let dsh = self.profile == LaunchProfile::Dsh;
                    let current = if self.profile == LaunchProfile::Codex {
                        owner.codex_binding(session_id)?
                    } else if self.profile == LaunchProfile::ClaudeCode {
                        owner.claude_binding(session_id)?
                    } else if dsh {
                        owner.dsh_binding(session_id)?
                    } else {
                        owner.antigravity_binding(session_id)?
                    }
                    .context("Lost original binding")?;
                    ensure!(
                        current.id == binding.id
                            && current.provider_session_id == binding.provider_session_id,
                        "Binding changed"
                    );
                    if let Some(job)=switch.compact.take() {
                        let (send,receive)=mpsc::channel();
                        let auto_root = (switch.request_id == 0).then(|| options.data_root.clone());
                        let _ = thread::Builder::new().name("agy-compact".into()).spawn(move || {
                            let _ = send.send(job.run(auto_root.as_deref()).unwrap_or(false));
                        });
                        self.phase=PermissionPhase::Compacting(receive);
                        return Ok(PermissionProgress::Pending);
                    }
                    if switch.reverting && current.restore_state == "failed" {
                        ensure!(
                            if self.profile == LaunchProfile::ClaudeCode {
                                owner.change_claude_restore(session_id, ClaudeRestore::Retry)?
                            } else if self.profile == LaunchProfile::Codex {
                                owner.change_codex_restore(session_id, ClaudeRestore::Retry)?
                            } else if dsh {
                                owner.change_dsh_restore(session_id, ClaudeRestore::Retry)?
                            } else {
                                owner
                                    .change_antigravity_restore(session_id, ClaudeRestore::Retry)?
                            },
                            "Cannot recover original"
                        );
                    }
                    let (target, hash) = switch.selected();
                    self.phase = PermissionPhase::Preparing(None);
                    self.phase = PermissionPhase::Preparing(Some(prepare_launch(
                        owner,
                        options,
                        session_id,
                        LaunchIntent::ModelRestart(
                            target,
                            hash,
                            if switch.reverting {
                                &binding.metadata
                            } else {
                                &switch.requested_settings
                            },
                        ),
                        role_requests,
                    )?));
                    return Ok(PermissionProgress::Pending);
                }
                if let Some(binding) = &self.binding {
                    owner.write_provider_permission(
                        session_id,
                        &binding.id,
                        Some(&json!(self.mode)),
                    )?;
                } else if self.profile == LaunchProfile::ClaudeCode {
                    owner.change_claude_restore(session_id, ClaudeRestore::PermissionFresh)?;
                }
                // Record that the metadata was written before scheduling fallible preparation.
                self.phase = PermissionPhase::Preparing(None);
                if let Some(settings) = &self.fresh_route {
                    let target=agent_switch::bound_target(settings)?.context("Missing card model")?;
                    let hash=settings["agentEndpointHash"].as_str().context("Missing card endpoint")?;
                    self.phase=PermissionPhase::Preparing(Some(prepare_launch(owner,options,session_id,
                        LaunchIntent::ModelRestart(&target,hash,settings),role_requests)?));
                    return Ok(PermissionProgress::Pending);
                }
                let fresh_permission = self.binding.is_none().then_some(self.mode.as_str());
                self.phase = PermissionPhase::Preparing(Some(prepare_launch(
                    owner,
                    options,
                    session_id,
                    LaunchIntent::PermissionRestart {
                        fresh_mode: fresh_permission,
                        previous_target: claude_launch_targets.get(session_id),
                    },
                    role_requests,
                )?));
                Ok(PermissionProgress::Pending)
            }
            PermissionPhase::Preparing(preparation) => {
                let preparation = preparation.as_ref().expect("started launch preparation");
                let launch = match preparation.try_recv() {
                    Ok(launch) => launch?,
                    Err(mpsc::TryRecvError::Empty) => return Ok(PermissionProgress::Pending),
                    Err(error) => {
                        return Err(error).context("prepare the AI Session permission respawn");
                    }
                };
                if let PreparedLaunch::Dsh(launch) = launch {
                    ensure!(self.profile == LaunchProfile::Dsh, "Unexpected DSH restart");
                    if let Some(binding) = &self.binding {
                        ensure!(
                            launch.switch
                                && launch.plan.mode.expected_session_id()
                                    == Some(binding.provider_session_id.as_str())
                                && owner
                                    .dsh_binding(session_id)?
                                    .is_some_and(|b| b.id == binding.id && b.resumable),
                            "DSH binding changed"
                        );
                    } else {
                        ensure!(
                            !launch.switch
                                && launch.plan.mode.expected_session_id().is_none()
                                && owner.dsh_binding(session_id)?.is_none(),
                            "DSH conversation already started"
                        );
                    }
                    let run_id = owner.launch_dsh(
                        session_id,
                        terminal,
                        &options.data_root,
                        launch,
                        false,
                        LaunchActivity::Record,
                    )?;
                    self.phase = PermissionPhase::AwaitingIdentity {
                        run_id,
                        startup_until: self.binding.is_none().then(Instant::now),
                        consent_shown: false,
                        outcome: None,
                    };
                    return Ok(PermissionProgress::Launched);
                }
                if let PreparedLaunch::Codex(plan, mut resume) = launch {
                    ensure!(
                        self.profile == LaunchProfile::Codex && plan.permission_mode == self.mode,
                        "AI Session permission respawn lost its binding"
                    );
                    if let Some(resume) = &mut resume {
                        ensure!(
                            self.binding.as_ref().is_some_and(|binding| {
                                resume.binding_id == binding.id
                                    && resume.provider_session_id == binding.provider_session_id
                            }) && owner.codex_binding(session_id)?.is_some_and(|binding| {
                                binding.id == resume.binding_id
                                    && binding.resumable
                                    // A target that exits before its first hook marks
                                    // the binding failed. Retry moves that same thread
                                    // to restoring before the original CLI is launched.
                                    && (binding.restore_state == "none"
                                        || (binding.restore_state == "restoring"
                                            && self.switch.as_ref().is_some_and(|s| s.reverting)))
                            }),
                            "AI Session permission respawn lost its binding"
                        );
                        resume.permission_respawn = true;
                    } else {
                        ensure!(
                            self.binding.is_none(),
                            "AI Session permission respawn lost its binding"
                        );
                    }
                    let run_id = owner.launch_codex(
                        session_id,
                        terminal,
                        plan,
                        resume,
                        false,
                        LaunchActivity::Record,
                    )?;
                    if self.binding.is_some() && self.profile == LaunchProfile::Codex {
                        if self.switch.is_some() {
                            owner.require_codex_title(session_id)?;
                        } else {
                            owner.expect_codex_permission(session_id,&self.mode)?;
                        }
                    }
                    self.phase = PermissionPhase::AwaitingIdentity {
                        run_id,
                        startup_until: self
                            .binding
                            .is_none()
                            .then(|| Instant::now() + *PERMISSION_STARTUP_WINDOW),
                        consent_shown: false,
                        outcome: None,
                    };
                    return Ok(PermissionProgress::Launched);
                }
                if let PreparedLaunch::Antigravity(plan, permission) = launch {
                    ensure!(
                        self.profile == LaunchProfile::Antigravity
                            && permission.as_str() == self.mode,
                        "AI Session permission respawn lost its binding"
                    );
                    let mode_matches = match &self.binding {
                        Some(binding) => {
                            matches!(&plan.mode, AntigravityMode::Resume(identity)
                                if binding.provider_session_id == *identity)
                                && owner
                                    .antigravity_binding(session_id)?
                                    .is_some_and(|current| binding.id == current.id)
                        }
                        None => matches!(&plan.mode, AntigravityMode::Fresh),
                    };
                    ensure!(
                        mode_matches,
                        "AI Session permission respawn lost its binding"
                    );
                    let run_id = owner.launch_antigravity_permission(
                        session_id,
                        terminal,
                        &options.data_root,
                        plan,
                        permission,
                    )?;
                    self.phase = PermissionPhase::AwaitingIdentity {
                        run_id,
                        startup_until: self
                            .binding
                            .is_none()
                            .then(|| Instant::now() + *PERMISSION_STARTUP_WINDOW),
                        consent_shown: false,
                        outcome: None,
                    };
                    return Ok(PermissionProgress::Launched);
                }
                let PreparedLaunch::ClaudeCode {
                    launch: mut plan,
                    fork_source: None,
                    rebuild: None,
                    continuation: None,
                    catalog_revision: None,
                } = launch
                else {
                    bail!("AI Session permission respawn lost its binding");
                };
                let binding = self.claude_restart_binding(owner, session_id, &plan)?;
                if let Some(state)=&self.claude_carry {
                    if let Some(carry)=&state.overrides { carry.validate(plan.launch.gateway.as_ref())?; }
                    if state.unwritten {
                        let id=&binding.as_ref().context("Missing Claude identity")?.provider_session_id;
                        let launch=&mut plan.launch.launch;
                        let root=crate::owner::claude_projects_for(&launch.cwd,&owner.launch_environment()).context("Unknown Claude profile")?;
                        ensure!(provider_catalog::claude_session_absent(&root,&launch.cwd,id),"Claude history appeared during restart");
                        let flag=launch.argv.windows(2).position(|v|v[0]=="--resume" && v[1]==*id).context("Claude restart identity changed")?;
                        launch.argv[flag]="--session-id".into();
                    }
                }
                if let Some(binding) = &binding
                    && let Some(target) = claude_background::resume_target(&plan.launch.launch)
                    && binding.provider_session_id == target
                    && claude_stop_has_no_other_owner(
                        owner,
                        catalog_loads,
                        session_id,
                        target,
                        &plan.launch.launch.cwd,
                    )?
                    && let Some(job) =
                        claude_background::job_for_resume(&plan.launch.launch, target)
                    && let Ok(stop) = BackgroundStop::start(&plan.launch.launch, &job)
                {
                    self.phase = PermissionPhase::StoppingClaudeBackground {
                        stop,
                        plan: Box::new(plan),
                    };
                    return Ok(PermissionProgress::Pending);
                }
                self.launch_claude(
                    owner,
                    session_id,
                    terminal,
                    plan,
                    binding,
                    claude_launch_targets,
                )
            }
            PermissionPhase::StoppingClaudeBackground { stop, .. } if !stop.is_finished() => {
                Ok(PermissionProgress::Pending)
            }
            PermissionPhase::StoppingClaudeBackground { .. } => {
                let PermissionPhase::StoppingClaudeBackground { plan, .. } =
                    std::mem::replace(&mut self.phase, PermissionPhase::Preparing(None))
                else {
                    unreachable!();
                };
                let target = claude_background::resume_target(&plan.launch.launch)
                    .expect("approved Claude permission resume");
                ensure!(
                    claude_stop_has_no_other_owner(
                        owner,
                        catalog_loads,
                        session_id,
                        target,
                        &plan.launch.launch.cwd,
                    )?,
                    "AI Session permission respawn lost its binding"
                );
                let binding = self.claude_restart_binding(owner, session_id, &plan)?;
                self.launch_claude(
                    owner,
                    session_id,
                    terminal,
                    *plan,
                    binding,
                    claude_launch_targets,
                )
            }
            PermissionPhase::AwaitingIdentity {
                run_id,
                startup_until,
                consent_shown,
                outcome,
            } => {
                if let Some(Err(error)) = outcome {
                    return Ok(PermissionProgress::RestoreFailed(std::mem::take(error)));
                }
                if self.binding.is_none() && (self.switch.is_some() || self.fresh_route.is_some()) {
                    if self.profile == LaunchProfile::Antigravity && owner.agy_setup_prompt(session_id, run_id).is_some() {
                        *startup_until = Some(Instant::now());
                        if !*consent_shown && owner.advance_authorized_agy_setup(session_id,run_id,&options.shell_home)? {
                            return Ok(PermissionProgress::Pending);
                        }
                        return Ok(if std::mem::replace(consent_shown, true) {
                            PermissionProgress::Pending
                        } else {
                            PermissionProgress::ConsentPrompt
                        });
                    }
                }
                if let Some(expected) = &self.fresh_route {
                    owner.check_provider_startup(session_id,run_id)?;
                    if *startup_until > Some(Instant::now()) {return Ok(PermissionProgress::Pending);}
                    if let Some(meta)=owner.empty_launch(session_id,run_id) {
                        ensure!(agent_switch::bound_target(&meta)?==agent_switch::bound_target(expected)?
                            && meta["agentEndpointHash"]==expected["agentEndpointHash"]
                            && meta["agentEffort"]==expected["agentEffort"],"切换权限后模型与原卡不一致");
                        return Ok(PermissionProgress::Confirmed);
                    }
                    ensure!(startup_until.is_some_and(|until|Instant::now()<until+Duration::from_secs(15)),"未确认原卡模型");
                    return Ok(PermissionProgress::Pending);
                }
                if self.binding.is_none()
                    && let Some(switch) = &self.switch
                {
                    owner.check_provider_startup(session_id, run_id)?;
                    let (target, hash) = switch.selected();
                    let settings = if switch.reverting {
                        switch
                            .fresh_original
                            .as_ref()
                            .context("No original launch")?
                    } else {
                        &switch.requested_settings
                    };
                    if let Some(meta) = owner.empty_launch(session_id, run_id)
                        && agent_switch::bound_target(&meta)?.as_ref() == Some(target)
                        && meta["agentEndpointHash"] == hash
                        && meta["agentEffort"] == settings["agentEffort"]
                    {
                        return Ok(PermissionProgress::Confirmed);
                    }
                    ensure!(
                        startup_until
                            .is_some_and(|until| Instant::now() < until + Duration::from_secs(15)),
                        "目标模型尚未确认"
                    );
                    return Ok(PermissionProgress::Pending);
                }
                if self.switch.is_some() && self.binding.is_some() && self.profile != LaunchProfile::ClaudeCode {
                    owner.check_provider_startup(session_id, run_id)?;
                    if outcome.is_none() {
                        return Ok(PermissionProgress::Pending);
                    }
                }
                if self.profile != LaunchProfile::ClaudeCode {
                    if outcome.is_some() {
                        return Ok(PermissionProgress::Confirmed);
                    }
                    // Resumes settle on a matching hook. Fresh runs can be ready
                    // before the CLI assigns a conversation ID.
                    if let Some(until) = *startup_until {
                        if Instant::now() >= until {
                            owner
                                .finish_provider_startup(session_id, run_id)
                                .context("AI Session permission respawn failed")?;
                            return Ok(PermissionProgress::Confirmed);
                        }
                        owner
                            .check_provider_startup(session_id, run_id)
                            .context("AI Session permission respawn failed")?;
                    }
                    return Ok(PermissionProgress::Pending);
                }
                if let Some(until) = *startup_until {
                    if Instant::now() < until {
                        return Ok(PermissionProgress::Pending);
                    }
                    owner
                        .finish_provider_startup(session_id, run_id)
                        .context("AI Session permission respawn failed")?;
                    *startup_until = None;
                } else if outcome.is_none() {
                    let running = owner
                        .check_provider_startup(session_id, run_id)
                        .context("AI Session permission respawn failed");
                    if *consent_shown {
                        running
                            .context("Claude Code exited during bypass permissions confirmation")?;
                    } else {
                        running?;
                    }
                }
                if outcome.is_some() {
                    return Ok(PermissionProgress::Confirmed);
                }
                if !*consent_shown && owner.waiting_for_permission_consent(session_id) {
                    *consent_shown = true;
                    return Ok(PermissionProgress::ConsentPrompt);
                }
                Ok(PermissionProgress::Pending)
            }
        }
    }

    fn observe_identity(&mut self, identity: &Value) {
        if let PermissionPhase::AwaitingIdentity {
            run_id, outcome, ..
        } = &mut self.phase
            && outcome.is_none()
            && identity["runId"] == *run_id
            && self
                .binding
                .as_ref()
                .is_none_or(|binding| identity["bindingId"] == binding.id)
        {
            match identity["result"].as_str() {
                Some("confirmed") => {
                    if let Some(switch) = &self.switch {
                        let target = switch.selected().0;
                        let metadata = &identity["metadata"];
                        let same_conversation = match &self.binding {
                            Some(b) => identity["providerSessionId"] == b.provider_session_id,
                            None => self.profile == LaunchProfile::Antigravity && identity["providerSessionId"].is_string(),
                        };
                        if !same_conversation
                            || metadata["model"] != target.model
                            || (self.profile != LaunchProfile::ClaudeCode
                                && metadata["providerSource"] != target.source)
                            || if self.profile == LaunchProfile::ClaudeCode {
                                // The owner checked the live role alias before recording identity.
                                // The public identity event intentionally omits assignedRole.
                                metadata["providerConfigId"]
                                    != matou_native_core::provider_config::claude_reference(
                                        &target.source,
                                        &target.provider_id,
                                    )
                            } else {
                                metadata["providerConfigId"] != target.provider_id
                            }
                        {
                            *outcome = Some(Err("Model identity unconfirmed".into()));
                            return;
                        }
                    }
                    *outcome = Some(Ok(()));
                }
                Some("restore-failed") => {
                    *outcome = Some(Err(identity["restoreError"]
                        .as_str()
                        .unwrap_or("AI Session permission respawn failed")
                        .to_owned()));
                }
                _ => {}
            }
        }
    }

    fn claude_restart_binding(
        &self,
        owner: &ShellOwner,
        session_id: &str,
        plan: &PreparedClaudeLaunch,
    ) -> Result<Option<ProviderBinding>> {
        self.binding
            .as_ref()
            .map(|previous| {
                owner
                    .claude_binding(session_id)?
                    .filter(|binding| {
                        binding.id == previous.id
                            && binding.resumable
                            && binding.provider_session_id == previous.provider_session_id
                            && binding.metadata["permissionMode"] == self.mode
                            && plan.launch.permission_mode == self.mode
                    })
                    .context("AI Session permission respawn lost its binding")
            })
            .transpose()
    }

    fn launch_claude(
        &mut self,
        owner: &mut ShellOwner,
        session_id: &str,
        terminal: TerminalOptions,
        plan: PreparedClaudeLaunch,
        binding: Option<ProviderBinding>,
        targets: &mut HashMap<String, Value>,
    ) -> Result<PermissionProgress> {
        targets.insert(session_id.to_owned(), claude_target_metadata(&plan.launch));
        let run_id = owner.launch_claude_permission(
            session_id,
            terminal,
            plan,
            binding.as_ref(),
            self.switch.is_some(),
        )?;
        if let Some(carry)=self.claude_carry.take().and_then(|s|s.overrides) {
            owner.restore_claude_overrides(session_id,carry)?;
        }
        self.phase = PermissionPhase::AwaitingIdentity {
            run_id,
            startup_until: Some(Instant::now() + *PERMISSION_STARTUP_WINDOW),
            consent_shown: false,
            outcome: None,
        };
        Ok(PermissionProgress::Launched)
    }

    fn rollback_if_pending(&self, owner: &mut ShellOwner, session_id: &str) -> Result<()> {
        if self.switch.is_some() {
            return Ok(());
        }
        let pending = matches!(
            self.phase,
            PermissionPhase::Preparing(_)
                | PermissionPhase::StoppingClaudeBackground { .. }
                | PermissionPhase::AwaitingIdentity {
                    outcome: None | Some(Ok(())),
                    ..
                }
        );
        let antigravity_failed = self.profile == LaunchProfile::Antigravity
            && matches!(
                self.phase,
                PermissionPhase::AwaitingIdentity {
                    outcome: Some(Err(_)),
                    ..
                }
            );
        if self.profile != LaunchProfile::Codex
            && (pending || antigravity_failed)
            && let Some(binding) = &self.binding
        {
            owner.write_provider_permission(
                session_id,
                &binding.id,
                binding.metadata.get("permissionMode"),
            )?;
        }
        Ok(())
    }
}

pub(crate) fn normalize_provider_permission(
    profile: LaunchProfile,
    mode: &str,
) -> Option<&'static str> {
    let modes: &[&str] = match profile {
        LaunchProfile::Codex => return codex_permissions::normalize_mode(mode),
        LaunchProfile::Antigravity => antigravity_launch::MODES,
        LaunchProfile::ClaudeCode => &CLAUDE_PERMISSION_MODES,
        // Older callers sent these values even when the provider owned the setting.
        LaunchProfile::Shell | LaunchProfile::Dsh => {
            &["default", "acceptEdits", "plan", "bypassPermissions"]
        }
    };
    modes.iter().copied().find(|candidate| *candidate == mode)
}

fn permission_result(session_id: &str, mode: &str, error: Option<String>) -> Value {
    let mut result = json!({ "sessionId": session_id, "permissionMode": mode });
    if let Some(error) = error {
        result["error"] = json!(error);
    }
    result
}

struct CatalogLoad {
    provider: &'static str,
    provider_session_id: String,
    spawn_revision: Option<i64>,
    stopping: Option<CatalogStop>,
    takeover_from: Option<String>,
    source_stopped: bool,
    target_stopped: bool,
    failed_target_retiring: bool,
    antigravity_requests: Vec<u64>,
}

struct PendingClaudeBackgroundStop {
    stop: BackgroundStop,
    approval: ClaudeResumeApproval,
    launch: PreparedLaunch,
}

struct ClaudeResumeApproval {
    binding_id: String,
    binding_revision: Option<i64>,
    target: String,
    cwd: PathBuf,
    catalog_revision: Option<i64>,
    environment_operation: Option<String>,
}

impl ClaudeResumeApproval {
    fn is_current(
        &self,
        owner: &ShellOwner,
        id: &str,
        loads: &HashMap<String, CatalogLoad>,
        changes: &HashMap<String, EnvironmentChange>,
    ) -> Result<bool> {
        let same_environment = match (changes.get(id), &self.environment_operation) {
            (None, None) => true,
            (Some(change), Some(operation)) => {
                change.operation.operation_id == *operation
                    && matches!(change.phase, EnvironmentPhase::Launching { .. })
            }
            _ => false,
        };
        let same_catalog = match self.catalog_revision {
            Some(revision) => loads.get(id).is_some_and(|load| {
                load.provider == "claude-code"
                    && load.spawn_revision == Some(revision)
                    && load.provider_session_id == self.target
                    && load.stopping.is_none()
            }),
            None => !catalog_card_busy(loads, id),
        };
        Ok(same_environment
            && same_catalog
            && claude_stop_has_no_other_owner(owner, loads, id, &self.target, &self.cwd)?
            && owner.claude_binding(id)?.is_some_and(|binding| {
                binding.resumable
                    && binding.id == self.binding_id
                    && binding.provider_session_id == self.target
                    && binding.metadata["spawnRevision"].as_i64() == self.binding_revision
                    && self
                        .catalog_revision
                        .is_none_or(|revision| binding.metadata["spawnRevision"] == revision)
            }))
    }
}

fn claude_stop_has_no_other_owner(
    owner: &ShellOwner,
    loads: &HashMap<String, CatalogLoad>,
    id: &str,
    target: &str,
    cwd: &Path,
) -> Result<bool> {
    Ok(owner.can_launch_provider(id)
        && owner.session(id)?.is_some_and(|session| {
            session.archived_at.is_none()
                && session.kind == "claude-code"
                && Path::new(&session.cwd) == cwd
        })
        && !loads.iter().any(|(card, load)| {
            card != id
                && load.provider == "claude-code"
                && load.provider_session_id.eq_ignore_ascii_case(target)
        })
        && !owner.other_claude_binding_owner(id, target)?)
}

fn catalog_card_busy(loads: &HashMap<String, CatalogLoad>, id: &str) -> bool {
    loads.contains_key(id)
        || loads
            .values()
            .any(|load| load.takeover_from.as_deref() == Some(id))
}

fn ensure_codex_catalog_not_pending(
    loads: &HashMap<String, CatalogLoad>,
    session_id: &str,
    provider_session_id: &str,
) -> Result<()> {
    if let Some((owner, _)) = loads.iter().find(|(_, load)| {
        load.provider == "codex" && load.provider_session_id == provider_session_id
    }) {
        ensure!(owner != session_id, "正在载入当前卡片");
        bail!("Codex 会话正在载入另一张卡片");
    }
    Ok(())
}

struct CatalogStop {
    selection: CatalogReply,
    completion: Receiver<Result<()>>,
    source: bool,
}

struct CatalogLoadTarget {
    provider: &'static str,
    scene_id: String,
    session_id: String,
    provider_session_id: String,
}

enum CatalogRequest {
    Project(ProjectCatalogRequest),
    Index {
        cwd: String,
        workspace_root: Option<String>,
        load: Option<CatalogLoadTarget>,
    },
    Detail(CatalogDetailRequest),
    Recent(CatalogRecentRequest),
    CodexList {
        request_id: u64,
        cwd: String,
        options: codex_catalog::ListOptions,
    },
    CodexDetail {
        request_id: u64,
        cwd: String,
        provider_session_id: String,
        start: Option<i64>,
        around: Option<i64>,
        limit: Option<i64>,
    },
    CodexSearch {
        request_id: u64,
        cwd: String,
        provider_session_id: String,
        query: String,
        offset: Option<i64>,
        limit: Option<i64>,
    },
}

struct CatalogRecentRequest {
    session_id: String,
    cwd: String,
    provider_session_id: String,
}

impl CatalogRecentRequest {
    fn event(self, preview: Option<RecentReplies>) -> Event {
        Event::DeferredRecoveryPreview {
            session_id: self.session_id,
            cwd: self.cwd,
            preview,
        }
    }
}

struct CatalogDetailRequest {
    request_id: Option<u64>,
    cwd: String,
    workspace_root: Option<String>,
    provider_session_id: String,
    start_event_index: Option<i64>,
    limit: Option<i64>,
}

impl CatalogDetailRequest {
    fn result(self, result: Result<provider_catalog::SessionDetail, &'static str>) -> Value {
        let mut reply = match result {
            Ok(detail) => json!({
                "cwd": self.cwd, "providerSessionId": self.provider_session_id,
                "events": detail.events, "page": detail.page,
            }),
            Err(error) => json!({
                "cwd": self.cwd, "providerSessionId": self.provider_session_id, "error": error,
            }),
        };
        if let Some(request_id) = self.request_id {
            reply["provider"] = json!("claude-code");
            reply["requestId"] = json!(request_id);
        }
        reply
    }
}

struct CatalogSelection {
    provider_session_id: String,
    title: String,
    model: Option<String>,
    permission_mode: String,
    completed_turn: bool,
    source_cwd: String,
}

enum CatalogReply {
    Project {
        list: bool,
        result: Value,
    },
    Index {
        cwd: String,
        result: Result<provider_catalog::ProjectCatalog, &'static str>,
    },
    Load {
        cwd: String,
        target: CatalogLoadTarget,
        result: Result<CatalogSelection, &'static str>,
    },
    CodexList {
        request_id: u64,
        cwd: String,
        result: Result<codex_catalog::Page<codex_catalog::CatalogEntry>, &'static str>,
    },
    Detail(Value),
    Recent(Event),
}

fn codex_catalog_result(request_id: u64, cwd: &str, result: Result<Value, &'static str>) -> Value {
    let mut result = result.unwrap_or_else(|error| json!({"error": error}));
    result["provider"] = json!("codex");
    result["cwd"] = json!(cwd);
    result["requestId"] = json!(request_id);
    result
}

fn annotate_project_catalog_owners(
    owner: &ShellOwner,
    pending: &HashMap<String, CatalogLoad>,
    result: &mut Value,
) {
    let Some(provider) = result["provider"].as_str().map(str::to_owned) else {
        return;
    };
    let Some(rows) = result["sessions"].as_array_mut() else {
        return;
    };
    let ids: Vec<_> = rows
        .iter()
        .filter_map(|row| row["providerSessionId"].as_str())
        .collect();
    let Ok(mut owners) = owner.catalog_binding_owners(&provider, &ids) else {
        result["error"] = json!("Could not read provider session bindings");
        return;
    };
    for (card, load) in pending {
        if load.provider == provider
            && ids.contains(&load.provider_session_id.as_str())
            && let Ok(Some(session)) = owner.session(card)
        {
            owners
                .entry(load.provider_session_id.clone())
                .or_insert_with(|| json!({"sessionId": card, "title": session.title}));
        }
    }
    for row in rows {
        if let Some(bound) = row["providerSessionId"]
            .as_str()
            .and_then(|id| owners.remove(id))
        {
            row["loadedBy"] = bound;
        }
    }
}

fn start_provider_catalog(
    dsh_root: Option<PathBuf>,
    codex_root: Option<PathBuf>,
    antigravity_root: PathBuf,
) -> Result<(mpsc::SyncSender<CatalogRequest>, Receiver<CatalogReply>)> {
    let (requests, incoming) = mpsc::sync_channel::<CatalogRequest>(16);
    let (outgoing, replies) = mpsc::channel();
    let root = provider_catalog::projects_root();
    thread::Builder::new()
        .name("provider-catalog".into())
        .spawn(move || {
            let mut claude = provider_catalog::ProjectCatalogReader::default();
            let mut codex = codex_catalog::Catalog::new(codex_root);
            let mut dsh = dsh_root.map(DshSessionCatalog::new);
            let mut antigravity = AntigravityCatalog::new(antigravity_root);
            for request in incoming {
                let reply = match request {
                    CatalogRequest::Project(mut request) => {
                        let result = request.run(&mut codex, dsh.as_mut(), &mut antigravity);
                        CatalogReply::Project {
                            list: request.is_list(),
                            result: request.reply(result),
                        }
                    }
                    CatalogRequest::Index { cwd, workspace_root, load: None } => {
                        let result = claude.read(
                            root.as_deref(), &cwd, workspace_root.as_deref(), None,
                        );
                        CatalogReply::Index { cwd, result }
                    }
                    CatalogRequest::Index {
                        cwd,
                        workspace_root,
                        load: Some(target),
                    } => {
                        let id = target.provider_session_id.as_str();
                        let result = (|| {
                            if target.provider == "claude-code" {
                                let entry = claude
                                    .read(root.as_deref(), &cwd, workspace_root.as_deref(), Some(id))?
                                    .entries
                                    .into_iter()
                                    .next()
                                    .ok_or("Provider session was not found in this project")?;
                                return Ok(CatalogSelection {
                                    provider_session_id: entry.provider_session_id,
                                    title: entry.title,
                                    model: entry.launch_model,
                                    permission_mode: entry.permission_mode,
                                    completed_turn: false,
                                    source_cwd: entry.cwd,
                                });
                            }
                            let scope = project_scope(&cwd, workspace_root.as_deref())?;
                            let path = Path::new(&cwd);
                            match target.provider {
                                "codex" => {
                                    let entry = codex.load_in_project(&cwd, &scope, id)?;
                                    Ok(CatalogSelection {
                                        provider_session_id: entry.provider_session_id,
                                        title: entry.title,
                                        model: entry.model,
                                        permission_mode: entry.permission_mode.to_owned(),
                                        completed_turn: entry.has_completed_turn,
                                        source_cwd: entry.cwd.to_string_lossy().into_owned(),
                                    })
                                }
                                "dsh" => {
                                    let detail = dsh
                                        .as_mut()
                                        .ok_or("DSH session directory is unavailable")?
                                        .detail_in_project(path, &scope, id, dsh_catalog::DetailOptions {
                                            limit: Some(1), ..Default::default()
                                        })
                                        .map_err(|_| "DSH session is unreadable or belongs to another working directory")?;
                                    Ok(CatalogSelection {
                                        provider_session_id: detail.summary.provider_session_id,
                                        title: detail.summary.title,
                                        model: detail.summary.model,
                                        permission_mode: detail.summary.permission_mode.to_owned(),
                                        completed_turn: false,
                                        source_cwd: detail.summary.cwd,
                                    })
                                }
                                "antigravity" => {
                                    let detail = antigravity
                                        .detail_in_project(path, &scope, id, antigravity_catalog::DetailOptions {
                                            limit: Some(1), ..Default::default()
                                        })
                                        .map_err(|_| "Antigravity session history is unavailable in this working directory")?;
                                    Ok(CatalogSelection {
                                        provider_session_id: detail.summary.provider_session_id,
                                        title: detail.summary.title,
                                        model: None,
                                        permission_mode: detail.summary.permission_mode.to_owned(),
                                        completed_turn: false,
                                        source_cwd: detail.summary.cwd.to_string_lossy().into_owned(),
                                    })
                                }
                                _ => unreachable!("unsupported catalog provider"),
                            }
                        })();
                        CatalogReply::Load {
                            cwd,
                            target,
                            result,
                        }
                    }
                    CatalogRequest::CodexList {
                        request_id,
                        cwd,
                        options,
                    } => {
                        let result = codex.list(&cwd, &options);
                        CatalogReply::CodexList {
                            request_id,
                            cwd,
                            result,
                        }
                    }
                    CatalogRequest::CodexDetail {
                        request_id,
                        cwd,
                        provider_session_id,
                        start,
                        around,
                        limit,
                    } => {
                        let result = codex.detail(&cwd, &provider_session_id, start, around, limit);
                        let mut result = codex_catalog_result(request_id, &cwd, result);
                        result["providerSessionId"] = json!(provider_session_id);
                        CatalogReply::Detail(result)
                    }
                    CatalogRequest::CodexSearch {
                        request_id,
                        cwd,
                        provider_session_id,
                        query,
                        offset,
                        limit,
                    } => {
                        let result = codex
                            .search(&cwd, &provider_session_id, &query, offset, limit)
                            .map(|page| {
                                let mut result = json!(page.window);
                                result["hits"] = json!(page.items);
                                result
                            });
                        let mut result = codex_catalog_result(request_id, &cwd, result);
                        result["providerSessionId"] = json!(provider_session_id);
                        result["search"] = json!(true);
                        CatalogReply::Detail(result)
                    }
                    CatalogRequest::Recent(request) => {
                        let preview = provider_catalog::recent_replies(
                            root.as_deref(),
                            &request.cwd,
                            &request.provider_session_id,
                        )
                        .ok();
                        CatalogReply::Recent(request.event(preview))
                    }
                    CatalogRequest::Detail(request) => {
                        let result = if let Some(workspace_root) = request.workspace_root.as_deref() {
                            claude.detail(
                                root.as_deref(),
                                &request.cwd,
                                Some(workspace_root),
                                &request.provider_session_id,
                                request.start_event_index,
                                request.limit,
                            )
                        } else {
                            provider_catalog::detail(
                                root.as_deref(),
                                &request.cwd,
                                &request.provider_session_id,
                                request.start_event_index,
                                request.limit,
                            )
                        };
                        CatalogReply::Detail(request.result(result))
                    }
                };
                if outgoing.send(reply).is_err() {
                    break;
                }
            }
        })?;
    Ok((requests, replies))
}

fn catalog_load_error(session_id: &str, provider_session_id: &str, error: &anyhow::Error) -> Value {
    json!({"sessionId": session_id, "providerSessionId": provider_session_id, "error": error.to_string()})
}

fn fork_launch_error(error: &anyhow::Error) -> String {
    let detail = format!("{error:#}");
    error
        .downcast_ref::<ForkDisabledReason>()
        .map_or_else(|| detail.clone(), |reason| stored_failure(*reason, &detail))
}

fn report_session_launch_failure(
    owner: &mut ShellOwner,
    send: &async_channel::Sender<Event>,
    session_id: &str,
    recovering: bool,
    fresh_codex: bool,
    message: String,
) -> Result<RecoveryState> {
    report_session_launch_issue(
        owner,
        send,
        session_id,
        recovering,
        fresh_codex,
        message,
        None,
    )
}

fn report_session_launch_issue(
    owner: &mut ShellOwner,
    send: &async_channel::Sender<Event>,
    session_id: &str,
    recovering: bool,
    fresh_codex: bool,
    message: String,
    issue: Option<Value>,
) -> Result<RecoveryState> {
    if owner.pending_codex_fork(session_id)?.is_some() {
        let reason = if read_stored_failure(&message).is_some() {
            message
        } else {
            format!("Fork CLI could not start: {message}")
        };
        owner.fail_claude_fork(session_id, &reason)?;
        let message = read_stored_failure(&reason)
            .map(|(reason, _)| {
                reason
                    .message(current_interface_locale(Default::default()), false)
                    .to_owned()
            })
            .unwrap_or(reason);
        return report_launch_failure(send, session_id, true, message);
    }
    if let Some(binding) = owner
        .antigravity_binding(session_id)?
        .filter(|binding| binding.resumable)
        && owner
            .session(session_id)?
            .is_some_and(|session| session.kind == "antigravity")
    {
        owner.change_antigravity_restore(
            session_id,
            ClaudeRestore::FailToStart {
                binding_id: &binding.id,
                error: &message,
            },
        )?;
        return report_launch_failure(send, session_id, true, message);
    }
    if let Some(binding) = owner
        .dsh_binding(session_id)?
        .filter(|binding| binding.resumable)
    {
        owner.change_dsh_restore(
            session_id,
            ClaudeRestore::FailToStart {
                binding_id: &binding.id,
                error: &message,
            },
        )?;
        return report_launch_failure(send, session_id, true, message);
    }
    if owner
        .session(session_id)?
        .is_some_and(|session| session.kind == "codex")
    {
        if fresh_codex {
            return report_launch_failure(send, session_id, false, message);
        }
        let binding = owner.codex_binding(session_id)?;
        let binding_id = binding.as_ref().map_or("", |binding| binding.id.as_str());
        let reason = if message == codex_resume::MISSING {
            message
        } else {
            format!("provider process could not start: {message}")
        };
        owner.change_codex_restore(
            session_id,
            ClaudeRestore::FailToStart {
                binding_id,
                error: &reason,
            },
        )?;
        return report_launch_failure(send, session_id, true, reason);
    }
    if owner.pending_claude_fork(session_id)?.is_some()
        || owner.pending_antigravity_fork(session_id)?.is_some()
    {
        let reason = if read_stored_failure(&message).is_some() {
            message
        } else {
            format!("Fork CLI could not start: {message}")
        };
        owner.fail_claude_fork(session_id, &reason)?;
        let message = read_stored_failure(&reason)
            .map(|(reason, _)| {
                reason
                    .message(current_interface_locale(Default::default()), false)
                    .to_owned()
            })
            .unwrap_or(reason);
        return report_launch_failure(send, session_id, true, message);
    }
    if let Some(binding) = owner
        .claude_binding(session_id)?
        .filter(|binding| binding.resumable)
        && owner
            .session(session_id)?
            .is_some_and(|session| session.kind == "claude-code")
    {
        let reason = format!("provider process could not start: {message}");
        let issue = issue.map(|mut issue| {
            if binding.metadata["modelSelection"] == "exact" {
                issue["role"] = Value::Null;
            } else if issue["role"].is_null() {
                issue["role"] = json!(
                    binding.metadata["assignedRole"]
                        .as_str()
                        .or_else(|| binding.metadata["model"]
                            .as_str()?
                            .strip_prefix("matou-role/"))
                        .filter(|role| matou_native_core::claude_role_budget::CLAUDE_ROLES
                            .contains(role))
                );
            }
            for (key, fallback) in [("providerId", "providerConfigId"), ("model", "model")] {
                if issue[key].is_null() {
                    issue[key] = binding.metadata[fallback].clone();
                }
            }
            issue
        });
        if owner.fail_claude_with_issue(
            session_id,
            ClaudeRestore::FailToStart {
                binding_id: &binding.id,
                error: &reason,
            },
            issue.as_ref(),
        )? {
            return report_launch_failure(send, session_id, true, reason);
        }
    }
    report_launch_failure(send, session_id, recovering, message)
}

fn report_launch_failure(
    send: &async_channel::Sender<Event>,
    session_id: &str,
    recovering: bool,
    message: String,
) -> Result<RecoveryState> {
    let state = if recovering {
        RecoveryState::Failed(message.clone())
    } else {
        RecoveryState::StartFailed(message.clone())
    };
    send.send_blocking(Event::Recovery {
        session_id: session_id.to_owned(),
        state: state.clone(),
        history_gap: None,
    })?;
    send.send_blocking(Event::Diagnostic(message))?;
    Ok(state)
}

fn send_input(
    owner: &mut ShellOwner,
    input: PendingInput,
    promotions: &mut HashMap<String, ShellPromotion>,
    shell_submissions: &mut HashMap<String, PendingShellSubmission>,
    operations: &mut Vec<WorkerOperation>,
    send: &async_channel::Sender<Event>,
) -> Result<bool> {
    if let Some(promotion) = promotions.get_mut(&input.session_id) {
        promotion.inputs.push_back(input);
        return Ok(false);
    }
    let PendingInput {
        session_id,
        bytes,
        defer_ordering,
        ..
    } = input;
    if owner.suppress_terminal_write(&session_id) {
        return Ok(false);
    }
    let submits = bytes.iter().any(|byte| matches!(byte, b'\r' | b'\n'));
    let interaction = match bytes.as_slice() {
        [13] | [10] => Some("submit"),
        [3] | [4] => Some("control"),
        _ => None,
    };
    let (reply, result) = mpsc::channel();
    let mut pending = None;
    let request = if owner.tracks_shell_input(&session_id) {
        let submission = if submits {
            let (request, decision) = mpsc::channel();
            pending = Some(PendingShellSubmission {
                defer_ordering,
                record_on_match: interaction != Some("submit"),
                decision,
                following: VecDeque::new(),
            });
            Some(request)
        } else {
            None
        };
        WorkerCommand::WriteShellInput {
            bytes,
            origin: InputOrigin::User,
            submission,
            reply,
        }
    } else {
        WorkerCommand::Write {
            bytes,
            origin: InputOrigin::User,
            reply,
        }
    };
    if let Err(error) = owner.send(&session_id, request) {
        send.send_blocking(Event::Diagnostic(format!("{error:#}")))?;
        return Ok(false);
    }
    if submits {
        owner.context_user_submitted(&session_id);
    }
    operations.push((session_id.clone(), result, WorkerOperationKind::Input));
    if let Some(pending) = pending {
        shell_submissions.insert(session_id.clone(), pending);
    }

    // Enter or Ctrl+C is known as soon as the bytes are queued. Only a match
    // within a larger write needs the worker's decision to count as a submit.
    match interaction {
        Some(kind) => record_terminal_interaction(owner, &session_id, kind, defer_ordering, send),
        None => Ok(false),
    }
}

fn record_terminal_interaction(
    owner: &mut ShellOwner,
    session_id: &str,
    kind: &str,
    defer_ordering: bool,
    send: &async_channel::Sender<Event>,
) -> Result<bool> {
    if !owner.provider_allows_derivation(session_id) {
        return Ok(false);
    }
    match owner.record_interaction(session_id, kind, defer_ordering) {
        Ok(_) => Ok(true),
        Err(error) => {
            send.send_blocking(Event::Diagnostic(format!("{error:#}")))?;
            Ok(false)
        }
    }
}

fn workspace_is_invalid(paths: &BTreeMap<String, WorkspacePathState>, id: Option<&str>) -> bool {
    id.and_then(|id| paths.get(id))
        .is_some_and(|state| state.status == "invalid")
}

fn shell_ids(graph: &Value) -> impl Iterator<Item = &str> {
    graph["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|node| node["currentMode"] == "shell" && node.get("archivedAt").is_none())
        .filter_map(|node| node["sessionId"].as_str())
}

fn launchable_nodes(graph: &Value) -> impl Iterator<Item = &Value> {
    graph["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|node| {
            matches!(
                node["currentMode"].as_str(),
                Some("shell" | "claude-code" | "codex" | "dsh" | "antigravity")
            ) && node.get("archivedAt").is_none()
        })
}

fn launchable_ids(graph: &Value) -> impl Iterator<Item = &str> {
    launchable_nodes(graph).filter_map(|node| node["sessionId"].as_str())
}

fn unstarted_sessions(
    owner: &ShellOwner,
    graph: &Value,
    sessions: &HashSet<String>,
) -> Result<HashSet<String>> {
    let mut pending = HashSet::new();
    for node in launchable_nodes(graph).filter(|node| {
        node["environment"]["state"]
            .as_str()
            .is_none_or(|state| state == "ready")
    }) {
        let Some(id) = node["sessionId"]
            .as_str()
            .filter(|id| !sessions.contains(*id))
        else {
            continue;
        };
        if node["currentMode"] == "shell" {
            pending.insert(id.to_owned());
            continue;
        }
        if owner.fresh_sibling_session(id)? {
            pending.insert(id.to_owned());
            continue;
        }
        if node["currentMode"] == "antigravity" {
            if owner.pending_antigravity_fork(id)?.is_some()
                || owner
                    .antigravity_binding(id)?
                    .is_some_and(|binding| binding.resumable)
            {
                pending.insert(id.to_owned());
            }
            continue;
        }
        if node["currentMode"] == "dsh" {
            if owner
                .dsh_binding(id)?
                .is_some_and(|binding| binding.resumable)
            {
                pending.insert(id.to_owned());
            }
            continue;
        }
        if node["currentMode"] == "codex" {
            if owner.pending_codex_fork(id)?.is_some()
                || node["providerRestoreState"] != "failed"
                    && owner
                        .codex_binding(id)?
                        .is_some_and(|binding| binding.resumable)
            {
                pending.insert(id.to_owned());
            }
            continue;
        }
        if owner.pending_claude_fork(id)?.is_some() {
            pending.insert(id.to_owned());
            continue;
        }
        let binding = owner.claude_binding(id)?;
        if binding
            .as_ref()
            .is_some_and(|binding| binding.restore_state == "failed")
        {
            continue;
        }
        if binding.as_ref().is_some_and(|binding| binding.resumable)
            || (owner
                .session(id)?
                .is_some_and(|session| session.status == "created")
                && !owner.has_shell_run(id)?)
            || (binding.is_some()
                && owner
                    .session(id)?
                    .is_some_and(|session| session.status == "starting"))
        {
            pending.insert(id.to_owned());
        }
    }
    Ok(pending)
}

fn default_terminal_options() -> TerminalOptions {
    TerminalOptions::new(80, 24, 7, 14)
}

enum PreparedLaunch {
    Shell(String),
    ClaudeCode {
        launch: PreparedClaudeLaunch,
        fork_source: Option<String>,
        rebuild: Option<(String, String)>,
        continuation: Option<PreparedClaudeContinuation>,
        catalog_revision: Option<i64>,
    },
    Codex(CodexLaunch, Option<CodexResume>),
    Dsh(DshLaunch),
    Antigravity(antigravity_launch::LaunchPlan, AntigravityPermission),
    CodexFork,
}

struct PreparedClaudeContinuation {
    source_binding_id: String,
    source_provider_session_id: String,
    target_provider_session_id: String,
    target_transcript_path: PathBuf,
}

// A binding may be missing or stale before SessionStart confirms this launch.
fn claude_target_metadata(plan: &ClaudeLaunch) -> Value {
    json!({
        "providerConfigId": plan.provider_config_id,
        "model": plan.model_for_binding(),
        "assignedRole": plan.assigned_role,
        "effort": plan.effort,
        "modelSelection": plan.exact_model.then_some("exact"),
        "clearAssignmentEnvironment": plan.clear_assignment_environment,
    })
}

enum LaunchIntent<'a> {
    ModelRestart(&'a AgentTarget, &'a str, &'a Value),
    Start {
        allow_continuation: bool,
    },
    CatalogLoad {
        revision: i64,
    },
    Environment,
    /// Return from conversation mode using the handoff's launch decision.
    TerminalRelaunch {
        fresh: bool,
    },
    FreshCodex,
    ShellPromotion(InteractiveLaunch),
    PermissionRestart {
        fresh_mode: Option<&'a str>,
        previous_target: Option<&'a Value>,
    },
}

// Keep deletion checks and preference writes in one mutation order across
// the existing provider and preference workers.
static CLAUDE_ALLOCATION_WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn claude_provider_replacement(
    data_root: &Path,
    store: &ProviderConfigStore,
    id: &str,
) -> Result<Option<String>> {
    use matou_native_core::{
        claude_role_budget::CLAUDE_ROLES, provider_config::claude_effective_role,
    };

    let snapshot = store.snapshot()?;
    let database = startup::open_read_only(&data_root.join("matou.sqlite"))?;
    let preferences = read_claude_role_launch_preferences(&database);
    let active = snapshot["activeProviderIds"]["claude-code"]
        .as_str()
        .unwrap_or("anthropic-official");
    let rows = snapshot["providers"]["claude-code"]
        .as_array()
        .context("Missing Claude provider list")?;
    let active_row = rows.iter().find(|row| row["id"] == active);
    let effective = |role| {
        preferences
            .assignments
            .get(claude_effective_role(
                role,
                &preferences.assignments,
                active_row,
            ))
            .map_or(active, |target| &target.provider_id)
    };
    ensure!(
        !CLAUDE_ROLES.iter().any(|role| effective(role) == id)
            && preferences
                .web_search
                .as_ref()
                .is_none_or(|target| target.provider_id != id)
            && !(preferences.compaction["mode"] == "custom"
                && preferences.compaction["providerId"] == id),
        "{}",
        current_interface_locale(read_locale_preference(data_root)).text(
            "当前有模型分配正在使用此通道，请先在模型分配中更换后再删除。",
            "This provider is assigned to a model. Change the assignment before deleting it.",
        )
    );
    Ok((active == id).then(|| {
        let opus = effective("opus");
        rows.iter()
            .find(|row| row["id"] == opus)
            .or_else(|| rows.iter().find(|row| row["builtIn"] == true))
            .or_else(|| rows.iter().find(|row| row["id"] != id))
            .and_then(|row| row["id"].as_str())
            .unwrap_or("anthropic-official")
            .to_owned()
    }))
}

static ROLE_ASSIGNMENTS_REVISION: AtomicU64 = AtomicU64::new(0);

pub(crate) fn role_assignments_revision() -> u64 {
    ROLE_ASSIGNMENTS_REVISION.load(Ordering::Acquire)
}

pub(crate) fn load_role_preferences(data_root: &Path) -> ClaudeRoleLaunchPreferences {
    startup::open_read_only(&data_root.join("matou.sqlite"))
        .map(|db| read_claude_role_launch_preferences(&db))
        .unwrap_or_default()
}

/// Locale is available even before the database can be opened for recovery.
pub fn save_locale_preference(
    data_root: &Path,
    preference: LocalePreference,
) -> Result<InterfaceLocale> {
    use std::io::Write;

    std::fs::create_dir_all(data_root)?;
    let mut file = tempfile::NamedTempFile::new_in(data_root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    serde_json::to_writer(&mut file, &json!({ "preference": preference }))?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(data_root.join(LOCALE_FILE))?;
    Ok(current_interface_locale(preference))
}

fn time_zone_settings(
    data_root: &Path,
    setting: Option<&Value>,
) -> Result<TimeZoneSettingsSnapshot, TimeZoneSettingsError> {
    let time_zone = if let Some(setting) = setting {
        let setting = setting
            .as_str()
            .filter(|zone| valid_claude_time_zone(zone))
            .ok_or(TimeZoneSettingsError::InvalidRequest)?;
        open_role_assignments_writer(data_root)
            .and_then(|db| save_claude_time_zone(&db, setting, now()))
            .map_err(|_| TimeZoneSettingsError::Storage)?;
        setting.to_owned()
    } else {
        startup::open_read_only(&data_root.join("matou.sqlite"))
            .and_then(|db| read_claude_time_zone(&db))
            .map_err(|_| TimeZoneSettingsError::Storage)?
    };
    Ok(time_zone_snapshot(time_zone))
}

fn time_zone_snapshot(time_zone: String) -> TimeZoneSettingsSnapshot {
    let system_time_zone = system_time_zone();
    let auto_time_zone = automatic_time_zone(&system_time_zone, None).map(str::to_owned);
    static ZONES: LazyLock<Vec<String>> = LazyLock::new(available_time_zones);
    let mut zones = ZONES.clone();
    if !matches!(time_zone.as_str(), "auto" | "system") && !zones.contains(&time_zone) {
        zones.push(time_zone.clone());
    }
    TimeZoneSettingsSnapshot {
        time_zone,
        system_time_zone,
        auto_time_zone,
        zones,
    }
}

// A saved route still needs a live card and an accepted retry. Always finish
// the original request when either condition changes during the selection.
fn quota_retry_workspace(
    session: &str,
    request: u64,
    workspace: Result<Option<String>>,
    accept_retry: impl FnOnce() -> Result<bool>,
    applies: &mut HashSet<String>,
    replies: &mut Vec<(&'static str, u64, Result<Value>)>,
) -> Option<String> {
    let result = workspace.and_then(|workspace| {
        let workspace = workspace.context("卡片状态已变化，请重新选择账号")?;
        ensure!(accept_retry()?, "卡片状态已变化，请重新选择账号");
        Ok(workspace)
    });
    match result {
        Ok(id) => Some(id),
        Err(error) => {
            applies.remove(session);
            replies.push(("applyClaudeQuotaRecoveryResult", request, Err(error)));
            None
        }
    }
}

#[cfg(test)]
#[test]
fn quota_saved_but_retry_unavailable_finishes_request() {
    for (accepted, workspace) in [
        (false, Ok(Some("workspace".to_owned()))),
        (true, Ok(None)),
        (true, Err(anyhow!("workspace unavailable"))),
    ] {
        let mut applies = HashSet::from(["card".to_owned()]);
        let mut replies = Vec::new();
        let may_retry = matches!(workspace, Ok(Some(_)));
        let mut attempted = false;
        assert!(
            quota_retry_workspace(
                "card",
                47,
                workspace,
                || {
                    attempted = true;
                    Ok(accepted)
                },
                &mut applies,
                &mut replies
            )
            .is_none()
        );
        assert_eq!(attempted, may_retry);
        assert!(applies.is_empty());
        assert!(matches!(
            replies.as_slice(),
            [("applyClaudeQuotaRecoveryResult", 47, Err(_))]
        ));
    }
}

fn quota_recovery_options(
    root: &Path,
    store: &ProviderConfigStore,
    binding: &ProviderBinding,
    files: &[Value],
) -> Result<Value> {
    use matou_native_core::claude_role_budget::{CLAUDE_ROLE_LABELS, CLAUDE_ROLES};
    let issue = &binding.metadata["restoreIssue"];
    ensure!(
        binding.restore_state == "failed" && issue.is_object(),
        "这张卡没有可处理的账号恢复问题"
    );
    if binding.metadata["modelSelection"] == "exact" {
        return Ok(
            json!({"issue":issue,"currentProviderId":issue["providerId"],"role":null,
            "roleLabel":null,"applyAllowed":false,"options":[]}),
        );
    }
    let role = issue["role"].as_str().filter(|r| CLAUDE_ROLES.contains(r));
    let label = role
        .and_then(|r| CLAUDE_ROLES.iter().position(|key| *key == r))
        .map(|i| CLAUDE_ROLE_LABELS[i]);
    let preferences = load_role_preferences(root);
    let snapshot = store.snapshot()?;
    let providers = snapshot["providers"]["claude-code"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let active_id = snapshot["activeProviderIds"]["claude-code"].as_str();
    let active = providers.iter().find(|p| p["id"].as_str() == active_id);
    let effective = role.map(|r| {
        matou_native_core::provider_config::claude_effective_role(
            r,
            &preferences.assignments,
            active,
        )
    });
    let assigned = effective.and_then(|r| preferences.assignments.get(r));
    let current = if role.is_some() {
        assigned.map(|a| a.provider_id.as_str()).or(active_id)
    } else {
        issue["providerId"].as_str()
    };
    let native = native_role_catalog();
    let mut options = Vec::new();
    let mut best = None;
    for provider in providers {
        let Some(id) = provider["id"].as_str() else {
            continue;
        };
        let saved = assigned.filter(|a| a.provider_id == id);
        let mapping = &provider["modelMapping"];
        let mapped_role = role.map(|r| {
            if r == "fable" && mapping[r].as_str().unwrap_or("").is_empty() {
                "opus"
            } else {
                r
            }
        });
        let official = provider["builtIn"] == true
            && provider.get("modelMetadata").is_none()
            && provider["endpoint"]
                .as_str()
                .is_some_and(|url| url.trim_end_matches('/') == "https://api.anthropic.com");
        let model = saved
            .map(|a| a.model.as_str())
            .or_else(|| {
                mapped_role
                    .and_then(|r| mapping[r].as_str())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                if !official {
                    return None;
                }
                let r = role.unwrap_or("opus");
                let prefix = format!("claude-{r}-");
                native
                    .iter()
                    .filter_map(|m| m["id"].as_str())
                    .find(|m| *m == r || m.starts_with(&prefix))
            })
            .or_else(|| {
                provider["model"]
                    .as_str()
                    .filter(|m| !m.is_empty() && *m != "CLI 默认")
            })
            .or_else(|| {
                (issue["providerId"] == id)
                    .then(|| issue["model"].as_str())
                    .flatten()
                    .filter(|m| !m.starts_with("matou-"))
            })
            .or_else(|| {
                role.is_none()
                    .then(|| {
                        provider["subscription"]["modelMetadata"]
                            .as_array()?
                            .first()?["id"]
                            .as_str()
                    })
                    .flatten()
            });
        let Some(model) = model else { continue };
        let effort = saved
            .and_then(|a| a.effort.as_deref())
            .or_else(|| mapped_role.and_then(|r| provider["effortMapping"][r].as_str()))
            .or_else(|| provider["reasoningEffort"].as_str())
            .unwrap_or("follow");
        let target = json!({"providerId":id,"model":model,"effort":effort});
        if validate_claude_role_assignments(root, &json!({(role.unwrap_or("opus")): target}))
            .is_err()
        {
            continue;
        }
        let subscription = provider["kind"] == "subscription";
        let info = if subscription {
            let Some(row) = store.subscription(id)? else {
                continue;
            };
            crate::subscription_service::recovery_account(&row, files)
        } else {
            let configured = provider["hasApiKey"] == true
                && provider["endpoint"]
                    .as_str()
                    .and_then(|s| url::Url::parse(s).ok())
                    .is_some_and(|url| url.has_host() && matches!(url.scheme(), "http" | "https"));
            json!({"status":if configured {"available"} else {"unavailable"}})
        };
        let available = info["status"] == "available";
        let text = match info["status"].as_str() {
            Some("available") if subscription => "可用",
            Some("available") => "无额度限制",
            Some("quota") => "额度用尽",
            Some("sign-in") => "需要重新登录",
            Some("disabled") => "已禁用",
            _ => "不可用",
        };
        let rank = (
            !available,
            binding.metadata["providerConfigId"] != id,
            !preferences
                .assignments
                .iter()
                .any(|(r, a)| Some(r.as_str()) != role && a.provider_id == id),
            subscription,
        );
        if best.is_none_or(|(old, _)| rank < old) {
            best = Some((rank, options.len()));
        }
        options.push(json!({"providerId":id,"providerName":provider["name"],"kind":if subscription {"subscription"} else {"api"},
            "model":model,"effort":effort,"available":available,"status":info["status"],"statusText":text,"retryAt":info["retryAt"],"recommended":false,"usage":info["usage"]}));
    }
    if let Some((_, index)) = best {
        options[index]["recommended"] = json!(true);
    }
    Ok(
        json!({"issue":issue,"currentProviderId":current,"role":role,"roleLabel":label,"applyAllowed":role.is_some() && options.iter().any(|option| option["available"] == true),"options":options}),
    )
}

fn save_quota_role(root: &Path, role: &str, target: &Value) -> Result<()> {
    // Run on the same queue as Settings saves and launch snapshots.
    let db = startup::open_read_only(&root.join("matou.sqlite"))?;
    let mut assignments =
        serde_json::to_value(read_claude_role_launch_preferences(&db).assignments)?;
    assignments[role] = target.clone();
    save_role_assignments_inner(root, 0, &assignments, None, None, None)?;
    Ok(())
}

pub(crate) fn native_role_catalog() -> Vec<Value> {
    claude_model_catalog::models()
        .into_iter()
        .filter_map(|model| serde_json::to_value(model).ok())
        .collect()
}

#[cfg(test)]
pub(crate) fn save_role_assignments(
    data_root: &Path,
    request_id: u64,
    value: &Value,
    web_search: Option<&Value>,
    compaction: Option<&Value>,
) -> Result<ClaudeModelPreferencesReply> {
    save_role_assignments_inner(data_root, request_id, value, web_search, compaction, None)
}

pub(crate) fn save_role_assignments_inner(
    data_root: &Path,
    request_id: u64,
    value: &Value,
    web_search: Option<&Value>,
    compaction: Option<&Value>,
    allocation: Option<(&ProviderConfigStore, Option<&str>)>,
) -> Result<ClaudeModelPreferencesReply> {
    let _guard = CLAUDE_ALLOCATION_WRITES.lock().unwrap();
    let assignments = if value.is_null() && compaction.is_some() && web_search.is_none() {
        load_role_preferences(data_root).assignments
    } else {
        validate_claude_role_assignments(data_root, value)?
    };
    let search_patch = web_search
        .map(|target| {
            if target.is_null() {
                Ok(None)
            } else {
                validate_claude_web_search(data_root, target, &assignments, &native_role_catalog)
                    .map(Some)
            }
        })
        .transpose()?;
    let compaction_patch = compaction
        .map(|target| {
            if target.is_null() {
                Ok(None)
            } else {
                validate_claude_compaction(data_root, target, &native_role_catalog).map(Some)
            }
        })
        .transpose()?;
    let save_preferences = || {
        let mut connection = open_role_assignments_writer(data_root)?;
        save_claude_model_preferences(
            &mut connection,
            &assignments,
            search_patch.as_ref().map(Option::as_ref),
            compaction_patch.as_ref().map(Option::as_ref),
            now(),
        )
    };
    let (saved_search, saved_compaction) = (|| {
        if let Some((store, all)) = allocation {
            use matou_native_core::claude_role_budget::CLAUDE_ROLES;
            let complete = assignments.len() == CLAUDE_ROLES.len();
            if let Some(id) = all {
                ensure!(
                    assignments.is_empty()
                        || (complete
                            && assignments.values().all(|target| target.provider_id == id)),
                    "Apply to all requires one provider for every tier"
                );
                return store.save_claude_allocation(id, assignments.is_empty(), save_preferences);
            }
            // Keep the prior fallback if a legacy tier still lacks a concrete
            // model. Moving it to Opus here would silently reassign that tier.
            if complete && let Some(opus) = assignments.get("opus") {
                return store.save_claude_allocation(&opus.provider_id, false, save_preferences);
            }
        }
        save_preferences()
    })()
    .context("保存未确认，请重试。原选择已保留。")?;
    ROLE_ASSIGNMENTS_REVISION.fetch_add(1, Ordering::Release);
    Ok(ClaudeModelPreferencesReply {
        roles: ClaudeRoleAssignmentsReply {
            request_id,
            assignments: Some(assignments),
            web_search: if web_search.is_some() {
                Some(saved_search)
            } else {
                saved_search.map(Some)
            },
            error: None,
        },
        compaction: Some(saved_compaction),
    })
}

fn open_role_assignments_writer(data_root: &Path) -> Result<Connection> {
    // The host holds the database lease. The worker writes the preferences row
    // through its own configured connection to the existing database.
    let connection = Connection::open_with_flags(
        data_root.join("matou.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?;
    configure_connection(&connection)?;
    Ok(connection)
}

fn prepare_launch(
    owner: &ShellOwner,
    options: &LaunchOptions,
    session_id: &str,
    intent: LaunchIntent<'_>,
    role_requests: &Sender<RoleAssignmentsRequest>,
) -> Result<Receiver<Result<PreparedLaunch>>> {
    let session = owner
        .session(session_id)?
        .context("read the authoritative session")?;
    let (send, receive) = mpsc::channel();
    let fresh_handoff = matches!(intent, LaunchIntent::TerminalRelaunch { fresh: true });
    match session.kind.as_str() {
        "shell" => {
            let candidates = if matches!(intent, LaunchIntent::Environment) {
                vec![session.cwd]
            } else {
                owner.shell_directory_candidates(session_id, &options.shell_home)?
            };
            thread::Builder::new()
                .name("shell-directory".into())
                .spawn(move || {
                    let directory = candidates.into_iter().find(|path| Path::new(path).is_dir());
                    let _ = send.send(
                        directory
                            .map(PreparedLaunch::Shell)
                            .context("no usable Shell launch directory"),
                    );
                })?;
        }
        "claude-code" => {
            let direct = match intent {
                LaunchIntent::ModelRestart(_, _, settings) if settings["directModel"] == true => Some(settings["effort"].clone()),
                _ => None,
            };
            let empty_role=matches!(intent,LaunchIntent::ModelRestart(_,_,settings) if settings["emptyRoleSession"]==true);
            let model_restart = match intent {
                LaunchIntent::ModelRestart(target, stamp, settings) => Some((
                    target.clone(),
                    stamp.to_owned(),
                    settings["assignedRole"].clone(),
                )),
                _ => None,
            };
            // A promoted card always starts a new conversation even if old
            // data for this session ID includes a provider binding.
            let (binding, fork) = if matches!(intent, LaunchIntent::ShellPromotion(_)) {
                ensure!(
                    owner.pending_claude_fork(session_id)?.is_none(),
                    "Shell card has an unconfirmed fork"
                );
                (None, None)
            } else {
                (
                    owner.claude_binding(session_id)?,
                    owner.pending_claude_fork(session_id)?,
                )
            };
            let fork_source = fork
                .as_ref()
                .map(|fork| owner.verify_fork_source(fork))
                .transpose()?;
            let mut metadata = binding
                .as_ref()
                .map_or(Value::Null, |binding| binding.metadata.clone());
            if let Some((selections, _)) = owner.claude_handoff_metadata(session_id) {
                metadata = selections;
            }
            let mut remembered = false;
            if let LaunchIntent::ShellPromotion(InteractiveLaunch {
                profile: LaunchProfile::ClaudeCode,
                mode,
            }) = intent
            {
                metadata = json!({"permissionMode": mode});
            }
            let resume_id = if fresh_handoff {
                ensure!(fork.is_none(), "Card has an unconfirmed fork");
                None
            } else if let LaunchIntent::PermissionRestart {
                fresh_mode: Some(mode),
                previous_target,
            } = intent
            {
                ensure!(fork.is_none(), "Card has an unconfirmed fork");
                if binding.as_ref().is_none_or(|binding| !binding.resumable)
                    && let Some(target) = previous_target
                {
                    metadata = target.clone();
                    remembered = true;
                }
                if !metadata.is_object() {
                    metadata = json!({});
                }
                metadata["permissionMode"] = json!(mode);
                None
            } else {
                binding
                    .as_ref()
                    .filter(|binding| binding.resumable)
                    .map(|binding| binding.provider_session_id.clone())
            };
            if model_restart.is_some() {
                ensure!(
                    fork.is_none() && resume_id.is_some(),
                    "Claude switch lost original conversation"
                );
            }
            let catalog_revision = if let LaunchIntent::CatalogLoad { revision } = intent {
                ensure!(
                    fork.is_none() && resume_id.is_some() && metadata["spawnRevision"] == revision,
                    "Claude launch has no current catalog binding"
                );
                Some(revision)
            } else {
                None
            };
            let fresh_launch = fork.is_none()
                && resume_id.is_none()
                && (fresh_handoff
                    || matches!(
                        intent,
                        LaunchIntent::Start { .. }
                            | LaunchIntent::Environment
                            | LaunchIntent::ShellPromotion(_)
                    ));
            let continuation_source = if matches!(
                intent,
                LaunchIntent::Start {
                    allow_continuation: true
                }
            ) && !fresh_launch
                && fork.is_none()
                && let Some(binding) = binding.filter(|binding| {
                    binding.resumable && binding.metadata.get("catalogRollback").is_none()
                })
                && owner
                    .empty_claude_fork_parent(session_id, &binding)?
                    .is_none()
            {
                Some((binding.id, binding.provider_session_id))
            } else {
                None
            };
            let (reply, role_preferences) = mpsc::channel();
            // Every new PTY captures its own preferences. Use the save queue
            // so a prior save is visible before its reply reaches the client.
            role_requests.send(RoleAssignmentsRequest::ForLaunch(reply))?;
            let permission_fresh = matches!(
                intent,
                LaunchIntent::PermissionRestart {
                    fresh_mode: Some(_),
                    ..
                }
            );
            let data_root = options.data_root.clone();
            let environment = owner.launch_environment();
            let subscriptions = owner.subscriptions.clone();
            let codex_exit = owner
                .egress()
                .exit_country(Family::ChatgptSubscription)
                .map(str::to_owned);
            thread::Builder::new()
                .name("claude-launch".into())
                .spawn(move || {
                    let terminal = default_terminal_options();
                    let cwd = Path::new(&session.cwd);
                    let result = (|| {
                        let preferences = role_preferences.recv()?;
                        if let (Some((target,_,_)),Some(effort)) = (&model_restart,&direct) {
                            ensure!(metadata["providerConfigId"] == target.provider_id, "Claude provider changed");
                            metadata = json!({"permissionMode":metadata["permissionMode"],"providerConfigId":target.provider_id,
                                "modelSelection":"exact","model":target.model,"effort":effort});
                        } else if let Some((target,_,role)) = &model_restart {
                            let role=role.as_str().context("Missing Claude role")?;
                            ensure!(agent_switch::matches_role(&preferences.assignments,role,target),"Claude assignment changed");
                            metadata = json!({"permissionMode":metadata["permissionMode"],"providerConfigId":matou_native_core::provider_config::claude_reference(&target.source,&target.provider_id),
                                "assignedRole":role,"model":target.model});
                        }
                        let continuation = continuation_source.and_then(
                            |(source_binding_id, source_provider_session_id)| {
                                let root = crate::owner::claude_projects_for(cwd, &environment)?;
                                let verified = provider_catalog::resolve_claude_continuation(
                                    &root,
                                    cwd,
                                    &source_provider_session_id,
                                )?;
                                Some(PreparedClaudeContinuation {
                                    source_binding_id,
                                    source_provider_session_id,
                                    target_provider_session_id: verified.target_id,
                                    target_transcript_path: verified.transcript_path,
                                })
                            },
                        );
                        let prepare_routes = |launch| match &subscriptions {
                            Some(service) if fork.is_some() => {
                                service.prepare_fork_session(launch, &preferences)
                            }
                            Some(service) => service.prepare_session(launch, &preferences),
                            None => {
                                ensure!(
                                    launch.gateway.as_ref().is_none_or(|gateway| {
                                        !gateway.requires_subscription_service()
                                    }),
                                    LaunchIssue::ServiceNotStarted.localized(
                                        current_interface_locale(read_locale_preference(
                                            &data_root
                                        ))
                                    )
                                );
                                Ok(launch.into())
                            }
                        };
                        let prepare = |binding, target| {
                            prepare_managed_claude_launch(
                                &data_root,
                                cwd,
                                binding,
                                target,
                                environment.clone(),
                                terminal.cols,
                                terminal.rows,
                            )
                        };
                        let mut launch = if let Some((fork, (source_cwd, source_failed))) =
                            fork.as_ref().zip(fork_source)
                        {
                            let source_id = fork.source_id.as_str();
                            if source_failed {
                                let source_cwd = Path::new(&source_cwd);
                                provider_catalog::verify_fork_history(
                                    crate::owner::claude_projects_for(source_cwd, &environment)
                                        .as_deref(),
                                    source_cwd,
                                    source_id,
                                )?;
                            }
                            // An inherited plan must pass the same gateway and subscription
                            // preparation as the actual launch. A failed source uses defaults.
                            let inherited = (!source_failed)
                                .then(|| -> Result<_> {
                                    let mut launch = prepare(
                                        &fork.metadata,
                                        Some(ClaudeTarget::Fork(source_id)),
                                    )?;
                                    launch.capture_restart_gateway(
                                        &preferences,
                                        &native_role_catalog,
                                        &environment,
                                    )?;
                                    matou_native_core::provider_launch::validate_claude_fork_model(
                                        &launch,
                                        &fork.metadata,
                                        &native_role_catalog,
                                    )?;
                                    prepare_routes(launch)
                                })
                                .transpose();
                            if let Ok(Some(launch)) = inherited {
                                launch
                            } else {
                                let permission =
                                    json!({"permissionMode": fork.metadata["permissionMode"]});
                                let prepare_default = || -> Result<_> {
                                    matou_native_core::provider_launch::validate_claude_fork_roles(
                                        &data_root,
                                        &preferences,
                                        &native_role_catalog,
                                    )?;
                                    let mut launch = prepare(
                                        &permission,
                                        Some(ClaudeTarget::New {
                                            assignments: Some(&preferences.assignments),
                                            budget_preferences: Some((
                                                &preferences,
                                                &native_role_catalog,
                                            )),
                                            infer_unmatched_role: false,
                                        }),
                                    )?;
                                    matou_native_core::provider_launch::validate_claude_fork_model(
                                        &launch,
                                        &permission,
                                        &native_role_catalog,
                                    )?;
                                    launch.launch.argv.extend([
                                        "--resume".into(),
                                        source_id.into(),
                                        "--fork-session".into(),
                                    ]);
                                    prepare_routes(launch)
                                };
                                prepare_default().map_err(|error| {
                                    if error.is::<ForkDisabledReason>()
                                        || error.is::<std::io::Error>()
                                        || error
                                            .to_string()
                                            .starts_with("未检测到 Claude Code（命令：")
                                    {
                                        error
                                    } else {
                                        error.context(ForkDisabledReason::NoAvailableModel)
                                    }
                                })?
                            }
                        } else {
                            let resume = continuation
                                .as_ref()
                                .map(|plan| plan.target_provider_session_id.as_str())
                                .or(resume_id.as_deref());
                            let target = if model_restart.is_some() && direct.is_none() {
                                if empty_role {
                                    let id=resume.context("Missing new Claude ID")?;
                                    let projects=crate::owner::claude_projects_for(cwd,&environment).context("Unknown Claude profile")?;
                                    ensure!(provider_catalog::claude_session_absent(&projects,cwd,id),"Claude history appeared during switch");
                                }
                                Some(ClaudeTarget::SwitchRole {
                                    empty:empty_role,
                                    id: resume.context("Missing Claude conversation")?,
                                    preferences: &preferences,
                                    native_catalog: &native_role_catalog,
                                })
                            } else if fresh_launch {
                                Some(ClaudeTarget::New {
                                    assignments: Some(&preferences.assignments),
                                    budget_preferences: Some((&preferences, &native_role_catalog)),
                                    infer_unmatched_role: true,
                                })
                            } else if catalog_revision.is_some() {
                                Some(ClaudeTarget::CatalogLoad {
                                    id: resume_id.as_deref().expect("current catalog binding"),
                                    preferences: &preferences,
                                    native_catalog: &native_role_catalog,
                                })
                            } else if permission_fresh || resume.is_some() {
                                Some(ClaudeTarget::Restart {
                                    resume_id: resume,
                                    remembered,
                                    preferences: &preferences,
                                    native_catalog: &native_role_catalog,
                                })
                            } else {
                                None
                            };
                            let mut launch = prepare(&metadata, target)?;
                            if target.is_none() {
                                launch.capture_restart_gateway(
                                    &preferences,
                                    &native_role_catalog,
                                    &environment,
                                )?;
                            }
                            let prepared = prepare_routes(launch)?;
                            if let Some((requested, stamp, _)) = &model_restart {
                                // Subscription preparation may update launch details. Confirm
                                // the plan that will actually be handed to the PTY.
                                let launch = &prepared.launch;
                                let store = ProviderConfigStore::new(&data_root, ProviderConfigLocale::En);
                                let projection = launch.gateway.as_ref().context("Claude lost managed route")?;
                                if direct.is_some() {
                                    let route = store.resolve_agent("claude-code", requested)?;
                                    let source = projection.source.as_ref().context("Missing direct Claude source")?;
                                    ensure!(launch.provider_config_id == requested.provider_id
                                        && launch.model_for_binding() == requested.model && launch.assigned_role.is_none()
                                        && projection.role_assignments().is_empty()
                                        && route.endpoint_hash() == *stamp
                                        && source.endpoint.as_str().trim_end_matches('/') == route.endpoint.trim_end_matches('/')
                                        && source.via_chat == route.via_chat && source.upstream_protocol == route.upstream_protocol && source.api_key == route.api_key,
                                        "Claude direct destination changed");
                                } else {
                                let role = metadata["assignedRole"].as_str().context("Unknown role")?;
                                let (actual, _) = agent_switch::claude_stamp(
                                    &store, None, projection, requested, role, 0,
                                ).context("Claude switch route unavailable")?;
                                ensure!(launch.provider_config_id == metadata["providerConfigId"]
                                    && launch.model_for_binding() == requested.model
                                    && launch.assigned_role == Some(role) && actual == *stamp,
                                    "Claude switch destination changed");
                                }
                            }
                            prepared
                        };
                        let zone = startup::open_read_only(&data_root.join("matou.sqlite"))
                            .and_then(|db| read_claude_time_zone(&db))
                            .unwrap_or_else(|_| "auto".into());
                        launch.launch.project_time_zone_with_exit(
                            &zone,
                            &system_time_zone(),
                            codex_exit.as_deref(),
                        );
                        Ok(PreparedLaunch::ClaudeCode {
                            launch,
                            fork_source: fork.map(|fork| fork.source_id),
                            rebuild: None,
                            continuation,
                            catalog_revision,
                        })
                    })();
                    let _ = send.send(result);
                })?;
        }
        "antigravity" => {
            let mut environment = owner.launch_environment();
            let shell_home = options.shell_home.clone();
            let catalog_root = antigravity_catalog::catalog_root(&shell_home, &environment);
            let fork = owner.pending_antigravity_fork(session_id)?;
            let fork_source = fork
                .as_ref()
                .map(|fork| owner.verify_fork_source(fork))
                .transpose()?;
            let (mode, metadata) = if let LaunchIntent::ModelRestart(_,_,settings)=intent && settings["freshPermission"].is_string() {
                ensure!(fork.is_none() && owner.antigravity_binding(session_id)?.is_none(),"Conversation already started");
                (AntigravityMode::Fresh,settings.clone())
            } else if let LaunchIntent::ShellPromotion(launch) = intent {
                (
                    AntigravityMode::Fresh,
                    json!({"permissionMode": launch.mode}),
                )
            } else if let LaunchIntent::PermissionRestart {
                fresh_mode: Some(mode),
                ..
            } = intent
            {
                let model = owner
                    .antigravity_binding(session_id)?
                    .and_then(|binding| binding.metadata.get("model").cloned());
                (
                    AntigravityMode::Fresh,
                    json!({"permissionMode": mode, "model": model}),
                )
            } else if fresh_handoff {
                ensure!(fork.is_none(), "Card has an unconfirmed fork");
                let metadata = owner
                    .antigravity_binding(session_id)?
                    .map_or(Value::Null, |binding| binding.metadata);
                (AntigravityMode::Fresh, metadata)
            } else if let Some(fork) = fork {
                (AntigravityMode::Fork(fork.source_id), fork.metadata)
            } else {
                match owner.antigravity_binding(session_id)? {
                    Some(binding) if binding.resumable => (
                        AntigravityMode::Resume(binding.provider_session_id),
                        binding.metadata,
                    ),
                    Some(binding) if owner.fresh_sibling_session(session_id)? => {
                        (AntigravityMode::Fresh, binding.metadata)
                    }
                    _ => (AntigravityMode::Fresh, Value::Null),
                }
            };
            let environment_handoff = matches!(intent, LaunchIntent::Environment);
            let switch = match intent {
                LaunchIntent::ModelRestart(target, hash, settings) => {
                    Some((target.clone(), hash.to_owned(), settings.clone()))
                }
                _ => None,
            };
            let fresh_default = matches!(mode, AntigravityMode::Fresh)
                && matches!(
                    intent,
                    LaunchIntent::ShellPromotion(_) | LaunchIntent::Start { .. }
                )
                && owner.antigravity_binding(session_id)?.is_none();
            let root = options.data_root.clone();

            let access = owner.subscription_access();
            thread::Builder::new().name("antigravity-launch".into()).spawn(move || {
                let result = (|| {
                    let cwd = Path::new(&session.cwd);
                    let store=ProviderConfigStore::new(&root,ProviderConfigLocale::En);
                    let switch_official = switch.as_ref().and_then(|(target, _, settings)| {
                        (target.source == antigravity_launch::OAUTH
                            && antigravity_launch::official_binding(settings).is_some())
                        .then(|| settings.clone())
                    });
                    let route=agent_switch::route_for_launch(&store,&metadata,&mode,switch,fresh_default)?;
                    let summary=store.agy_summary(if fresh_default {None}else{Some(&metadata)})?;
                    ensure!(ProviderConfigStore::AGY_MANAGED || (summary.is_none()
                        && !metadata["agentSharedWindow"].is_number()
                        && !metadata["agentContextWindow"].is_number()),
                        "Cannot restore managed Antigravity settings on this platform");
                    if !environment_handoff && let AntigravityMode::Resume(id) = &mode {
                        let mut catalog = AntigravityCatalog::new(&catalog_root);
                        ensure!(
                            matches!(catalog.recovery_candidate(cwd, id), Ok(RecoveryCandidate::AwaitingIdentity(_))),
                            "Antigravity session history is unavailable in this working directory"
                        );
                    }
                    antigravity_launch::prepare_environment(&shell_home,&mut environment)?;
                    let model = metadata["model"].as_str();
                    let model = if let AntigravityMode::Fork(id) = &mode
                        && let Some((source_cwd, source_failed)) = fork_source
                    {
                        if source_failed {
                            AntigravityCatalog::new(catalog_root)
                                .verify_fork_history(Path::new(&source_cwd), id)?;
                        }
                        model.filter(|model| !source_failed
                            && antigravity_launch::valid_model_override(model)
                            && matou_native_core::dispatch_model_catalog::antigravity_model_available(
                                cwd, &environment, model,
                            ) != Some(false))
                    } else if route.is_none() && matches!(mode, AntigravityMode::Resume(_)) {
                        antigravity_launch::native_resume_model(&metadata)
                    } else {
                        model
                    };
                    let permission = AntigravityPermission::from_saved(metadata["permissionMode"].as_str().unwrap_or_default());

                    let verify_source = route.is_some() && matches!(mode, AntigravityMode::Resume(_))
                        && (metadata["providerSource"] == antigravity_launch::OAUTH
                            || antigravity_launch::official_binding(&metadata).is_some());
                    let mut launch = antigravity_launch::prepare_with_access(antigravity_launch::LaunchInput {
                        cwd, settings_path: None, model, permission, mode,
                        inherited_environment: environment, run_environment: Default::default(),
                    },route,access.clone())?;
                    if ProviderConfigStore::AGY_MANAGED && (launch.route.is_some() || summary.is_some()) {
                        if launch.route.is_none() {
                            launch.native_summary_profile(&shell_home)?;
                        }
                        let target = launch.route.as_ref().map(|(target, _, _)| target.clone());
                        let catalog = |write| match &target {
                            Some(target) => store.agy_catalog_for(&shell_home, target, write),
                            None => store.agy_catalog(&shell_home, write),
                        };
                        let windows = catalog(false)?;
                        if launch.route.is_some() {
                            launch.use_shared_models(&shell_home, &windows, &metadata)?;
                        }
                        ensure!(catalog(true)? == windows, "Model catalog changed");
                        if launch.preferences.is_null() {
                            launch.preferences = json!({});
                        }
                        if let Some(summary) = summary {
                            if (fresh_default && store.agy_auto_compaction(&summary.target)?)
                                || (matches!(launch.mode, AntigravityMode::Resume(_)) && metadata["agentAutoCompaction"] == true)
                            {
                                launch.preferences["agentAutoCompaction"] = json!(true);
                                launch.preferences["agentSummaryCapacity"] = json!(windows.get(&summary.target.model));
                            }
                            launch.preferences["agentCompaction"] = json!(summary.target);
                            launch.preferences["agentCompactionHash"] = json!(summary.endpoint_hash());
                            if summary.via_chat { launch.preferences["agentCompactionViaChat"] = json!(true); }
                            launch.preferences["agentCompactionEffort"] = json!(summary.effort);
                        }
                        if let Some(official_meta) = &switch_official {
                            launch.preferences["agentOfficial"] = official_meta["agentOfficial"].clone();
                            if official_meta["expectedModelDisplay"].is_string() {
                                launch.preferences["expectedModelDisplay"] =
                                    official_meta["expectedModelDisplay"].clone();
                            }
                        } else if metadata["freshPermission"].is_string()
                            && antigravity_launch::official_binding(&metadata).is_some()
                        {
                            launch.preferences["agentOfficial"] = metadata["agentOfficial"].clone();
                            if metadata["expectedModelDisplay"].is_string() {
                                launch.preferences["expectedModelDisplay"] =
                                    metadata["expectedModelDisplay"].clone();
                            }
                            if metadata["providerSource"] != antigravity_launch::OAUTH {
                                launch.preferences["agentOAuthIdentity"] =
                                    metadata["agentOAuthIdentity"].clone();
                            }
                        } else if launch
                            .route
                            .as_ref()
                            .is_some_and(|(t, _, _)| t.source == antigravity_launch::OAUTH)
                            && antigravity_launch::official_binding(&metadata).is_some()
                        {
                            launch.preferences["agentOfficial"] = metadata["agentOfficial"].clone();
                            if metadata["expectedModelDisplay"].is_string() {
                                launch.preferences["expectedModelDisplay"] =
                                    metadata["expectedModelDisplay"].clone();
                            }
                        }
                        if launch
                            .route
                            .as_ref()
                            .is_some_and(|(t, _, _)| t.source != antigravity_launch::OAUTH)
                            && antigravity_launch::official_binding(&metadata).is_none()
                            && let Some(digest) = launch.oauth_identity_with_budget(Duration::from_secs(3))
                        {
                            agent_switch::official_agy::record_oauth_identity(
                                &launch.executable,
                                &shell_home,
                                Some(&digest),
                            );
                            if let Some(pair) = agent_switch::verified_official(&root, &shell_home, &digest)?
                                && !windows.contains_key(pair["model"].as_str().unwrap_or_default())
                            {
                                launch.preferences["agentOAuthIdentity"] = json!(digest);
                                launch.preferences["agentOfficial"] = pair;
                            }
                        }
                    } else if verify_source {
                        launch.verify_transport()?;
                    }
                    launch.bind_native_identity(&metadata)?;
                    if let Some(digest) = launch.preferences["agentOAuthIdentity"]
                        .as_str()
                        .or_else(|| launch.preferences["oauthCandidate"].as_str())
                        && launch
                            .route
                            .as_ref()
                            .is_none_or(|(t, _, _)| t.source == antigravity_launch::OAUTH)
                    {
                        agent_switch::official_agy::record_oauth_identity(
                            &launch.executable,
                            &shell_home,
                            Some(digest),
                        );
                    }
                    if launch.route.is_some()
                        && let Some(search) = store.agent_search("antigravity", (!fresh_default).then_some(&metadata))?
                    {
                        crate::agent_search::antigravity_with_access(&search, &mut launch, access.clone())?;
                    }
                    Ok(PreparedLaunch::Antigravity(launch, permission))
                })();
                let _ = send.send(result);
            })?;
        }
        "dsh" => {
            let switch = match intent {
                LaunchIntent::ModelRestart(target, hash, settings) => {
                    Some((target.clone(), hash.to_owned(), settings.clone()))
                }
                _ => None,
            };
            let explicit_tui = matches!(intent, LaunchIntent::ShellPromotion(InteractiveLaunch { mode: "dsh-tui", .. }));
            let catalog_root = owner.dsh_session_root.clone();
            let mut environment = owner.launch_environment();
            if let Some(root) = &catalog_root {
                environment.insert("DSH_TUI_SESSION_ROOT".into(), root.as_os_str().to_owned());
            }
            let data_root = options.data_root.clone();
            let binding = if fresh_handoff || matches!(intent, LaunchIntent::ShellPromotion(_)) {
                None
            } else {
                owner
                    .dsh_binding(session_id)?
                    .filter(|binding| binding.resumable)
            };
            let environment_handoff = matches!(intent, LaunchIntent::Environment);
            let access = owner.subscription_access();
            thread::Builder::new()
                .name("dsh-launch".into())
                .spawn(move || {
                    let result = (|| {
                        let empty=switch.as_ref().map(|(_,_,s)|s).filter(|s|s["freshPermission"].is_string());
                        ensure!(empty.is_none() || binding.is_none(),"DSH conversation already started");
                        let prior=binding.as_ref().map(|b|&b.metadata).or(empty);
                        let plan = crate::dsh_launch::prepare(crate::dsh_launch::DshLaunchInput {
                            cwd: Path::new(&session.cwd),
                            patch_path: None,
                            resume_session_id: binding
                                .as_ref()
                                .map(|binding| binding.provider_session_id.as_str()),
                            inherited_environment: environment,
                            run_environment: Default::default(),
                        })?;
                        let plan = if explicit_tui { plan } else {
                            plan.select_profile(&crate::dsh_launch::profile_for_run(
                                &data_root, prior,
                            )?)?
                        };
                        let config_dump = dump_dsh_config(&plan, &data_root)?;
                        crate::dsh_launch::check_profile(&config_dump, prior)?;
                        let store = ProviderConfigStore::new(&data_root, ProviderConfigLocale::En);
                        let mut route = if let Some((target, hash, settings)) = &switch {
                            ensure!(
                                empty.is_some() || crate::dsh_launch::silent_resume(&plan.environment),
                                "DSH automatic recap cannot be excluded"
                            );
                            let mut metadata=prior.context("Missing DSH launch")?.clone();
                            agent_switch::apply_main(&mut metadata, settings);
                            let route = store
                                .agent_launch("dsh", Some(&metadata))?
                                .context("Missing DSH route")?;
                            ensure!(
                                route.target == *target && route.endpoint_hash() == *hash,
                                "DSH destination changed"
                            );
                            Some(route)
                        } else {
                            store.agent_launch("dsh", prior)?
                        };
                        if let Some(r) = &mut route
                            && crate::dsh_launch::needs_adapter(r)
                            && r.effort.is_none()
                        {
                            r.effort = store.default_effort_for("dsh", &r.target)?;
                        }
                        if let Some(route) = route.as_ref().filter(|r| r.compaction.is_some()) {
                            if switch.is_some() {
                                ensure!(
                                    crate::dsh_launch::model_patch(&config_dump, route)?
                                        .lines()
                                        .any(|l| l == "- id: preset-standard"),
                                    "DSH standard summary required for switching"
                                );
                            }
                            verify_dsh_summary(&plan, &data_root, &config_dump, route)?;
                        }
                        let search = if route.is_some() {
                            store
                                .agent_search("dsh", prior)?
                                .map(|s| {
                                    let router = crate::agent_search::start_dsh(
                                        &s,
                                        &config_dump,
                                        &plan.environment,
                                        access.clone(),
                                    )?;
                                    Ok::<_, anyhow::Error>((s, router))
                                })
                                .transpose()?
                        } else {
                            None
                        };
                        let bridges = crate::dsh_bridges::Bridges::prepare(
                            route.as_ref(), &plan.environment, access.as_ref(),
                        )?;
                        Ok(PreparedLaunch::Dsh(DshLaunch {
                            bridges,
                            search,
                            switch: switch.is_some() && empty.is_none(),
                            route,
                            plan,
                            config_dump,
                            catalog_root,
                            environment_handoff,
                        }))
                    })();
                    let _ = send.send(result);
                })?;
        }
        "codex" => {
            if owner.pending_codex_fork(session_id)?.is_some() {
                let _ = send.send(Ok(PreparedLaunch::CodexFork));
                return Ok(receive);
            }
            let env = owner.launch_environment();
            let data_root = options.data_root.clone();
            let empty = match intent {
                LaunchIntent::ModelRestart(target, hash, settings)
                    if settings["freshPermission"].is_string() =>
                {
                    ensure!(
                        owner.codex_binding(session_id)?.is_none()
                            && agent_switch::bound_target(settings)?.as_ref() == Some(target)
                            && settings["agentEndpointHash"] == hash,
                        "Codex card changed"
                    );
                    Some(settings.clone())
                }
                _ => None,
            };
            let fresh_mode = match intent {
                LaunchIntent::ModelRestart(_,_,settings) if empty.is_some()=>settings["freshPermission"].as_str(),
                LaunchIntent::ShellPromotion(InteractiveLaunch {
                    profile: LaunchProfile::Codex,
                    mode,
                }) => Some(mode),
                LaunchIntent::PermissionRestart {
                    fresh_mode: Some(mode),
                    ..
                } => Some(mode),
                LaunchIntent::Start { .. }
                | LaunchIntent::Environment
                | LaunchIntent::TerminalRelaunch { .. }
                | LaunchIntent::FreshCodex
                | LaunchIntent::ModelRestart(..)
                | LaunchIntent::PermissionRestart {
                    fresh_mode: None, ..
                } => None,
                _ => bail!("unsupported Codex launch intent"),
            };
            let fresh_mode = fresh_mode.map(str::to_owned);
            let mut binding = if fresh_mode.is_none() {
                owner.codex_binding(session_id)?
            } else {
                None
            };
            if empty.is_none() && let LaunchIntent::ModelRestart(target, hash, settings) = intent {
                let binding = binding.as_mut().context("Codex binding required")?;
                if target.source == codex_launch::NATIVE {
                    ensure!(
                        agent_switch::official_codex::is_native_meta(&binding.metadata)
                            && hash == agent_switch::official_codex::OFFICIAL_HASH,
                        "Codex official binding changed"
                    );
                    agent_switch::apply_main(&mut binding.metadata, settings);
                    binding.metadata["reasoningEffort"] = settings["agentEffort"].clone();
                } else {
                    let store = ProviderConfigStore::new(&data_root, ProviderConfigLocale::En);
                    let original =
                        agent_switch::bound_target(&binding.metadata)?.context("No Codex route")?;
                    ensure!(
                        binding.metadata["agentCodexStable"] == true
                            || (original.source == target.source
                                && original.provider_id == target.provider_id),
                        "Codex provider changed"
                    );
                    agent_switch::apply_main(&mut binding.metadata, settings);
                    let route = store
                        .agent_launch("codex", Some(&binding.metadata))?
                        .context("No managed route")?;
                    ensure!(
                        route.endpoint_hash() == hash && route.target == *target,
                        "Codex destination changed"
                    );
                }
            }
            let fresh = fresh_handoff
                || matches!(intent, LaunchIntent::FreshCodex)
                || (matches!(intent, LaunchIntent::Environment) && binding.is_none())
                || (!matches!(intent, LaunchIntent::TerminalRelaunch { .. })
                    && owner.fresh_sibling_session(session_id)?);
            ensure!(
                !fresh || !matches!(intent, LaunchIntent::ModelRestart(..)),
                "Codex switch requires an existing thread"
            );
            let access = owner.subscription_access();
            thread::Builder::new()
                .name("codex-launch".into())
                .spawn(move || {
                    let terminal = default_terminal_options();
                    let cwd = Path::new(&session.cwd);
                    let result = if let Some(mode) = fresh_mode {
                        codex_launch::prepare_for_card(
                            &data_root,
                            cwd,
                            Some(&json!(mode)),
                            env,
                            terminal.cols,
                            terminal.rows,
                            empty.as_ref(),
                            access.as_ref(),
                        )
                        .map(|launch| (launch, None))
                    } else {
                        codex_resume::prepare(
                            &data_root,
                            cwd,
                            binding.as_ref(),
                            fresh,
                            env,
                            terminal.cols,
                            terminal.rows,
                            access.as_ref(),
                        )
                    }
                    .map(|(mut launch, resume)| {
                        let official = official_time_zone_endpoint(
                            launch
                                .launch
                                .env
                                .get(std::ffi::OsStr::new("OPENAI_BASE_URL"))
                                .map(OsString::as_os_str),
                            "api.openai.com",
                        );
                        project_cli_time_zone(
                            &mut launch.launch,
                            "auto",
                            &system_time_zone(),
                            official,
                        );
                        PreparedLaunch::Codex(launch, resume)
                    });
                    let _ = send.send(result);
                })?;
        }
        _ => bail!("unsupported session launch kind"),
    }
    Ok(receive)
}

// Probe the installed profile once, off the terminal thread. A non-default
// row is also a future launch target, not just display data.
fn check_dsh_allocation(
    data_root: &Path,
    store: &ProviderConfigStore,
    allocation: &Value,
    environment: BTreeMap<OsString, OsString>,
) -> Result<()> {
    let rows = allocation["rows"].as_array().context("Missing DSH models")?;
    let managed = rows.iter().filter(|r| r["target"]["source"] != "dsh-native");
    if managed.clone().next().is_none() {
        return Ok(());
    }
    let plan = crate::dsh_launch::prepare(crate::dsh_launch::DshLaunchInput {
        cwd: data_root,
        patch_path: None,
        resume_session_id: None,
        inherited_environment: environment,
        run_environment: Default::default(),
    })?.select_profile(&crate::dsh_launch::profile_for_run(data_root, None)?)?;
    let dump = dump_dsh_config(&plan, data_root)?;
    crate::dsh_launch::check_profile(&dump, None)?;
    if !allocation["webSearch"].is_null() {
        crate::agent_search::check_dsh(&dump)?;
    }
    for row in managed {
        let choice: AgentChoice = serde_json::from_value(json!({
            "target":row["target"], "contextWindow":row["contextWindow"], "effort":row["effort"],
            "compaction":allocation["compaction"], "compactionEffort":allocation["compactionEffort"]
        })).context("Invalid DSH model assignment")?;
        let route = store.preview_agent_choice("dsh", &choice)?;
        if route.compaction.is_some() {
            verify_dsh_summary(&plan, data_root, &dump, &route)?;
        } else {
            crate::dsh_launch::model_patch(&dump, &route)?;
        }
    }
    Ok(())
}

fn check_dsh_choice(
    data_root: &Path,
    store: &ProviderConfigStore,
    choice: &AgentChoice,
    environment: BTreeMap<OsString, OsString>,
) -> Result<()> {
    let plan = crate::dsh_launch::prepare(crate::dsh_launch::DshLaunchInput {
        cwd: data_root,
        patch_path: None,
        resume_session_id: None,
        inherited_environment: environment,
        run_environment: Default::default(),
    })?.select_profile(&crate::dsh_launch::profile_for_run(data_root, None)?)?;
    let dump = dump_dsh_config(&plan, data_root)?;
    crate::dsh_launch::check_profile(&dump, None)?;
    let route = store.preview_agent_choice("dsh", choice)?;
    if route.compaction.is_some() {
        verify_dsh_summary(&plan, data_root, &dump, &route)?;
    } else {
        crate::dsh_launch::model_patch(&dump, &route)?;
    }
    Ok(())
}

pub(crate) fn verify_dsh_summary(
    plan: &crate::dsh_launch::DshLaunchPlan,
    root: &Path,
    dump: &str,
    route: &matou_native_core::provider_config::AgentRoute,
) -> Result<()> {
    verify_dsh_summary_with_profile(plan, root, dump, route, false)
}

pub(crate) fn verify_dsh_sdk_summary(
    plan: &crate::dsh_launch::DshLaunchPlan,
    root: &Path,
    dump: &str,
    route: &matou_native_core::provider_config::AgentRoute,
) -> Result<()> {
    verify_dsh_summary_with_profile(plan, root, dump, route, true)
}

fn verify_dsh_summary_with_profile(
    plan: &crate::dsh_launch::DshLaunchPlan,
    root: &Path,
    dump: &str,
    route: &matou_native_core::provider_config::AgentRoute,
    sdk_profile: bool,
) -> Result<()> {
    use std::io::Write;
    let patch = crate::dsh_launch::model_patch(dump, route)?;
    let private = tempfile::Builder::new()
        .prefix("dsh-check-")
        .tempdir_in(root)?;
    let mut file = tempfile::Builder::new()
        .suffix(".yml")
        .tempfile_in(private.path())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    if let Some((models, _)) = patch.split_once("- id: preset-standard\n") {
        let block = &patch[models.len()..];
        file.write_all(models.as_bytes())?;
        let before = dump_dsh_with_options(plan, root, Some(file.path()), sdk_profile)?;
        matou_native_core::provider_config::verify_dsh_models(models, &before)?;
        file.write_all(block.as_bytes())?;
        let after = dump_dsh_with_options(plan, root, Some(file.path()), sdk_profile)?;
        matou_native_core::provider_config::verify_standard_summary(
            &before,
            &after,
            block,
            file.path(),
        )
        .context("Unexpected DSH overlay change")?;
        file.close()?;
        return Ok(());
    }
    file.write_all(patch.as_bytes())?;
    let effective = dump_dsh_with_options(plan, root, Some(file.path()), sdk_profile)?;
    matou_native_core::provider_config::verify_dsh_summary_patch(&patch, &effective)
}

pub(crate) fn dump_dsh_config(plan: &crate::dsh_launch::DshLaunchPlan, data_root: &Path) -> Result<String> {
    dump_dsh_with_patch(plan, data_root, None)
}

pub(crate) fn dump_dsh_sdk_config(plan: &crate::dsh_launch::DshLaunchPlan, data_root: &Path) -> Result<String> {
    dump_dsh_with_options(plan, data_root, None, true)
}

fn dump_dsh_with_patch(
    plan: &crate::dsh_launch::DshLaunchPlan,
    data_root: &Path,
    patch: Option<&Path>,
) -> Result<String> {
    dump_dsh_with_options(plan, data_root, patch, false)
}

fn dump_dsh_with_options(
    plan: &crate::dsh_launch::DshLaunchPlan,
    _data_root: &Path,
    patch: Option<&Path>,
    sdk_profile: bool,
) -> Result<String> {
    use std::io::Read;
    const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

    let mut command = std::process::Command::new(&plan.executable);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let [_, dump] = crate::dsh_launch::DUMP_CONFIG_ARGS;
    let node_js_prefix = plan
        .executable
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("node"))
        && plan.argv.first().is_some_and(|arg| {
            Path::new(arg)
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("js")
                        || ext.eq_ignore_ascii_case("mjs")
                        || ext.eq_ignore_ascii_case("cjs")
                })
        });
    let profile_idx = if node_js_prefix {
        command.arg(&plan.argv[0]);
        1
    } else {
        0
    };
    if sdk_profile {
        command.args(["--profile", "sdk"]);
    } else {
        command.arg(plan.argv.get(profile_idx).context("Missing DSH profile")?);
    }
    if let Some(path) = patch {
        command.arg("--patch").arg(path);
    }
    let mut child = command
        .arg(dump)
        .current_dir(&plan.cwd)
        .env_clear()
        .envs(&plan.environment)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("Start the DSH configuration probe")?;
    // Never spool the profile, which can contain credentials. Drain the
    // bounded pipe concurrently, including when the subprocess times out.
    let stdout = child.stdout.take().context("DSH probe pipe unavailable")?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .take(MAX_CONFIG_BYTES + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = tx.send(result);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error).context("Wait for DSH configuration probe");
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    bail!("DSH configuration probe timed out");
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
    };
    ensure!(status.success(), "DSH configuration probe failed");
    let bytes = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
        .and_then(Result::ok)
        .context("DSH configuration probe unavailable")?;
    ensure!(
        bytes.len() <= MAX_CONFIG_BYTES as usize,
        "DSH configuration probe returned too much data"
    );
    String::from_utf8(bytes)
        .ok()
        .context("Invalid DSH configuration encoding")
}

fn launch_shell(
    owner: &mut ShellOwner,
    options: &LaunchOptions,
    session_id: &str,
    cwd: String,
    terminal_layouts: &HashMap<String, TerminalOptions>,
    activity: LaunchActivity,
) -> Result<()> {
    owner.set_shell_launch_directory_with_activity(session_id, &cwd, activity)?;
    let terminal = terminal_layouts
        .get(session_id)
        .copied()
        .unwrap_or_else(default_terminal_options);
    let mut inherited_env: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    inherited_env.insert("HOME".into(), options.shell_home.clone().into_os_string());
    inherited_env.insert(
        "ZDOTDIR".into(),
        options.shell_home.clone().into_os_string(),
    );
    inherited_env.insert("SHELL".into(), options.shell.clone().into_os_string());
    owner.launch_shell_with_activity(
        SessionOptions {
            session_id: session_id.to_owned(),
            launch: ShellLaunch {
                profile: LaunchProfile::Shell,
                argv: Vec::new(),
                executable: options.shell.clone(),
                cwd: cwd.into(),
                data_root: options.data_root.clone(),
                inherited_env,
                env: BTreeMap::new(),
                cols: terminal.cols,
                rows: terminal.rows,
            },
            terminal,
            journal: JournalOptions::default(),
            restored_history: Vec::new(),
            screen_recovery: None,
            collect_history: true,
        },
        true,
        "──────── 会话已恢复 ────────",
        activity,
    )
}

fn launch_terminal_relaunch(
    owner: &mut ShellOwner,
    options: &LaunchOptions,
    session_id: &str,
    expected: Option<&str>,
    terminal_layouts: &HashMap<String, TerminalOptions>,
    role_requests: &Sender<RoleAssignmentsRequest>,
) -> Result<()> {
    let session = owner
        .session(session_id)?
        .context("Conversation card was removed")?;
    #[cfg(feature = "conversation-fake")]
    if crate::conversation::provider::fixtures_enabled() && session.kind == "shell" {
        return launch_shell(
            owner,
            options,
            session_id,
            session.cwd,
            terminal_layouts,
            LaunchActivity::Preserve,
        );
    }
    ensure!(
        matches!(
            session.kind.as_str(),
            "claude-code" | "codex" | "antigravity" | "dsh"
        ),
        "The saved provider cannot be relaunched from the conversation view"
    );
    let binding = if let Some(expected) = expected {
        let mut binding = owner
            .environment_provider_binding(session_id, &session.kind)?
            .context("The conversation has no saved provider binding")?;
        if binding.metadata["cwd"].as_str().is_none() {
            binding.metadata["cwd"] = session.cwd.clone().into();
        }
        let provider =
            crate::conversation::provider::ProviderProfile::for_card_kind(&session.kind)?.id();
        crate::conversation::terminal_relaunch::validate_terminal_relaunch(
            provider,
            &options.data_root,
            session_id,
            expected,
            &binding,
        )
        .map_err(|error| anyhow!(error))?;
        Some(binding)
    } else {
        None
    };
    let terminal = terminal_layouts
        .get(session_id)
        .copied()
        .unwrap_or_else(default_terminal_options);
    if session.kind == "codex" && owner.has_managed_relaunch(session_id) {
        return owner.launch_managed_codex(session_id, expected, terminal);
    }
    if session.kind == "dsh" && let Some(launch) = owner.take_prepared_dsh(session_id, expected)? {
        owner.launch_dsh(session_id, terminal, &options.data_root, launch, false, LaunchActivity::Preserve)?;
        return Ok(());
    }
    let reserve_claude = owner
        .claude_handoff_metadata(session_id)
        .is_some_and(|(_, empty)| empty);
    let prepared = prepare_launch(
        owner,
        options,
        session_id,
        LaunchIntent::TerminalRelaunch {
            fresh: expected.is_none() || reserve_claude,
        },
        role_requests,
    )?
    .recv()
    .context("Provider launch preparation stopped")??;
    match prepared {
        PreparedLaunch::ClaudeCode {
            mut launch,
            fork_source: None,
            rebuild: None,
            continuation: None,
            catalog_revision: None,
        } => {
            owner.check_claude_relaunch(&launch.launch)?;
            let argv = &mut launch.launch.launch.argv;
            if reserve_claude {
                ensure!(
                    !argv
                        .iter()
                        .any(|arg| arg == "--resume" || arg == "--session-id"),
                    "Claude 启动参数与保留会话冲突"
                );
                argv.extend([
                    "--session-id".to_owned(),
                    expected.context("缺少 Claude 会话编号")?.to_owned(),
                ]);
            }
            let flag = if reserve_claude {
                "--session-id"
            } else {
                "--resume"
            };
            ensure!(
                argv.windows(2)
                    .find(|pair| pair[0] == flag)
                    .map(|pair| pair[1].as_str())
                    == expected,
                "Claude terminal launch does not match the handoff session"
            );
            owner.launch_claude(
                session_id.to_owned(),
                terminal,
                launch,
                binding.as_ref().filter(|_| !reserve_claude),
                LaunchActivity::Preserve,
            )?;
        }
        PreparedLaunch::Codex(launch, resume) => {
            ensure!(
                resume
                    .as_ref()
                    .map(|resume| resume.provider_session_id.as_str())
                    == expected,
                "Codex terminal launch does not match the handoff session"
            );
            owner.launch_codex(
                session_id,
                terminal,
                launch,
                resume,
                false,
                LaunchActivity::Preserve,
            )?;
        }
        PreparedLaunch::Antigravity(plan, permission) => {
            ensure!(
                plan.mode.conversation_id() == expected,
                "Antigravity terminal launch does not match the handoff session"
            );
            owner.launch_antigravity(
                session_id,
                terminal,
                &options.data_root,
                plan,
                permission,
                false,
                LaunchActivity::Preserve,
            )?;
        }
        PreparedLaunch::Dsh(launch) => {
            ensure!(
                launch.plan.mode.expected_session_id() == expected,
                "DSH terminal launch does not match the handoff session"
            );
            owner.launch_dsh(
                session_id,
                terminal,
                &options.data_root,
                launch,
                false,
                LaunchActivity::Preserve,
            )?;
        }
        PreparedLaunch::Shell(_) | PreparedLaunch::CodexFork => {
            bail!("The saved provider cannot be relaunched from the conversation view")
        }
        PreparedLaunch::ClaudeCode { .. } => {
            bail!("The provider relaunch plan does not own this conversation")
        }
    }
    Ok(())
}

fn active_graph(
    owner: &ShellOwner,
    scene_id: Option<&str>,
    window_id: &str,
    startup_deferred: &HashSet<String>,
) -> Result<Value> {
    match scene_id {
        Some(scene_id) => {
            let mut graph = owner.graph(scene_id, Some(window_id))?;
            let counts = owner.scene_workspace_session_counts(scene_id)?;
            graph["workspaceSessionCount"] = json!(counts.values().sum::<i64>());
            graph["workspaceSessionCountByTask"] = json!(counts);
            if let Some(nodes) = graph["nodes"].as_array_mut() {
                for node in nodes {
                    let Some(id) = node["sessionId"].as_str() else {
                        continue;
                    };
                    let profile = node["currentMode"].as_str().unwrap_or("shell");
                    let deferred = startup_deferred.contains(id);
                    if profile == "shell" && !deferred {
                        continue;
                    }
                    let Some(session) = owner.session(id)? else {
                        continue;
                    };
                    let codex = profile == "codex";
                    let supports_fresh_permission = codex || profile == "antigravity";
                    // History stays readable even when the bound conversation cannot resume.
                    let binding = owner.environment_provider_binding(id, profile)?;
                    let resumable = binding.as_ref().is_some_and(|binding| binding.resumable);
                    if profile=="antigravity" && resumable && let Some(model)=binding.as_ref().and_then(|b|b.metadata["agentCompaction"]["model"].as_str()) {
                        node["manualSummaryModel"]=json!(model);
                    }
                    if owner.claude_checking_input(&session.id) {
                        node["checkingInput"] = json!(true);
                    }
                    if let Some(run) = owner.model_run(&session.id) {
                        node["modelRun"] = json!(run);
                    }
                    let provider_session_id = binding
                        .filter(|binding| !binding.provider_session_id.is_empty())
                        .map(|binding| binding.provider_session_id);
                    node["historyProviderSessionId"] = json!(provider_session_id);
                    let terminal_active = owner.environment_worker_active(&session.id);
                    node["terminalActive"] = json!(terminal_active);
                    if owner.unified_agent_view()
                        && session.kind != "shell"
                        && !terminal_active
                        && let Some(root) = owner.data_root.as_deref()
                    {
                        let (projected_mode, awaiting_choice) =
                            owner.projected_card_conversation_mode(root, &session.id);
                        if projected_mode == crate::owner::ConversationMode::Conversation {
                            node["conversationMode"] = json!("conversation");
                            if awaiting_choice {
                                node["awaitingAgentChoice"] = json!(true);
                            }
                        }
                    }
                    if supports_fresh_permission {
                        node["resumable"] = json!(resumable);
                        if !resumable
                            && let Some(mode) = owner.fresh_provider_permission(&session.id)
                        {
                            node["permissionMode"] = json!(mode);
                            if !codex && let Some(model)=owner.fresh_agy_label(&session.id) {
                                node["model"]=json!(model);
                            }
                        }
                    }
                    if codex && let Some(hud) = owner.codex_hud(&session.id) {
                        node["codexHud"] = hud;
                    }
                    if let Some(hot_model) = owner.hot_model_label(&session.id) {
                        node["model"] = json!(hot_model);
                    }
                    node["titleSource"] = json!(session.title_source);
                    node["providerTitle"] = json!(session.provider_title);
                }
            }
            Ok(graph)
        }
        None => Ok(serde_json::json!({"nodes": []})),
    }
}

fn send_sidebar(
    owner: &ShellOwner,
    window_id: &str,
    send: &async_channel::Sender<Event>,
) -> Result<Vec<tasks::TaskActivity>> {
    let mut workspaces = owner.workspaces()?;
    sort_workspaces(&mut workspaces);
    let tasks = sidebar_tasks(owner, window_id, &workspaces)?;
    send.send_blocking(Event::Workspaces(workspaces))?;
    send.send_blocking(Event::Tasks(tasks))?;
    let activity = owner.task_activity()?;
    send.send_blocking(Event::TaskActivity(activity.clone()))?;
    Ok(activity)
}

fn send_task_activity_if_changed(
    owner: &ShellOwner,
    last_sent: &mut Vec<tasks::TaskActivity>,
    send: &async_channel::Sender<Event>,
) -> Result<()> {
    let activity = owner.task_activity()?;
    if activity != *last_sent {
        send.send_blocking(Event::TaskActivity(activity.clone()))?;
        *last_sent = activity;
    }
    Ok(())
}

fn sidebar_tasks(
    owner: &ShellOwner,
    window_id: &str,
    workspaces: &[Workspace],
) -> Result<Vec<Task>> {
    let mut tasks = Vec::new();
    for workspace in workspaces {
        tasks.extend(owner.tasks(window_id, &workspace.id)?);
    }
    Ok(tasks)
}

fn sort_workspaces(workspaces: &mut [Workspace]) {
    workspaces.sort_by(|left, right| {
        right
            .is_pinned
            .cmp(&left.is_pinned)
            .then_with(|| {
                if left.is_pinned {
                    left.pin_sort_key.cmp(&right.pin_sort_key)
                } else {
                    right
                        .last_opened_at
                        .cmp(&left.last_opened_at)
                        .then(left.created_at.cmp(&right.created_at))
                }
            })
            .then(left.id.cmp(&right.id))
    });
}

pub(crate) fn resolve_workspace_directory(directory: &str) -> Result<PathBuf> {
    let mut resolved = PathBuf::new();
    let directory = Path::new(if directory.is_empty() { "." } else { directory });
    for component in std::path::absolute(directory)?.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other.as_os_str()),
        }
    }
    Ok(resolved)
}

enum NavigationAction {
    Card(Value),
    Fork(Value),
}

fn metadata(kind: &str, input: &Value) -> CommandMetadata {
    CommandMetadata {
        command_id: id(),
        command_type: kind.into(),
        request_hash: input.to_string(),
        causation_id: None,
        correlation_id: None,
    }
}

fn canvas_ids() -> CanvasIds {
    CanvasIds {
        scene_id: id(),
        root_node_id: id(),
        secondary_node_id: id(),
        session_id: id(),
        mount_id: id(),
        relation_id: id(),
    }
}
fn canvas_messages() -> CanvasMessages<'static> {
    CanvasMessages {
        new_canvas: "新画布",
        duplicate_scene_name: "当前事项下已存在同名页签",
        workspace_path_invalid: WORKSPACE_PATH_INVALID,
        detached_session_must_return: "独立窗口中的会话需要先回到原会话列表",
    }
}
#[derive(Clone)]
pub(crate) struct HandoffSubmission<'a> {
    request_id: u64,
    key: HandoffPreviewKey,
    brief_id: Option<&'a str>,
    operation_id: Option<&'a str>,
    origin_canvas_id: Option<&'a str>,
    resume_native: bool,
    target_workspace: Option<&'a (String, String)>,
    native_supplement: Option<&'a str>,
}

impl<'a> HandoffSubmission<'a> {
    pub(crate) fn from_command(command: &'a Command, data_root: &Path) -> Option<Self> {
        let target_workspace = match command {
            Command::SubmitHandoffPreview {
                target_workspace, ..
            } => target_workspace.as_ref(),
            _ => None,
        };
        let (
            request_id,
            session_id,
            target,
            supplement,
            mode,
            brief_id,
            operation_id,
            origin_canvas_id,
            resume_native,
        ) = match command {
            Command::RescueSessionWithHandoff {
                request_id,
                session_id,
                target_kind,
                supplement,
            } => (
                request_id,
                session_id,
                target_kind,
                supplement,
                HandoffContentMode::Brief,
                None,
                None,
                None,
                false,
            ),
            Command::SubmitHandoffPreview {
                request_id,
                session_id,
                target_kind,
                supplement,
                content_mode,
                brief_id,
                operation_id,
                origin_canvas_id,
                resume_native,
                ..
            } => (
                request_id,
                session_id,
                target_kind,
                supplement,
                *content_mode,
                brief_id.as_deref(),
                operation_id.as_deref(),
                origin_canvas_id.as_deref(),
                *resume_native,
            ),
            _ => return None,
        };
        Some(Self {
            request_id: *request_id,
            key: HandoffPreviewKey::new(
                session_id,
                target.as_deref(),
                supplement.as_deref(),
                mode,
                data_root,
            ),
            brief_id,
            operation_id,
            origin_canvas_id,
            resume_native,
            target_workspace,
            native_supplement: supplement.as_deref().filter(|text| !text.trim().is_empty()),
        })
    }

    fn command(&self, generation: &str, window: &str, native: bool) -> CommandMetadata {
        use sha2::{Digest, Sha256};
        let mut hash = json!({
            "sourceSessionId": self.key.session_id,
            "targetKind": self.key.target_kind,
            "supplement": self.key.supplement,
            "contentMode": self.key.content_mode,
            "originCanvasId": self.origin_canvas_id,
        });
        if let Some(target) = self.target_workspace {
            hash["targetWorkspace"] = json!(target);
        }
        if native {
            hash["nativeSupplement"] = json!(self.native_supplement);
        }
        let request_hash = if self.operation_id.is_some() {
            format!(
                "{:x}:{}",
                Sha256::digest(hash.to_string()),
                self.brief_id.unwrap_or_default()
            )
        } else {
            format!("{:x}", Sha256::digest(hash.to_string()))
        };
        let command_id = if let Some(id) = self.operation_id {
            format!("host-handoff-create:{id}")
        } else {
            format!(
                "host-rescue-create:{generation}:{window}:{}",
                self.request_id
            )
        };
        CommandMetadata {
            command_id,
            command_type: "hierarchy.rescue-session".into(),
            request_hash,
            causation_id: None,
            correlation_id: None,
        }
    }

    fn native_target(&self) -> Option<&str> {
        self.key.target_kind.as_deref().filter(|target| {
            self.resume_native && matches!(*target, "claude-code" | "codex")
        })
    }
}

pub(crate) struct PendingRescue {
    pub created: Value,
    pub prompt: RescuePrompt,
    source: Option<HandoffSource>,
    operation_id: Option<String>,
    brief_id: Option<String>,
    native_resume: bool,
}

pub(crate) enum RescueStart {
    Pending(PendingRescue),
    Reply(Value),
}

fn rescue_card_result(created: &Value, session: &str) -> Value {
    json!({
        "sessionId": session,
        "sceneId": created["scene"]["id"],
        "taskId": created["task"]["id"],
        "workspaceId": created["workspace"]["id"],
    })
}

fn start_native_resume_handoff(
    owner: &mut ShellOwner,
    request: &HandoffSubmission<'_>,
    target: &str,
    generation: &str,
    window_id: &str,
    active_canvas: Option<&str>,
) -> Result<RescueStart> {
    let id = request
        .operation_id
        .context("Native handoff requires an operation ID")?;
    let source = &request.key.session_id;
    let mut command = request.command(generation, window_id, true);
    command.command_type = HANDOFF_FORK_COMMAND.into();
    let inputs_hash = command.request_hash.split(':').next().unwrap_or_default();
    let created = if let Some((created, _)) = owner.handoff_creation_receipt(&command)? {
        created
    } else {
        ensure!(
            owner.handoff_in_main_window(source)?,
            "Handoff is available in the main window"
        );
        let scene = request
            .origin_canvas_id
            .map(str::to_owned)
            .or(owner.notification_scene_id(window_id, source)?)
            .context("Source card has no canvas")?;
        ensure!(
            active_canvas == Some(scene.as_str()) && owner.handoff_in_canvas(source, &scene)?,
            "The source canvas changed. Open the handoff again"
        );
        let binding = match owner.native_handoff_source_for_submission(source, target)? {
            Ok(binding) => binding,
            Err(reason) => {
                let mut fallback = request.clone();
                fallback.resume_native = false;
                fallback.key.content_mode = HandoffContentMode::Brief;
                fallback.brief_id = None;
                let RescueStart::Reply(mut result) = start_handoff_submission(
                    owner,
                    &fallback,
                    generation,
                    window_id,
                    active_canvas,
                )?
                else {
                    unreachable!("handoff fallback requires a confirmed brief")
                };
                result["nativeResume"] = json!(false);
                result["nativeResumeFallback"] = json!(true);
                result["reason"] = json!(reason);
                return Ok(RescueStart::Reply(result));
            }
        };
        let origin = owner.session(source)?.context("Session does not exist")?;
        let input = ForkSessionInput {
            window_id: window_id.into(),
            scene_id: scene,
            source_session_id: source.clone(),
            expected_binding_id: Some(binding.id),
            placement: ForkPlacement::Peer,
            name: format!("{} · 续", origin.provider_title.unwrap_or(origin.title)),
            worktree_mode: ForkWorktreeMode::Current,
            submission_key: format!("{HANDOFF_FORK_KEY_PREFIX}{id}"),
            now: now(),
        };
        match owner.create_fork_child(&command, &input, &canvas_ids(), &canvas_messages()) {
            Ok(result) => hierarchy::read_created_path(
                owner.control_storage(),
                result["sessionId"]
                    .as_str()
                    .context("Handoff fork has no session ID")?,
            )?,
            Err(error) => {
                return Ok(RescueStart::Reply(json!({
                    "operationId": id, "nativeResume": true, "phase": HandoffPhase::Failed,
                    "reason": format!("{error:#}"),
                })));
            }
        }
    };
    let session = created["session"]["id"]
        .as_str()
        .context("Handoff fork has no session ID")?;
    let reply = |phase, reason: Option<String>| {
        let mut result = rescue_card_result(&created, session);
        result["operationId"] = json!(id);
        result["nativeResume"] = json!(true);
        result["phase"] = json!(phase);
        result["delivery"] = json!(phase);
        result["reason"] = json!(reason);
        RescueStart::Reply(result)
    };
    let phase = owner
        .handoff_operations
        .get(id)
        .filter(|operation| operation.target_session_id.as_deref() == Some(session))
        .map_or_else(
            || owner.handoff_delivery_receipt(session),
            |operation| Ok(operation.phase),
        )?;
    if phase != HandoffPhase::CardCreated {
        return Ok(reply(phase, None));
    }
    match owner.handoff_fork_state(session)?.as_deref() {
        Some("pending") => {}
        Some("failed") => {
            let retry = metadata("hierarchy.retry-fork", &json!({"sessionId": session}));
            if let Err(error) = owner.retry_fork(&retry, window_id, session, now()) {
                return Ok(reply(HandoffPhase::CardCreated, Some(format!("{error:#}"))));
            }
        }
        // A previous launch may have taken user input without this operation's reservation.
        _ => return Ok(reply(HandoffPhase::NotSent, None)),
    }
    let text = request
        .native_supplement
        .unwrap_or("接着上一段继续；先说你停在哪，有活就干，完成就说完成并等我指令。")
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let prompt = match RescuePrompt::native(owner, session.into(), text, now()) {
        Ok(prompt) => prompt,
        Err(error) => return Ok(reply(HandoffPhase::CardCreated, Some(format!("{error:#}")))),
    };
    owner.handoff_operations.insert(
        id.into(),
        HandoffOperation {
            request_hash: inputs_hash.into(),
            brief_id: None,
            phase: HandoffPhase::Delivering,
            target_session_id: Some(session.into()),
            created_at: Instant::now(),
        },
    );
    Ok(RescueStart::Pending(PendingRescue {
        created,
        prompt,
        source: None,
        operation_id: Some(id.into()),
        brief_id: None,
        native_resume: true,
    }))
}

pub(crate) fn start_handoff_submission(
    owner: &mut ShellOwner,
    request: &HandoffSubmission<'_>,
    generation: &str,
    window_id: &str,
    active_canvas: Option<&str>,
) -> Result<RescueStart> {
    let source = &request.key.session_id;
    if let Some(id) = request.operation_id {
        ensure!(
            !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control),
            "Invalid handoff operation ID"
        );
    }
    let clock = Instant::now();
    owner.handoff_operations.retain(|_, operation| {
        operation.phase == HandoffPhase::Delivering
            || clock.duration_since(operation.created_at) < Duration::from_secs(600)
    });
    let conversation=owner.has_switched_to_conversation(source);
    ensure!(request.target_workspace.is_none() || conversation && !request.resume_native,"跨项目交接仅支持会话草稿。");
    if conversation {
        ensure!(!request.resume_native && request.operation_id.is_some() && request.origin_canvas_id.is_some(),
            "请在会话卡预览交接单并确认接收方。");
    }
    if let Some(target) = request.native_target()
        && (target == "claude-code"
            || owner
                .session(source)?
                .is_some_and(|session| session.kind == target))
    {
        return start_native_resume_handoff(
            owner,
            request,
            target,
            generation,
            window_id,
            active_canvas,
        );
    }
    let command = request.command(generation, window_id, false);
    let existing_card = owner.handoff_creation_receipt(&command)?;
    let inputs_hash = command.request_hash.split(':').next().unwrap_or_default();
    if let (Some(id), Some((created, created_brief_id))) = (request.operation_id, &existing_card) {
        let session = created["session"]["id"]
            .as_str()
            .context("Rescue card has no session ID")?;
        let phase = if let Some(operation) = owner.handoff_operations.get(id) {
            ensure!(
                operation.request_hash == inputs_hash,
                "Handoff operation ID was used with different inputs"
            );
            debug_assert_eq!(operation.target_session_id.as_deref(), Some(session));
            operation.phase
        } else {
            owner.handoff_delivery_receipt(session)?
        };
        // A card with no reservation is safe to continue only while the exact
        // confirmed preview is still available. A reservation fences any replay.
        if phase != HandoffPhase::CardCreated
            || request.brief_id != created_brief_id.as_deref()
            || created_brief_id.as_deref().is_none_or(|brief_id| {
                owner
                    .handoff_previews
                    .by_id(brief_id, &request.key, Instant::now())
                    .is_err()
            })
        {
            let mut result = rescue_card_result(created, session);
            result["operationId"] = json!(id);
            result["phase"] = json!(phase);
            result["delivery"] = json!(phase);
            result["briefId"] = json!(created_brief_id);
            result["refreshed"] = json!(false);
            return Ok(RescueStart::Reply(result));
        }
    }
    ensure!(
        owner.handoff_in_main_window(source)?,
        "Handoff is available in the main window"
    );
    if let Some(origin) = request.origin_canvas_id {
        ensure!(
            active_canvas == Some(origin) && owner.handoff_in_canvas(source, origin)?,
            "The source canvas changed. Open the handoff again"
        );
    }
    if let Some(id) = request.operation_id
        && let Some(operation) = owner.handoff_operations.get(id)
    {
        ensure!(
            operation.request_hash == inputs_hash,
            "Handoff operation ID was used with different inputs"
        );
    }
    let record = |owner: &mut ShellOwner, phase, target_session_id| {
        if let Some(id) = request.operation_id {
            owner.handoff_operations.insert(
                id.into(),
                HandoffOperation {
                    request_hash: inputs_hash.into(),
                    brief_id: request.brief_id.map(str::to_owned),
                    phase,
                    target_session_id,
                    created_at: clock,
                },
            );
        }
    };
    let existing_preview = request
        .brief_id
        .map(|id| owner.handoff_previews.by_id(id, &request.key, clock));
    let brief = match existing_preview {
        Some(Ok(brief)) => brief,
        invalid
            if invalid.is_some()
                || request.operation_id.is_some()
                || request.origin_canvas_id.is_some() =>
        {
            let reason = invalid
                .and_then(std::result::Result::err)
                .unwrap_or("preview-required");
            let preview = owner
                .handoff_previews
                .by_key(&request.key, clock)
                .or_else(|| {
                    let snapshot = owner.prepare_session_handoff(request.key.clone())?;
                    let brief = build_handoff_from_snapshot(snapshot);
                    Some(
                        owner
                            .handoff_previews
                            .insert(request.key.clone(), brief, Instant::now()),
                    )
                });
            let phase = if preview
                .as_ref()
                .is_some_and(|brief| brief.brief_id.is_some())
            {
                HandoffPhase::Previewed
            } else {
                HandoffPhase::Failed
            };
            let reason = if preview
                .as_ref()
                .is_some_and(|brief| brief.brief_id.is_none())
            {
                "preview-too-large"
            } else {
                reason
            };
            record(owner, phase, None);
            return Ok(RescueStart::Reply(json!({
                "refreshed": true, "reason": reason, "operationId": request.operation_id, "phase": phase,
                "sessionId": Value::Null,
                "briefId": preview.as_ref().and_then(|brief| brief.brief_id.as_deref()),
                "preview": preview.as_ref().map(|brief| handoff_brief_value(source, brief)),
            })));
        }
        None => {
            let Some(snapshot) = owner.prepare_session_handoff(request.key.clone()) else {
                return Ok(RescueStart::Reply(Value::Null));
            };
            build_handoff_from_snapshot(snapshot)
        }
        Some(Err(_)) => unreachable!("invalid previews return for confirmation"),
    };
    record(owner, HandoffPhase::Previewed, None);
    if conversation {
        // A completed operation may be re-opened, never re-staged over
        // the user's edits. A preview from a different session is stale.
        let created=if let Some((created,_))=existing_card {
            created
        } else {
            let input=CreateShellSiblingInput {
                window_id:window_id.into(),
                scene_id:request.origin_canvas_id.context("缺少来源画布。")?.to_owned(),
                source_session_id:source.clone(),parent_session_id:None,execution_context_id:None,
                title:None,navigation:Some("preserve".into()),now:now(),
            };
            owner.create_handoff_draft(
                &command,
                &input,
                &canvas_ids(),
                &canvas_messages(),
                &brief,
                request.target_workspace,
            )?["created"]
                .clone()
        };
        let session=created["session"]["id"].as_str().context("Missing handoff card")?;
        record(owner,HandoffPhase::Drafted,Some(session.into()));
        let mut result=rescue_card_result(&created,session);
        result["phase"]=json!(HandoffPhase::Drafted);
        result["operationId"]=json!(request.operation_id);
        result["briefId"]=json!(request.brief_id);
        result["delivery"]=json!("drafted");
        return Ok(RescueStart::Reply(result));
    }
    let created = if let Some((created, _)) = existing_card {
        created
    } else {
        let scene = request
            .origin_canvas_id
            .map(str::to_owned)
            .or(owner.notification_scene_id(window_id, source)?)
            .context("Source card has no canvas")?;
        let input = CreateShellSiblingInput {
            window_id: window_id.into(),
            scene_id: scene,
            source_session_id: source.clone(),
            parent_session_id: None,
            execution_context_id: None,
            title: None,
            navigation: Some("preserve".into()),
            now: now(),
        };
        match owner.create_rescue_sibling(
            &command,
            &input,
            &canvas_ids(),
            &canvas_messages(),
            request.key.target_kind.as_deref(),
        ) {
            Ok(result) => result["created"].clone(),
            Err(error) => {
                record(owner, HandoffPhase::Failed, None);
                if let Some(id) = request.operation_id {
                    return Ok(RescueStart::Reply(json!({
                        "operationId": id, "phase": HandoffPhase::Failed, "briefId": brief.brief_id,
                        "reason": format!("{error:#}"), "refreshed": false,
                    })));
                }
                return Err(error);
            }
        }
    };
    let session = created["session"]["id"]
        .as_str()
        .context("Rescue card has no session ID")?
        .to_owned();
    record(owner, HandoffPhase::CardCreated, Some(session.clone()));
    let handoff_source = ShellOwner::handoff_source(source, &brief);
    let prompt = match RescuePrompt::new(owner, session.clone(), brief.markdown, now()) {
        Ok(prompt) => prompt,
        Err(error) if request.operation_id.is_some() => {
            let mut result = rescue_card_result(&created, &session);
            result["phase"] = json!(HandoffPhase::CardCreated);
            result["operationId"] = json!(request.operation_id);
            result["briefId"] = json!(brief.brief_id);
            result["reason"] = json!(format!("{error:#}"));
            result["refreshed"] = json!(false);
            return Ok(RescueStart::Reply(result));
        }
        Err(error) => return Err(error),
    };
    record(owner, HandoffPhase::Delivering, Some(session));
    Ok(RescueStart::Pending(PendingRescue {
        created,
        prompt,
        source: Some(handoff_source),
        operation_id: request.operation_id.map(str::to_owned),
        brief_id: brief.brief_id,
        native_resume: false,
    }))
}

fn navigate(
    owner: &mut ShellOwner,
    window_id: &str,
    command: Command,
    checkout: Option<crate::owner::PreparedBranch>,
    data_root: &Path,
) -> Result<(HierarchyResult, Vec<String>, Option<NavigationAction>)> {
    let time = now();
    let mut ids = canvas_ids();
    if let Some(job) = &checkout {
        ids.session_id = job.binding.identity.session_id.clone();
    }
    let messages = canvas_messages();
    let agent_sibling = match &command {
        Command::CreateAgentSibling {
            resume,
            branch,
            text_history,
            ..
        } => Some((resume.clone(), branch.clone(), text_history.clone())),
        _ => None,
    };
    let default_card_profile = if owner.unified_agent_view() {
        LaunchProfile::default_agent(data_root)
    } else {
        LaunchProfile::Shell
    };
    match command {
        Command::CreateWorkspace { root_directory } => {
            let directory = resolve_workspace_directory(&root_directory)?;
            let input = workspaces::CreateWorkspaceInput {
                window_id: window_id.into(),
                name: directory
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "工作区".into()),
                root_directory: directory.to_string_lossy().into_owned(),
                navigation: None,
                now: time,
            };
            let new_ids = hierarchy_ids();
            let result = owner.create_workspace_with_profile(
                &metadata("hierarchy.create-workspace", &serde_json::to_value(&input)?),
                &input,
                &new_ids,
                default_card_profile,
                time,
            )?;
            if default_card_profile.is_agent()
                && result["created"]["session"]["id"].as_str() == Some(new_ids.session_id.as_str())
            {
                owner.open_standby_agent_launchpad(data_root, &new_ids.session_id)?;
            }
        }
        Command::SelectWorkspace { workspace_id } => {
            owner.select_workspace(&workspaces::SelectWorkspaceInput {
                window_id: window_id.into(),
                workspace_id,
                now: time,
            })?;
        }
        Command::RelinkWorkspace {
            workspace_id,
            root_directory,
        } => {
            let directory = resolve_workspace_directory(&root_directory)?;
            let input = workspaces::RelinkWorkspaceInput {
                workspace_id,
                root_directory: directory.to_string_lossy().into_owned(),
                now: time,
            };
            owner.relink_workspace(
                &metadata("hierarchy.relink-workspace", &serde_json::to_value(&input)?),
                &input,
                time,
            )?;
        }
        Command::SetWorkspacePinned {
            workspace_id,
            pinned,
        } => {
            let input = workspaces::SetWorkspacePinnedInput {
                workspace_id,
                pinned,
                now: time,
            };
            owner.set_workspace_pinned(
                &metadata(
                    "hierarchy.set-workspace-pinned",
                    &serde_json::to_value(&input)?,
                ),
                &input,
                time,
            )?;
        }
        Command::ReorderPinnedWorkspace {
            workspace_id,
            before_workspace_id,
        } => {
            let input = workspaces::ReorderPinnedWorkspaceInput {
                workspace_id,
                before_workspace_id,
                now: time,
            };
            owner.reorder_pinned_workspace(
                &metadata(
                    "hierarchy.reorder-pinned-workspace",
                    &serde_json::to_value(&input)?,
                ),
                &input,
                time,
            )?;
        }
        Command::RemoveWorkspace { workspace_id } => {
            let input = workspaces::RemoveWorkspaceInput {
                window_id: window_id.into(),
                confirmed_intent: format!("remove-workspace:{workspace_id}"),
                workspace_id,
                now: time,
            };
            let disposed = owner.remove_workspace(
                &metadata("hierarchy.remove-workspace", &serde_json::to_value(&input)?),
                &input,
                time,
            )?;
            return Ok((owner.hierarchy(window_id)?, disposed, None));
        }
        Command::CreateTask { workspace_id } => {
            let input = tasks::CreateTaskInput {
                window_id: window_id.into(),
                workspace_id,
                title: None,
                navigation: None,
                now: time,
            };
            let new_ids = hierarchy_ids();
            let result = owner.create_task_with_profile(
                &metadata("hierarchy.create-task", &serde_json::to_value(&input)?),
                &input,
                &new_ids,
                default_card_profile,
                time,
            )?;
            if default_card_profile.is_agent()
                && result["created"]["session"]["id"].as_str() == Some(new_ids.session_id.as_str())
            {
                owner.open_standby_agent_launchpad(data_root, &new_ids.session_id)?;
            }
        }
        Command::SelectTask { task_id } => {
            owner.select_task(&tasks::SelectTaskInput {
                window_id: window_id.into(),
                task_id,
                now: time,
            })?;
        }
        Command::RenameTask { task_id, title } => {
            let input = tasks::RenameTaskInput {
                task_id,
                title,
                now: time,
            };
            owner.rename_task(
                &metadata("hierarchy.rename-task", &serde_json::to_value(&input)?),
                &input,
                time,
            )?;
        }
        Command::SetTaskPinned { task_id, pinned } => {
            let input = tasks::SetTaskPinnedInput {
                task_id,
                pinned,
                now: time,
            };
            owner.set_task_pinned(
                &metadata("hierarchy.set-task-pinned", &serde_json::to_value(&input)?),
                &input,
                time,
            )?;
        }
        Command::ReorderPinnedTask {
            workspace_id,
            task_id,
            before_task_id,
        } => {
            let input = tasks::ReorderPinnedTaskInput {
                workspace_id,
                task_id,
                before_task_id,
                now: time,
            };
            owner.reorder_pinned_task(
                &metadata(
                    "hierarchy.reorder-pinned-task",
                    &serde_json::to_value(&input)?,
                ),
                &input,
                time,
            )?;
        }
        Command::DeleteTask { task_id } => {
            let input = tasks::DeleteTaskInput {
                window_id: window_id.into(),
                confirmed_intent: Some(format!("delete-task:{task_id}")),
                task_id,
                now: time,
            };
            let replacement_ids = hierarchy_ids();
            let (disposed, _) = owner.delete_task_with_profile(
                &metadata("hierarchy.delete-task", &serde_json::to_value(&input)?),
                &input,
                &replacement_ids,
                default_card_profile,
                time,
            )?;
            if default_card_profile.is_agent()
                && owner
                    .session(&replacement_ids.session_id)?
                    .is_some_and(|s| s.archived_at.is_none())
            {
                owner.open_standby_agent_launchpad(data_root, &replacement_ids.session_id)?;
            }
            return Ok((owner.hierarchy(window_id)?, disposed, None));
        }
        Command::CreateCanvas { task_id } => {
            let input = CreateCanvasInput {
                window_id: window_id.into(),
                task_id,
                title: None,
                navigation: None,
                now: time,
            };
            owner.create_canvas_with_profile(
                &metadata("hierarchy.create-canvas", &serde_json::to_value(&input)?),
                &input,
                &ids,
                &messages,
                default_card_profile,
                time,
            )?;
            if default_card_profile.is_agent() {
                owner.open_standby_agent_launchpad(data_root, &ids.session_id)?;
            }
        }
        Command::CreatePrimarySessionSibling {
            scene_id,
            source_session_id,
            parent_session_id,
            target_kind,
        } => {
            let awaiting_choice = matches!(target_kind.as_deref(), None | Some("default" | ""));
            let profile = match target_kind.as_deref() {
                None | Some("default" | "") => LaunchProfile::default_agent(data_root),
                Some(explicit) => LaunchProfile::from_agent_kind(explicit)
                    .with_context(|| format!("Unknown agent kind: {explicit}"))?,
            };
            let input = CreateShellSiblingInput {
                window_id: window_id.into(),
                scene_id,
                source_session_id,
                parent_session_id,
                execution_context_id: None,
                title: None,
                navigation: None,
                now: time,
            };
            owner.create_primary_session_sibling(
                data_root,
                &metadata(
                    "hierarchy.create-primary-sibling",
                    &json!({"input": input, "profile": profile.kind(), "awaitingChoice": awaiting_choice}),
                ),
                &input,
                &ids,
                &messages,
                profile,
                awaiting_choice,
                time,
            )?;
        }
        Command::ReconfigureEmptyCard {
            session_id,
            target_kind,
            target_cwd,
            draft_text,
        } => {
            let profile = match target_kind.trim() {
                "shell" => LaunchProfile::Shell,
                other => LaunchProfile::from_agent_kind(other)
                    .with_context(|| format!("Unknown target card kind: {other}"))?,
            };
            owner.reconfigure_empty_card(
                data_root,
                &session_id,
                profile,
                target_cwd.as_deref(),
                draft_text.as_deref(),
            )?;
        }
        Command::StartFreshConversationInSameDir { session_id } => {
            owner.start_fresh_conversation_in_same_dir(data_root, &session_id)?;
        }
        Command::CreateAgentSibling {
            scene_id,
            source_session_id,
            parent_session_id,
            ..
        }
        | Command::CreateShellSibling {
            scene_id,
            source_session_id,
            parent_session_id,
        } => {
            let input = CreateShellSiblingInput {
                window_id: window_id.into(),
                scene_id,
                source_session_id,
                parent_session_id,
                execution_context_id: None,
                title: None,
                navigation: None,
                now: time,
            };
            if let Some((None, None, Some(text))) = &agent_sibling {
                ensure!(
                    owner.unified_agent_view() && !owner.agent_view_busy() && checkout.is_none(),
                    "请在会话界面中导入。"
                );
                owner.import_conversation_text(data_root, input, &ids, &messages, text)?;
            } else if let Some((resume, branch, None)) = agent_sibling {
                ensure!(
                    owner.unified_agent_view()
                        && !owner.agent_view_busy()
                        && (resume.is_some()
                            || owner.can_create_agent_sibling(&input.source_session_id)),
                    "请在会话界面中重新打开指令。"
                );
                owner.create_agent_sibling(
                    &metadata(
                        "hierarchy.create-agent-sibling",
                        &json!({"input":input,"resume":resume,"branch":branch}),
                    ),
                    &input,
                    &ids,
                    &messages,
                    resume.as_ref(),
                    branch.as_deref(),
                    checkout,
                )?;
            } else {
                ensure!(agent_sibling.is_none(), "不能同时导入并恢复会话。");
                owner.create_shell_sibling(
                    &metadata(
                        "hierarchy.create-shell-sibling",
                        &serde_json::to_value(&input)?,
                    ),
                    &input,
                    &ids,
                    &messages,
                    time,
                )?;
            }
        }
        Command::ForkSession {
            scene_id,
            source_session_id,
            expected_binding_id,
            placement,
            name,
            worktree_mode,
            submission_key,
        } => {
            let input = ForkSessionInput {
                window_id: window_id.into(),
                scene_id,
                source_session_id,
                expected_binding_id,
                placement,
                name,
                worktree_mode,
                submission_key,
                now: time,
            };
            let result = owner.create_fork_child(
                &metadata("hierarchy.fork-session", &serde_json::to_value(&input)?),
                &input,
                &ids,
                &messages,
            )?;
            return Ok((
                owner.hierarchy(window_id)?,
                Vec::new(),
                Some(NavigationAction::Fork(result)),
            ));
        }
        Command::RetryFork { session_id } => {
            let result = owner.retry_fork(
                &metadata("hierarchy.retry-fork", &json!({"sessionId": session_id})),
                window_id,
                &session_id,
                time,
            )?;
            return Ok((
                owner.hierarchy(window_id)?,
                Vec::new(),
                Some(NavigationAction::Fork(result)),
            ));
        }
        Command::SelectScene { scene_id } => {
            owner.select_scene(window_id, &scene_id, time)?;
        }
        Command::RenameScene { scene_id, name } => {
            let input = RenameSceneInput {
                scene_id,
                name,
                now: time,
            };
            owner.rename_scene(
                &metadata("hierarchy.rename-scene", &serde_json::to_value(&input)?),
                &input,
                messages.duplicate_scene_name,
                time,
            )?;
        }
        Command::ReorderScene {
            scene_id,
            before_scene_id,
        } => {
            let input = ReorderSceneInput {
                window_id: window_id.into(),
                scene_id,
                before_scene_id,
                now: time,
            };
            owner.reorder_scene(
                &metadata("hierarchy.reorder-scene", &serde_json::to_value(&input)?),
                &input,
                time,
            )?;
        }
        Command::CloseScene {
            scene_id,
            confirmed,
        } => {
            let confirmed_intent = confirmed.then(|| format!("close-scene:{scene_id}"));
            let input = CloseSceneInput {
                window_id: window_id.into(),
                scene_id,
                confirmed_intent,
                now: time,
            };
            let disposed = owner.close_scene(
                &metadata("hierarchy.close-scene", &serde_json::to_value(&input)?),
                &input,
                time,
            )?;
            return Ok((owner.hierarchy(window_id)?, disposed, None));
        }
        Command::CloseSessionCard {
            scene_id,
            session_id,
            confirmed_intent,
            preserve_scene_on_last_session,
        } => {
            let input = CloseSessionCardInput {
                window_id: window_id.into(),
                scene_id,
                session_id,
                confirmed_intent,
                preserve_scene_on_last_session,
                now: time,
            };
            let replacement_ids = hierarchy_ids();
            let result = owner.close_session_card_with_profile(
                &metadata("hierarchy.delete-session", &serde_json::to_value(&input)?),
                &input,
                &replacement_ids,
                default_card_profile,
                time,
            )?;
            if default_card_profile.is_agent()
                && result["outcome"].as_str() == Some("default-task-created")
            {
                owner.open_standby_agent_launchpad(data_root, &replacement_ids.session_id)?;
            }
            let disposed = serde_json::from_value(result["disposedSessionIds"].clone())?;
            let action = json!({
                "action": "close-session-card",
                "sceneId": input.scene_id,
                "sessionId": input.session_id,
                "outcome": result["outcome"],
                "rebuildCanvas": result["rebuildCanvas"],
                "disposedSessionIds": disposed,
            });
            return Ok((
                owner.hierarchy(window_id)?,
                disposed,
                Some(NavigationAction::Card(action)),
            ));
        }
        Command::RemoveSessionBranch {
            scene_id,
            session_id,
            scope,
        } => {
            let input = RemoveSessionBranchInput {
                window_id: window_id.into(),
                scene_id,
                session_id,
                scope,
                now: time,
            };
            let result = owner.remove_session_branch(
                &metadata(
                    "hierarchy.remove-session-branch",
                    &serde_json::to_value(&input)?,
                ),
                &input,
                time,
            )?;
            let disposed = serde_json::from_value(result["disposedSessionIds"].clone())?;
            let action = json!({
                "action": "remove-session-branch",
                "sceneId": input.scene_id,
                "sessionId": input.session_id,
                "scope": scope,
                "graph": result["graph"],
                "removedSessionIds": result["removedSessionIds"],
                "disposedSessionIds": disposed,
            });
            return Ok((
                owner.hierarchy(window_id)?,
                disposed,
                Some(NavigationAction::Card(action)),
            ));
        }
        Command::FocusSession {
            scene_id,
            session_id,
        }
        | Command::FocusSessionCard {
            scene_id,
            session_id,
            ..
        } => {
            owner.focus_session(
                window_id,
                &scene_id,
                &session_id,
                time,
                "会话不在当前画布中",
            )?;
        }
        _ => unreachable!("only navigation commands reach navigate"),
    }
    Ok((owner.hierarchy(window_id)?, Vec::new(), None))
}

pub(crate) fn hierarchy_ids() -> HierarchyIds {
    HierarchyIds {
        workspace_id: id(),
        execution_context_id: id(),
        task_id: id(),
        scene_id: id(),
        root_node_id: id(),
        session_id: id(),
        mount_id: id(),
    }
}
fn id() -> String {
    Uuid::new_v4().to_string()
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod git_command_tests {
    use super::*;

    #[test]
    fn git_menu_protocol_returns_updated_status_and_protects_attached_worktrees() -> Result<()> {
        let fixture = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let cwd = fixture.path().join("repository");
        std::fs::create_dir(&cwd)?;
        let git = |args: &[&str]| -> Result<()> {
            let result = std::process::Command::new("git")
                .current_dir(&cwd)
                .env("GIT_CONFIG_GLOBAL", fixture.path().join("no-git-config"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()?;
            ensure!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            Ok(())
        };
        git(&["init", "--initial-branch=main"])?;
        git(&["config", "user.name", "Fixture"])?;
        git(&["config", "user.email", "fixture@example.invalid"])?;
        git(&["config", "commit.gpgsign", "false"])?;
        let hooks = fixture.path().join("no-hooks");
        git(&["config", "core.hooksPath", hooks.to_str().unwrap()])?;
        git(&["commit", "--allow-empty", "-m", "initial"])?;
        let db = Connection::open(fixture.path().join("matou.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE sessions (cwd TEXT, execution_context_id TEXT, archived_at INTEGER);
             CREATE TABLE execution_contexts (id TEXT, cwd TEXT);",
        )?;
        let reply = |command: Command, variant: &str, id| -> Result<GitReply> {
            let command = serde_json::from_value(serde_json::to_value(command)?)?;
            let event = run_git_command(&command, fixture.path()).context("missing Git reply")?;
            let payload = serde_json::to_value(event)?;
            let reply: GitReply = serde_json::from_value(payload[variant].clone())?;
            assert_eq!(reply.request_id, id);
            Ok(reply)
        };
        assert_eq!(
            reply(
                Command::GitStatusDetail {
                    request_id: 1,
                    cwd: cwd.clone()
                },
                "GitStatusDetail",
                1
            )?
            .result
            .unwrap()
            .current_branch
            .as_deref(),
            Some("main")
        );
        assert_eq!(
            reply(
                Command::GitCreateBranch {
                    request_id: 2,
                    cwd: cwd.clone(),
                    name: "test/branch".into(),
                    start_point: Some("main".into()),
                },
                "GitCreateBranch",
                2
            )?
            .result
            .unwrap()
            .current_branch
            .as_deref(),
            Some("test/branch")
        );
        assert_eq!(
            reply(
                Command::GitCheckout {
                    request_id: 3,
                    cwd: cwd.clone(),
                    branch: "main".into(),
                },
                "GitCheckout",
                3
            )?
            .result
            .unwrap()
            .current_branch
            .as_deref(),
            Some("main")
        );

        std::fs::write(cwd.join("tracked.txt"), "changed\n")?;
        assert!(
            !reply(
                Command::GitCommit {
                    request_id: 4,
                    cwd: cwd.clone(),
                    message: "test commit".into(),
                    stage_all: true,
                },
                "GitCommit",
                4
            )?
            .result
            .unwrap()
            .dirty
        );
        git(&["checkout", "--detach", "HEAD"])?;
        assert_eq!(
            reply(
                Command::GitPush {
                    request_id: 5,
                    cwd: cwd.clone()
                },
                "GitPush",
                5
            )?
            .result
            .unwrap_err()
            .code,
            "GIT_DETACHED_HEAD"
        );
        git(&["checkout", "main"])?;

        let created = reply(
            Command::GitWorktreeCreate {
                request_id: 6,
                cwd: cwd.clone(),
                branch: "feature/wt".into(),
                path: None,
            },
            "GitWorktreeCreate",
            6,
        )?
        .result
        .unwrap();
        let target = created.worktrees[1].path.clone();
        assert!(target.starts_with(fixture.path().join("worktrees").canonicalize()?));
        db.execute(
            "INSERT INTO execution_contexts VALUES ('wt', ?1)",
            [target.to_str().unwrap()],
        )?;
        db.execute(
            "INSERT INTO sessions VALUES (?1, 'wt', NULL)",
            [target.to_str().unwrap()],
        )?;
        let snapshot = reply(
            Command::GitStatusDetail {
                request_id: 7,
                cwd: cwd.clone(),
            },
            "GitStatusDetail",
            7,
        )?;
        assert_eq!(snapshot.worktree_session_counts[&target], 1);
        assert_eq!(
            reply(
                Command::GitWorktreeRemove {
                    request_id: 8,
                    cwd: cwd.clone(),
                    worktree_path: target.clone(),
                },
                "GitWorktreeRemove",
                8
            )?
            .result
            .unwrap_err()
            .code,
            "GIT_WORKTREE_IN_USE"
        );
        assert!(target.is_dir());
        db.execute("UPDATE sessions SET archived_at = 1", [])?;
        let removed = reply(
            Command::GitWorktreeRemove {
                request_id: 9,
                cwd,
                worktree_path: target.clone(),
            },
            "GitWorktreeRemove",
            9,
        )?
        .result
        .unwrap();
        assert_eq!(removed.worktrees.len(), 1);
        assert!(!target.exists());
        Ok(())
    }

    #[test]
    fn recovery_modes_reject_every_git_write_with_correlated_replies() {
        let cwd = PathBuf::from("/unused");
        assert!(StoragePhase::ReadOnly.accepts(&Command::GitStatusDetail {
            request_id: 1,
            cwd: cwd.clone(),
        }));
        let commands = [
            Command::GitCheckout {
                request_id: 2,
                cwd: cwd.clone(),
                branch: "any".into(),
            },
            Command::GitCreateBranch {
                request_id: 3,
                cwd: cwd.clone(),
                name: "any".into(),
                start_point: None,
            },
            Command::GitCommit {
                request_id: 4,
                cwd: cwd.clone(),
                message: "example".into(),
                stage_all: true,
            },
            Command::GitPush {
                request_id: 5,
                cwd: cwd.clone(),
            },
            Command::GitWorktreeCreate {
                request_id: 6,
                cwd: cwd.clone(),
                branch: "any".into(),
                path: None,
            },
            Command::GitWorktreeRemove {
                request_id: 7,
                cwd,
                worktree_path: "/unused-wt".into(),
            },
        ];
        for (index, command) in commands.into_iter().enumerate() {
            assert!(StoragePhase::Writable.accepts(&command));
            assert!(!StoragePhase::ReadOnly.accepts(&command));
            assert!(!StoragePhase::Recovery.accepts(&command));
            let reply = match storage_command_rejected(
                command,
                STORAGE_READ_ONLY,
                STORAGE_READ_ONLY_MESSAGE,
            ) {
                Event::GitCheckout(reply)
                | Event::GitCreateBranch(reply)
                | Event::GitCommit(reply)
                | Event::GitPush(reply)
                | Event::GitWorktreeCreate(reply)
                | Event::GitWorktreeRemove(reply) => reply,
                _ => panic!("expected the rejected Git request's normal reply variant"),
            };
            assert_eq!(reply.request_id, (index + 2) as u64);
            assert_eq!(reply.result.unwrap_err().code, STORAGE_READ_ONLY);
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn task_activity_pushes_changes_and_sidebar_snapshot_without_duplicates() -> Result<()> {
        let root = tempfile::tempdir()?;
        let BootstrapResult::Writable {
            mut connection,
            ownership,
            ..
        } = startup::open(root.path(), "activity")?
        else {
            bail!("test database is not writable");
        };
        let ids = hierarchy_ids();
        hierarchy::bootstrap_window(
            &mut connection,
            &CommandMetadata {
                command_id: id(),
                command_type: "window.bootstrap".into(),
                request_hash: "activity".into(),
                causation_id: None,
                correlation_id: None,
            },
            &BootstrapWindowInput {
                window_id: MAIN_WINDOW_ID.into(),
                default_root_directory: root.path().to_string_lossy().into_owned(),
                default_name: "Workspace".into(),
                now: 1,
            },
            &ids,
            "Default",
            1,
        )?;
        let writer = Connection::open(connection.path().context("database path")?)?;
        let owner = ShellOwner::new(connection, ownership, id)?;
        let (send, receive) = async_channel::unbounded();
        let mut last_sent = send_sidebar(&owner, MAIN_WINDOW_ID, &send)?;
        assert!(matches!(receive.try_recv()?, Event::Workspaces(_)));
        assert!(matches!(receive.try_recv()?, Event::Tasks(_)));
        let Event::TaskActivity(initial) = receive.try_recv()? else {
            bail!("missing sidebar activity");
        };
        assert_eq!(initial, owner.task_activity()?);
        send_task_activity_if_changed(&owner, &mut last_sent, &send)?;
        assert!(receive.try_recv().is_err());
        writer.execute(
            "UPDATE sessions SET work_status='needs-input', last_activity_at=42 WHERE id=?",
            [&ids.session_id],
        )?;
        send_task_activity_if_changed(&owner, &mut last_sent, &send)?;
        let Event::TaskActivity(changed) = receive.try_recv()? else {
            bail!("missing changed activity");
        };
        assert_eq!(changed[0].needs_input_count, 1);
        assert_eq!(changed[0].last_activity_at, 42);
        send_task_activity_if_changed(&owner, &mut last_sent, &send)?;
        assert!(receive.try_recv().is_err());
        writer.execute(
            "UPDATE sessions SET last_activity_at=43 WHERE id=?",
            [&ids.session_id],
        )?;
        send_task_activity_if_changed(&owner, &mut last_sent, &send)?;
        let Event::TaskActivity(changed) = receive.try_recv()? else {
            bail!("missing recency activity");
        };
        assert_eq!(changed[0].last_activity_at, 43);
        let (snapshot, active) = ReadOnlyWorkspace::new(&writer)?;
        assert_eq!(snapshot.task_activity, changed);
        let projection = ReadOnlyProjection {
            workspaces: snapshot.workspaces,
            tasks: snapshot.tasks,
            task_activity: changed,
            active,
        };
        let mut legacy = serde_json::to_value(projection)?;
        legacy.as_object_mut().unwrap().remove("task_activity");
        assert!(
            serde_json::from_value::<ReadOnlyProjection>(legacy)?
                .task_activity
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn adding_a_model_preserves_unedited_bound_search_catalog() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let store = ProviderConfigStore::new(root, ProviderConfigLocale::En);
        let row = store.upsert(&json!({"cli":"codex","name":"Gateway","model":"work",
            "endpoint":"https://example.invalid","apiKey":"fixture",
            "agentCatalogs":{"codex":{"protocol":"openai-responses","models":[],
                "searchEndpoint":"https://example.invalid/search",
                "searchModels":[{"id":"lookup","contextWindow":64000}]}}}))?;
        let db = Connection::open(root.join("matou.sqlite"))?;
        db.execute_batch("CREATE TABLE provider_bindings(provider TEXT, resume_state TEXT, metadata_json TEXT)")?;
        db.execute(
            "INSERT INTO provider_bindings VALUES ('codex','available',?1)",
            [json!({"agentWebSearch":{"source":"codex","providerId":row["id"],"model":"lookup"}}).to_string()],
        )?;
        let mut patch = json!({"cli":"codex","id":row["id"],"agentCatalogs":{"codex":{
            "protocol":"openai-responses","models":[{"id":"work","contextWindow":128000}]}}});
        agent_switch::check_edit(root,&store,&patch)?;
        patch["agentCatalogs"]["codex"]["searchModels"] = json!([]);
        assert!(agent_switch::check_edit(root,&store,&patch).is_err());
        Ok(())
    }

    #[test]
    fn search_binding_protects_the_provider_until_session_expiry() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let db = Connection::open(root.join("matou.sqlite"))?;
        db.execute_batch("CREATE TABLE provider_bindings(provider TEXT, resume_state TEXT, metadata_json TEXT)")?;
        db.execute(
            "INSERT INTO provider_bindings VALUES ('codex','available',?1)",
            [json!({"agentWebSearch":{"source":"claude-code","providerId":"search","model":"lookup"}}).to_string()],
        )?;
        agent_switch::ensure_unbound(root, "codex", "search")?;
        assert!(agent_switch::ensure_unbound(root, "claude-code", "search").is_err());
        db.execute("UPDATE provider_bindings SET resume_state='expired'", [])?;
        agent_switch::ensure_unbound(root, "claude-code", "search")
    }

    #[test]
    fn update_timer_waits_for_initial_delay_and_then_polls() -> Result<()> {
        let (worker, jobs) = mpsc::channel();
        let initial = Duration::from_millis(150);
        let interval = Duration::from_millis(260);
        let bound = Duration::from_secs(3);
        let start = Instant::now();
        let schedule = AutoUpdateSchedule::start(initial, interval, worker)?;
        assert_eq!(
            jobs.recv_timeout(Duration::from_millis(25)).err(),
            Some(mpsc::RecvTimeoutError::Timeout)
        );
        assert!(matches!(
            jobs.recv_timeout(bound)?,
            UpdateJob::BackgroundCheck
        ));
        assert!(start.elapsed() >= initial);
        assert!(matches!(
            jobs.recv_timeout(bound)?,
            UpdateJob::BackgroundCheck
        ));
        assert!(start.elapsed() >= initial + interval);
        drop(schedule);
        Ok(())
    }

    #[test]
    fn update_timer_stops_immediately_during_long_wait() -> Result<()> {
        let (worker, jobs) = mpsc::channel();
        let root = tempfile::tempdir()?;
        let mut wiring = RuntimeWiring::new(OfflineFixtures::default(), root.path(), false)?;
        let live = wiring.live_update.as_mut().unwrap();
        assert!(!live.background_checks);
        live.schedule = Some(AutoUpdateSchedule::start(
            Duration::ZERO,
            AUTO_UPDATE_INTERVAL,
            worker,
        )?);
        assert!(matches!(
            jobs.recv_timeout(Duration::from_secs(3))?,
            UpdateJob::BackgroundCheck
        ));
        let start = Instant::now();
        drop(wiring);
        let elapsed = start.elapsed();
        assert!(elapsed < Duration::from_millis(500), "{elapsed:?}");
        assert_eq!(
            jobs.try_recv().err(),
            Some(mpsc::TryRecvError::Disconnected)
        );
        Ok(())
    }

    #[test]
    fn claude_allocation_synchronizes_opus_and_preserves_independent_routes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path();
        let store = ProviderConfigStore::new(path, ProviderConfigLocale::En);
        let db = Connection::open(path.join("matou.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE preferences (key TEXT PRIMARY KEY, value_json TEXT, updated_at INTEGER)",
        )?;
        let add = |name| -> Result<String> {
            Ok(store.upsert(&json!({
                "cli":"claude-code","name":name,"endpoint":"https://api.example.invalid",
                "model":"test-model","apiKey":"test-key"
            }))?["id"]
                .as_str()
                .unwrap()
                .into())
        };
        let alpha = add("Alpha")?;
        let beta = add("Beta")?;
        let independent = add("Independent")?;
        let patch = json!({"providerId":independent,"model":"test-model"});
        let compaction = json!({"mode":"custom","providerId":independent,"model":"test-model"});
        save_role_assignments(path, 1, &json!({}), Some(&patch), Some(&compaction))?;

        let all = |provider: &str| -> Value {
            use matou_native_core::claude_role_budget::CLAUDE_ROLES;
            json!(
                CLAUDE_ROLES
                    .into_iter()
                    .map(|role| (
                        role,
                        json!({
                            "providerId":provider,"model":"test-model"
                        })
                    ))
                    .collect::<std::collections::BTreeMap<_, _>>()
            )
        };
        let mut mixed = all(&alpha);
        mixed["opus"]["providerId"] = json!(beta);
        save_role_assignments_inner(path, 2, &mixed, None, None, Some((&store, None)))?;
        assert_eq!(store.snapshot()?["activeProviderIds"]["claude-code"], beta);
        save_role_assignments_inner(
            path,
            3,
            &all(&alpha),
            None,
            None,
            Some((&store, Some(&alpha))),
        )?;
        assert_eq!(load_role_preferences(path).assignments.len(), 4);
        assert_eq!(store.snapshot()?["activeProviderIds"]["claude-code"], alpha);
        save_role_assignments_inner(path, 4, &json!({}), None, None, Some((&store, Some(&beta))))?;
        let saved = load_role_preferences(path);
        assert!(saved.assignments.is_empty());
        assert_eq!(saved.web_search.unwrap().provider_id, independent);
        assert_eq!(saved.compaction["providerId"], independent);
        assert_eq!(store.snapshot()?["activeProviderIds"]["claude-code"], beta);
        assert!(claude_provider_replacement(path, &store, &beta).is_err());
        assert!(claude_provider_replacement(path, &store, &independent).is_err());
        Ok(())
    }

    #[test]
    fn claude_deletion_checks_saved_roles_and_repairs_a_stale_active_id() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path();
        let store = ProviderConfigStore::new(path, ProviderConfigLocale::En);
        let db = Connection::open(path.join("matou.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE preferences (key TEXT PRIMARY KEY, value_json TEXT, updated_at INTEGER)",
        )?;
        let add = |name| -> Result<String> {
            Ok(store.upsert(&json!({
                "cli":"claude-code","name":name,"endpoint":"https://api.example.invalid",
                "model":"test-model","apiKey":"test-key"
            }))?["id"]
                .as_str()
                .unwrap()
                .into())
        };
        let stale = add("Stale active")?;
        let used = add("Assigned")?;
        store.set_active("claude-code", &stale)?;
        let mut assignments = json!({
            "opus":{"providerId":used,"model":"test-model"},
            "sonnet":{"providerId":used,"model":"test-model"},
        });
        save_role_assignments(path, 1, &assignments, None, None)?;
        assert!(
            claude_provider_replacement(path, &store, &stale).is_err(),
            "implicit Haiku still uses the active provider"
        );
        assignments["haiku"] = assignments["opus"].clone();
        save_role_assignments(path, 2, &assignments, None, None)?;
        assert!(claude_provider_replacement(path, &store, &used).is_err());
        let replacement = claude_provider_replacement(path, &store, &stale)?;
        assert_eq!(replacement.as_deref(), Some(used.as_str()));
        let snapshot =
            store.delete_with_replacement("claude-code", &stale, replacement.as_deref())?;
        assert_eq!(snapshot["activeProviderIds"]["claude-code"], used);
        assert!(
            !snapshot["providers"]["claude-code"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["id"] == stale)
        );
        assert_eq!(load_role_preferences(path).assignments.len(), 3);
        Ok(())
    }

    #[test]
    fn unknown_role_and_exact_binding_cannot_apply_a_table_edit() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = ProviderConfigStore::new(root.path(), ProviderConfigLocale::ZhCn);
        store.upsert(&json!({"name":"API","cli":"claude-code","endpoint":"https://example.invalid","apiKey":"fixture","model":"default-model"}))?;
        let mut binding = ProviderBinding {
            id: "b".into(),
            provider_session_id: "conversation".into(),
            resumable: false,
            restore_state: "failed".into(),
            metadata: json!({"restoreIssue":{"role":null,"providerId":"subscription","kind":"quota","retryAt":123}}),
        };
        let unknown = quota_recovery_options(root.path(), &store, &binding, &[])?;
        assert!(unknown["role"].is_null());
        assert_eq!(unknown["applyAllowed"], false);
        assert!(
            unknown["options"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["model"] == "default-model")
        );
        binding.metadata["modelSelection"] = json!("exact");
        binding.metadata["assignedRole"] = json!("haiku");
        let fixed = quota_recovery_options(root.path(), &store, &binding, &[])?;
        assert_eq!(fixed["options"], json!([]));
        assert_eq!(fixed["applyAllowed"], false);
        assert_eq!(fixed["issue"]["retryAt"], 123);
        Ok(())
    }

    #[test]
    fn role_assignment_writer_uses_runtime_pragmas() -> Result<()> {
        let root = tempfile::tempdir()?;
        let owner = Connection::open(root.path().join("matou.sqlite"))?;
        configure_connection(&owner)?;
        let writer = open_role_assignments_writer(root.path())?;
        let pragma = |name| writer.pragma_query_value(None, name, |row| row.get::<_, i64>(0));
        let journal: String = writer.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
        assert_eq!(journal, "wal");
        assert_eq!(pragma("busy_timeout")?, 5000);
        assert_eq!(pragma("foreign_keys")?, 1);
        assert_eq!(pragma("trusted_schema")?, 0);
        assert_eq!(pragma("synchronous")?, 2);
        Ok(())
    }

    #[test]
    fn permission_restart_with_expired_binding_reads_preferences_for_the_new_run() -> Result<()> {
        let root = tempfile::tempdir()?;
        let options = LaunchOptions {
            data_root: root.path().join("data"),
            workspace: root.path().join("workspace"),
            shell_home: root.path().join("home"),
            shell: "/bin/zsh".into(),
        };
        let BootstrapResult::Writable {
            mut connection,
            ownership,
            ..
        } = startup::open(&options.data_root, "seed")?
        else {
            bail!("test database is not writable");
        };
        let session = hierarchy::bootstrap_window(
            &mut connection,
            &CommandMetadata {
                command_id: id(),
                command_type: "window.bootstrap".into(),
                request_hash: "seed".into(),
                causation_id: None,
                correlation_id: None,
            },
            &BootstrapWindowInput {
                window_id: "main-window-1".into(),
                default_root_directory: options.workspace.to_string_lossy().into_owned(),
                default_name: "Workspace".into(),
                now: 1,
            },
            &hierarchy_ids(),
            "默认",
            1,
        )?
        .session
        .context("seed session")?;
        connection.execute(
            "UPDATE sessions SET kind='claude-code' WHERE id=?",
            [&session.id],
        )?;
        connection.execute(
            "INSERT INTO provider_bindings
                (id, session_id, provider, provider_session_id, resume_state, metadata_json,
                 created_at, updated_at, invalidated_at, validated_at)
             VALUES ('old-binding', ?, 'claude-code', 'old-conversation', 'expired',
                     '{\"model\":\"bound-fixture-model\"}', 1, 1, 1, 1)",
            [&session.id],
        )?;
        let mut owner = ShellOwner::new(connection, ownership, id)?;
        assert!(
            !owner
                .claude_binding(&session.id)?
                .context("expired binding")?
                .resumable
        );
        let (role_requests, requests) = mpsc::channel();
        let mut change = PermissionChange {
            claude_carry: None,
            fresh_route: None,
            switch: None,
            profile: LaunchProfile::ClaudeCode,
            mode: "plan".into(),
            binding: None,
            phase: PermissionPhase::Stopping(None),
        };
        assert!(matches!(
            change.advance(
                &mut owner,
                &options,
                &session.id,
                default_terminal_options(),
                &role_requests,
                &mut HashMap::new(),
                &HashMap::new(),
            )?,
            PermissionProgress::Pending
        ));
        let RoleAssignmentsRequest::ForLaunch(reply) = requests.try_recv()? else {
            bail!("permission restart did not request current preferences");
        };
        reply.send(Default::default())?;
        assert!(matches!(change.phase, PermissionPhase::Preparing(Some(_))));
        Ok(())
    }

    #[test]
    fn session_shutdown_failure_reports_backup_outcome() {
        let session_error = || std::io::Error::other("worker cleanup failed").into();
        let completed = shutdown_result(Err(session_error()), Some(Ok(()))).unwrap_err();
        assert!(format!("{completed:#}").contains("clean exit backup completed"));
        assert!(completed.downcast_ref::<std::io::Error>().is_some());

        let backup =
            anyhow!("backup file could not be written").context("clean exit backup failed");
        let failed = shutdown_result(Err(session_error()), Some(Err(backup))).unwrap_err();
        let report = format!("{failed:#}");
        assert!(report.contains("worker cleanup failed"));
        assert!(report.contains("clean exit backup failed: backup file could not be written"));
        assert!(failed.downcast_ref::<std::io::Error>().is_some());
    }

    fn open_raw_test_shell(root: &Path) -> Result<(RuntimeHost, String)> {
        let home = root.join("home");
        std::fs::create_dir_all(&home)?;
        std::fs::write(
            home.join(".zshrc"),
            "[[ -t 0 ]] || return\n/bin/stty raw -echo\nprintf 'MATOU_RAW_SHELL_READY\\r\\n'\nexec /bin/cat > \"$HOME/bytes\"\n",
        )?;
        let runtime = RuntimeHost::start_with_offline_fixtures(
            LaunchOptions {
                data_root: root.join("data"),
                workspace: root.join("workspace"),
                shell_home: home,
                shell: "/bin/zsh".into(),
            },
            OfflineFixtures::default(),
        )?;
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            match next_test_event(&runtime, deadline)? {
                Event::Frame {
                    session_id, screen, ..
                } if screen.cells.chunks(screen.cols).any(|row| {
                    row.iter()
                        .map(|cell| cell.text.as_str())
                        .collect::<String>()
                        .contains("MATOU_RAW_SHELL_READY")
                }) =>
                {
                    return Ok((runtime, session_id));
                }
                Event::Diagnostic(message) => bail!("{message}"),
                _ => {}
            }
        }
    }

    fn next_test_event(runtime: &RuntimeHost, deadline: Instant) -> Result<Event> {
        let event = next_unapplied_test_event(runtime, deadline)?;
        if let Event::Frame {
            session_id,
            sequence,
            ..
        } = &event
        {
            send_test_command(
                runtime,
                Command::Applied {
                    session_id: session_id.clone(),
                    sequence: *sequence,
                },
            )?;
        }
        Ok(event)
    }

    fn next_unapplied_test_event(runtime: &RuntimeHost, deadline: Instant) -> Result<Event> {
        loop {
            match runtime.events.try_recv() {
                Ok(event) => return Ok(event),
                Err(async_channel::TryRecvError::Empty) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(error) => return Err(error).context("waiting for host event"),
            }
        }
    }

    #[test]
    fn scroll_frames_arrive_while_real_pty_output_is_unacknowledged() -> Result<()> {
        use matou_native_core::journal::{Frame, for_each_frame};

        let root = tempfile::tempdir()?;
        let home = root.path().join("home");
        let data_root = root.path().join("data");
        std::fs::create_dir_all(&home)?;
        std::fs::write(
            home.join(".zshrc"),
            "[[ -t 0 ]] || return\nfor n in {1..128}; do print -- history-$n; done\nprint -- SCROLL_FIXTURE_READY\nwhile [[ ! -e \"$HOME/proceed\" ]]; do /bin/sleep 0.02; done\nprint -- SCROLL_FIXTURE_RESUMED\nexec /bin/cat\n",
        )?;
        let mut runtime = RuntimeHost::start_with_offline_fixtures(
            LaunchOptions {
                data_root: data_root.clone(),
                workspace: root.path().join("workspace"),
                shell_home: home.clone(),
                shell: "/bin/zsh".into(),
            },
            OfflineFixtures::default(),
        )?;
        let contains = |screen: &Screen, marker| {
            screen.cells.chunks(screen.cols).any(|row| {
                row.iter()
                    .map(|cell| cell.text.as_str())
                    .collect::<String>()
                    .contains(marker)
            })
        };
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut last_observed = (false, 0, 0);
        let mut applied_through = 0;
        let (session, held_sequence, bottom) = loop {
            match next_unapplied_test_event(&runtime, deadline).with_context(|| {
                let (marker_visible, sequence, offset) = last_observed;
                format!("waiting for scroll fixture: marker_visible={marker_visible}, sequence={sequence}, history_offset={offset}")
            })? {
                Event::Frame {
                    session_id,
                    sequence,
                    screen,
                    ..
                } => {
                    let marker_visible = contains(&screen, "SCROLL_FIXTURE_READY");
                    let offset = screen.scrollbar.offset;
                    last_observed = (marker_visible, sequence, offset);
                    if marker_visible && sequence > applied_through && offset > 10 {
                        // The worker can render the marker before the host has
                        // received the corresponding PTY output sequence.
                        let mut output = Vec::new();
                        for_each_frame(&data_root, &session_id, 1, Some(sequence), |record| {
                            if let Frame::Output { data, .. } = record.frame {
                                output.extend(data);
                            }
                            Ok(())
                        })?;
                        if output.ends_with(b"SCROLL_FIXTURE_READY\r\n")
                            || output.ends_with(b"SCROLL_FIXTURE_READY\n")
                        {
                            break (session_id, sequence, offset);
                        }
                    }
                    send_test_command(
                        &runtime,
                        Command::Applied {
                            session_id,
                            sequence,
                        },
                    )?;
                    applied_through = applied_through.max(sequence);
                }
                Event::Diagnostic(message) => bail!("{message}"),
                _ => {}
            }
        };
        let scroll = |request_id, row| {
            send_test_command(
                &runtime,
                Command::ScrollTo {
                    session_id: session.clone(),
                    row,
                    request_id,
                    pixel_target: true,
                },
            )
        };
        let wait_scroll = |request_id, row| -> Result<()> {
            loop {
                match next_unapplied_test_event(&runtime, deadline)? {
                    Event::Frame {
                        session_id,
                        sequence,
                        screen,
                        scroll_request_id,
                        ..
                    } if session_id == session && scroll_request_id == request_id => {
                        assert_eq!(sequence, held_sequence);
                        assert_eq!(screen.scrollbar.offset, row);
                        return Ok(());
                    }
                    Event::Diagnostic(message) => bail!("{message}"),
                    _ => {}
                }
            }
        };
        scroll(1, 0)?;
        scroll(2, 10)?;
        wait_scroll(2, 10)?;
        scroll(3, bottom)?;
        wait_scroll(3, bottom)?;

        std::fs::write(home.join("proceed"), "")?;
        send_test_command(
            &runtime,
            Command::Applied {
                session_id: session.clone(),
                sequence: held_sequence,
            },
        )?;
        loop {
            match next_test_event(&runtime, deadline)? {
                Event::Frame {
                    session_id,
                    sequence,
                    screen,
                    ..
                } if session_id == session && contains(&screen, "SCROLL_FIXTURE_RESUMED") => {
                    assert!(sequence > held_sequence);
                    break;
                }
                Event::Diagnostic(message) => bail!("{message}"),
                _ => {}
            }
        }
        runtime.shutdown()
    }

    fn send_test_command(runtime: &RuntimeHost, command: Command) -> Result<()> {
        runtime
            .commands
            .send(command)
            .map_err(|_| anyhow!("runtime command channel closed"))
    }

    fn test_input(session: &str, bytes: &[u8]) -> Command {
        Command::Input {
            session_id: session.to_owned(),
            bytes: bytes.to_vec(),
            defer_ordering: true,
        }
    }

    fn queue_test_batch(
        runtime: &RuntimeHost,
        commands: impl IntoIterator<Item = Command>,
    ) -> Result<()> {
        let (paused, wait_paused) = mpsc::channel();
        let (resume, wait_resume) = mpsc::channel();
        send_test_command(
            runtime,
            Command::TestPause {
                paused,
                resume: wait_resume,
            },
        )?;
        wait_paused.recv_timeout(Duration::from_secs(8))?;
        for command in commands {
            send_test_command(runtime, command)?;
        }
        resume.send(())?;
        Ok(())
    }

    fn assert_raw_shell_input(root: &Path, expected: &[u8]) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let actual = match std::fs::read(root.join("home/bytes")) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(error) => return Err(error.into()),
            };
            assert!(
                expected.starts_with(&actual),
                "unexpected Shell input: {actual:?}"
            );
            if actual == expected {
                return Ok(());
            }
            ensure!(
                Instant::now() < deadline,
                "incomplete Shell input: {actual:?}"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn frozen_write_does_not_advance_the_shell_tracker() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (mut runtime, session_id) = open_raw_test_shell(root.path())?;
        let freeze = |frozen| -> Result<()> {
            let (reply, result) = mpsc::channel();
            send_test_command(
                &runtime,
                Command::TestFreezeShellWrites {
                    session_id: session_id.clone(),
                    frozen,
                    reply,
                },
            )?;
            result.recv_timeout(Duration::from_secs(3))??;
            Ok(())
        };
        freeze(true)?;
        for bytes in [&b"claude\r"[..], b"clau"] {
            send_test_command(&runtime, test_input(&session_id, bytes))?;
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Event::Diagnostic(error) = next_test_event(&runtime, deadline)? {
                    assert_eq!(error, "session output is frozen");
                    break;
                }
            }
        }
        freeze(false)?;
        send_test_command(&runtime, test_input(&session_id, b"de\r"))?;
        assert_raw_shell_input(root.path(), b"de\r")?;
        runtime.shutdown()?;
        let db = startup::open_read_only(&root.path().join("data/matou.sqlite"))?;
        let card =
            matou_native_core::sessions::get_session(&db, &session_id)?.context("Shell card")?;
        assert_eq!(card.kind, "shell");
        assert_eq!(
            matou_native_core::sessions::list_runs(&db, &session_id)?.len(),
            1
        );
        Ok(())
    }

    #[test]
    fn saving_language_and_time_zone_does_not_unlock_a_frozen_process() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (mut runtime, session_id) = open_raw_test_shell(root.path())?;
        let freeze = |frozen| -> Result<()> {
            let (reply, result) = mpsc::channel();
            send_test_command(
                &runtime,
                Command::TestFreezeShellWrites {
                    session_id: session_id.clone(),
                    frozen,
                    reply,
                },
            )?;
            result.recv_timeout(Duration::from_secs(3))??;
            Ok(())
        };
        freeze(true)?;
        let data = root.path().join("data");
        save_locale_preference(&data, LocalePreference::English)?;
        assert_eq!(read_locale_preference(&data), LocalePreference::English);
        send_test_command(
            &runtime,
            Command::SetTimeZoneSettings {
                request_id: 51,
                time_zone: json!("UTC"),
            },
        )?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Event::TimeZoneSettings(reply) = next_test_event(&runtime, deadline)? {
                assert_eq!(reply.request_id, 51);
                assert_eq!(reply.result.unwrap().time_zone, "UTC");
                break;
            }
        }
        send_test_command(&runtime, test_input(&session_id, b"must remain frozen\r"))?;
        loop {
            if let Event::Diagnostic(error) = next_test_event(&runtime, deadline)? {
                assert_eq!(error, "session output is frozen");
                break;
            }
        }
        freeze(false)?;
        send_test_command(&runtime, test_input(&session_id, b"allowed\r"))?;
        assert_raw_shell_input(root.path(), b"allowed\r")?;
        runtime.shutdown()
    }

    #[test]
    fn faulted_storage_gates_input_and_supports_retry_and_idempotent_end() -> Result<()> {
        let root = tempfile::tempdir()?;
        let BootstrapResult::Writable {
            mut connection,
            ownership,
            ..
        } = startup::open(root.path(), "storage-pause")?
        else {
            bail!("test database is not writable");
        };
        let ids = hierarchy_ids();
        hierarchy::bootstrap_window(
            &mut connection,
            &CommandMetadata {
                command_id: id(),
                command_type: "window.bootstrap".into(),
                request_hash: "fixture".into(),
                causation_id: None,
                correlation_id: None,
            },
            &BootstrapWindowInput {
                window_id: "test-window".into(),
                default_root_directory: root.path().to_string_lossy().into_owned(),
                default_name: "Workspace".into(),
                now: 1,
            },
            &ids,
            "默认",
            1,
        )?;
        let shell = root.path().join("fixture-shell");
        std::fs::write(
            &shell,
            "#!/bin/sh\nprintf 'READY\\n'\nwhile IFS= read -r line; do printf '%s\\n' \"$line\"; done\n",
        )?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o700))?;
        let mut owner = ShellOwner::new(connection, ownership, id)?;
        let session_id = ids.session_id;
        owner.launch(
            SessionOptions {
                session_id: session_id.clone(),
                launch: ShellLaunch {
                    profile: LaunchProfile::Shell,
                    argv: Vec::new(),
                    executable: shell,
                    cwd: root.path().into(),
                    data_root: root.path().into(),
                    inherited_env: BTreeMap::from([("HOME".into(), root.path().into())]),
                    env: BTreeMap::new(),
                    cols: 80,
                    rows: 24,
                },
                terminal: default_terminal_options(),
                journal: JournalOptions {
                    max_segment_bytes: 512,
                    ..JournalOptions::default()
                },
                restored_history: Vec::new(),
                screen_recovery: None,
                collect_history: false,
            },
            false,
            "",
        )?;

        fn wait_for_owner_event(
            owner: &mut ShellOwner,
            mut found: impl FnMut(&SessionEvent) -> bool,
        ) -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                for event in owner.poll(Duration::from_millis(20))? {
                    if let OwnerEvent::Terminal(event) = event
                        && found(&event.event)
                    {
                        return Ok(());
                    }
                }
                ensure!(Instant::now() < deadline, "expected terminal event");
            }
        }
        let mut pid = None;
        wait_for_owner_event(&mut owner, |event| match event {
            SessionEvent::Started { pid: started, .. } => {
                pid = Some(*started as i32);
                false
            }
            SessionEvent::Output { .. } => true,
            _ => false,
        })?;
        let end = || Command::EndStorage {
            session_id: session_id.clone(),
        };
        assert!(!StoragePhase::ReadOnly.accepts(&end()));
        assert!(matches!(
            storage_command_rejected(end(), STORAGE_READ_ONLY, STORAGE_READ_ONLY_TITLE),
            Event::StorageEndResult { session_id: id, result: Err(message) }
                if id == session_id && message.contains(STORAGE_READ_ONLY)
        ));
        owner.send(&session_id, WorkerCommand::EndStorage)?;
        wait_for_owner_event(&mut owner, |event| {
            matches!(event, SessionEvent::StorageEndResult { result: Err(error), .. }
                if error == "Terminal storage is not faulted")
        })?;
        let range = root
            .path()
            .join("journal")
            .join(&session_id)
            .join("range-index.json");
        std::fs::create_dir(&range)?;
        let (reply, written) = mpsc::channel();
        owner.send(
            &session_id,
            WorkerCommand::Write {
                bytes: format!("{}\n", "x".repeat(2048)).into_bytes(),
                origin: InputOrigin::User,
                reply,
            },
        )?;
        written.recv_timeout(Duration::from_secs(5))??;
        wait_for_owner_event(&mut owner, |event| {
            matches!(event, SessionEvent::StorageFault { .. })
        })?;

        let (events, _) = async_channel::unbounded();
        let mut promotions = HashMap::new();
        let mut submission = HashMap::new();
        let mut operations = Vec::new();
        let mut send_keys =
            |owner: &mut ShellOwner, operations: &mut Vec<WorkerOperation>, bytes: &[u8]| {
                send_input(
                    owner,
                    PendingInput {
                        workspace_id: ids.workspace_id.clone(),
                        session_id: session_id.clone(),
                        bytes: bytes.to_vec(),
                        defer_ordering: true,
                    },
                    &mut promotions,
                    &mut submission,
                    operations,
                    &events,
                )
            };
        send_keys(&mut owner, &mut operations, b"clau")?;
        let (_, rejected, _) = operations.pop().context("paused write")?;
        let error = rejected.recv_timeout(Duration::from_secs(5))?.unwrap_err();
        assert_eq!(error.to_string(), "session storage is paused");

        let (reply, failed) = mpsc::channel();
        owner.send(&session_id, WorkerCommand::RetryStorage { reply })?;
        assert!(failed.recv_timeout(Duration::from_secs(5))?.is_err());
        wait_for_owner_event(
            &mut owner,
            |event| matches!(event, SessionEvent::StorageFault { retained_bytes, .. } if *retained_bytes > 0),
        )?;
        std::fs::remove_dir(&range)?;
        let (reply, recovered) = mpsc::channel();
        owner.send(&session_id, WorkerCommand::RetryStorage { reply })?;
        recovered.recv_timeout(Duration::from_secs(5))??;
        wait_for_owner_event(&mut owner, |event| {
            matches!(event, SessionEvent::StorageRecovered { .. })
        })?;

        send_keys(&mut owner, &mut operations, b"de\r")?;
        let pending = submission
            .remove(&session_id)
            .context("resumed Shell submission")?;
        assert!(
            pending
                .decision
                .recv_timeout(Duration::from_secs(5))?
                .is_none()
        );
        let (_, written, _) = operations.pop().context("resumed write")?;
        written.recv_timeout(Duration::from_secs(5))??;
        assert!(promotions.is_empty());

        // A second outage can end only this run. The existing card remains
        // attached to the scene, and the closed worker still serves its screen.
        std::fs::remove_file(&range)?;
        std::fs::create_dir(&range)?;
        let (reply, written) = mpsc::channel();
        owner.send(
            &session_id,
            WorkerCommand::Write {
                bytes: format!("{}\n", "y".repeat(2048)).into_bytes(),
                origin: InputOrigin::User,
                reply,
            },
        )?;
        written.recv_timeout(Duration::from_secs(5))??;
        wait_for_owner_event(&mut owner, |event| {
            matches!(event, SessionEvent::StorageFault { .. })
        })?;
        let view = |owner: &ShellOwner| -> Result<Screen> {
            let (reply, screen) = mpsc::channel();
            owner.send(&session_id, WorkerCommand::Screen { reply })?;
            screen.recv_timeout(Duration::from_secs(5))?
        };
        let saved_screen = view(&owner)?;
        let previous = owner.graph(&ids.scene_id, None)?;
        for _ in 0..2 {
            owner.send(&session_id, WorkerCommand::EndStorage)?;
            wait_for_owner_event(&mut owner, |event| {
                matches!(event, SessionEvent::StorageEndResult { result: Ok(()), .. })
            })?;
        }
        let stopped = owner
            .session(&session_id)?
            .expect("storage end retains the card");
        assert!(stopped.archived_at.is_none());
        assert_eq!(stopped.status, "exited");
        assert_eq!(view(&owner)?, saved_screen);
        let after = owner.graph(&ids.scene_id, None)?;
        assert_eq!(
            previous["nodes"].as_array().unwrap().len(),
            after["nodes"].as_array().unwrap().len()
        );
        assert_eq!(
            previous["nodes"][0]["sessionId"],
            after["nodes"][0]["sessionId"],
        );
        assert_eq!(after["nodes"][0]["workStatus"], "exited");
        let pid = pid.context("fixture PTY was started")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        // Signal zero only checks whether the isolated fixture PID still exists.
        while unsafe { libc::kill(pid, 0) } == 0 {
            ensure!(
                Instant::now() < deadline,
                "faulted fixture PTY did not stop"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
        std::fs::remove_dir(&range)?;
        owner.shutdown()?;
        Ok(())
    }

    #[test]
    fn clearing_copy_suppresses_interrupt_and_forwards_the_failed_clear_input() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (mut runtime, session_id) = open_raw_test_shell(root.path())?;
        send_test_command(&runtime, test_input(&session_id, b"cla"))?;
        assert_raw_shell_input(root.path(), b"cla")?;

        // Queue Copy behind the qualifying submission and ahead of the owner's
        // Clearing poll. The failed Ctrl+U keeps the old PTY available for inspection.
        queue_test_batch(
            &runtime,
            [
                Command::TestFailPromotionClear {
                    session_id: session_id.clone(),
                },
                test_input(&session_id, b"ude\r"),
                Command::CopySelection {
                    session_id: session_id.clone(),
                    request_id: 42,
                    interrupt_if_empty: true,
                },
            ],
        )?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match next_test_event(&runtime, deadline)? {
                Event::Copied {
                    request_id: 42,
                    text,
                } => {
                    assert_eq!(text, "");
                    break;
                }
                Event::Diagnostic(error) => bail!("{error}"),
                _ => {}
            }
        }

        assert_raw_shell_input(root.path(), b"claude\r")?;
        runtime.shutdown()?;
        Ok(())
    }

    #[test]
    fn successful_fallback_does_not_reuse_the_submitted_shell_prefix() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (mut runtime, session_id) = open_raw_test_shell(root.path())?;
        send_test_command(&runtime, test_input(&session_id, b"clau"))?;
        assert_raw_shell_input(root.path(), b"clau")?;
        send_test_command(
            &runtime,
            Command::TestFailPromotionClear {
                session_id: session_id.clone(),
            },
        )?;
        send_test_command(&runtime, test_input(&session_id, b"de\r"))?;
        assert_raw_shell_input(root.path(), b"claude\r")?;
        send_test_command(&runtime, test_input(&session_id, b"de\r"))?;
        assert_raw_shell_input(root.path(), b"claude\rde\r")?;
        runtime.shutdown()?;
        let db = startup::open_read_only(&root.path().join("data/matou.sqlite"))?;
        assert_eq!(
            matou_native_core::sessions::list_runs(&db, &session_id)?.len(),
            1
        );
        Ok(())
    }

    #[test]
    fn shutdown_in_clearing_has_the_same_saved_status_as_plain_shell_shutdown() -> Result<()> {
        for clearing in [false, true] {
            let root = tempfile::tempdir()?;
            let (mut runtime, session_id) = open_raw_test_shell(root.path())?;
            if clearing {
                queue_test_batch(
                    &runtime,
                    [test_input(&session_id, b"claude\r"), Command::Shutdown],
                )?;
            }
            runtime.shutdown()?;
            let db = startup::open_read_only(&root.path().join("data/matou.sqlite"))?;
            let (kind, status): (String, String) = db.query_row(
                "SELECT kind, work_status FROM sessions WHERE id=?",
                [&session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!((kind.as_str(), status.as_str()), ("shell", "exited"));
            assert_eq!(
                matou_native_core::sessions::list_runs(&db, &session_id)?.len(),
                1
            );
        }
        Ok(())
    }

    #[test]
    fn interaction_precedes_queued_focus_and_shutdown() -> Result<()> {
        let root = std::env::temp_dir().join(format!("matou-interaction-order-{}", id()));
        check_interaction_order(&root)
            .with_context(|| format!("isolated bridge data: {}", root.display()))?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    fn two_test_shells(root: &Path) -> Result<(RuntimeHost, String, String, String)> {
        let options = LaunchOptions {
            data_root: root.join("data"),
            workspace: root.join("workspace"),
            shell_home: root.join("home"),
            shell: "/bin/zsh".into(),
        };
        let window_id = "main-window-1";
        let (scene, first, second) = {
            let BootstrapResult::Writable {
                mut connection,
                ownership,
                ..
            } = startup::open(&options.data_root, "seed")?
            else {
                bail!("test database is not writable");
            };
            let original = hierarchy::bootstrap_window(
                &mut connection,
                &CommandMetadata {
                    command_id: id(),
                    command_type: "window.bootstrap".into(),
                    request_hash: "seed".into(),
                    causation_id: None,
                    correlation_id: None,
                },
                &BootstrapWindowInput {
                    window_id: window_id.into(),
                    default_root_directory: options.workspace.to_string_lossy().into_owned(),
                    default_name: "Workspace".into(),
                    now: 1,
                },
                &hierarchy_ids(),
                "默认",
                1,
            )?;
            let scene = original.scene.context("seed scene")?.id;
            let first = original.session.context("seed session")?.id;
            let mut owner = ShellOwner::new(connection, ownership, id)?;
            let (selection, _, _) = navigate(
                &mut owner,
                window_id,
                Command::CreateShellSibling {
                    scene_id: scene.clone(),
                    source_session_id: first.clone(),
                    parent_session_id: None,
                },
                None,
                Path::new("."),
            )?;
            (
                scene,
                first,
                selection.session.context("sibling session")?.id,
            )
        };

        let bridge = RuntimeHost::start_with_offline_fixtures(options, OfflineFixtures::default())?;
        let mut ready = HashSet::new();
        let deadline = Instant::now() + Duration::from_secs(8);
        while !ready.contains(&first) || !ready.contains(&second) {
            match next_test_event(&bridge, deadline)? {
                Event::Frame { session_id, .. } => {
                    ready.insert(session_id);
                }
                Event::Diagnostic(message) => bail!("{message}"),
                _ => {}
            }
        }
        Ok((bridge, scene, first, second))
    }

    #[test]
    fn undecided_shell_submission_does_not_block_other_input_focus_or_shutdown() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("home");
        std::fs::create_dir_all(&home)?;
        std::fs::write(
            home.join(".zshrc"),
            "TRAPHUP() { if [[ $OTHER = 1 ]]; then : > \"$HOME/other-stopping\"; fi; exit 0; }\n",
        )?;
        let (mut bridge, scene, other, blocked) = two_test_shells(root.path())?;
        let pause_worker = |bridge: &RuntimeHost| -> Result<Sender<()>> {
            let (paused, wait_paused) = mpsc::channel();
            let (resume, wait_resume) = mpsc::channel();
            send_test_command(
                bridge,
                Command::TestPauseShellWorker {
                    session_id: blocked.clone(),
                    paused,
                    resume: wait_resume,
                },
            )?;
            wait_paused.recv_timeout(Duration::from_secs(3))?;
            Ok(resume)
        };
        let await_file = |name, expected| -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(3);
            while std::fs::read_to_string(home.join(name)).ok().as_deref() != Some(expected) {
                ensure!(
                    Instant::now() < deadline,
                    "waiting for Shell to write {name}"
                );
                thread::sleep(Duration::from_millis(2));
            }
            Ok(())
        };

        let resume = pause_worker(&bridge)?;
        for command in [
            test_input(&blocked, b"printf first > \"$HOME/ordered\"\r"),
            test_input(&blocked, b"printf second >> \"$HOME/ordered\"\r"),
            test_input(&other, b"OTHER=1; printf ready > \"$HOME/other\"\r"),
            Command::FocusSession {
                scene_id: scene,
                session_id: other.clone(),
            },
        ] {
            send_test_command(&bridge, command)?;
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match next_test_event(&bridge, deadline)? {
                Event::Navigation { graph, .. } if graph["focusedSessionId"] == other => break,
                Event::NavigationFailed { message, .. } | Event::Diagnostic(message) => {
                    bail!("{message}");
                }
                _ => {}
            }
        }
        await_file("other", "ready")?;
        assert!(!home.join("ordered").exists());
        resume.send(())?;
        await_file("ordered", "firstsecond")?;

        let resume = pause_worker(&bridge)?;
        send_test_command(&bridge, test_input(&blocked, b"printf queued\r"))?;
        send_test_command(&bridge, Command::Shutdown)?;
        // Shutdown must reach the other PTY while the first worker is still paused.
        await_file("other-stopping", "")?;
        resume.send(())?;
        bridge.shutdown()?;
        Ok(())
    }

    fn check_interaction_order(root: &Path) -> Result<()> {
        let database = root.join("data/matou.sqlite");
        let (mut bridge, scene, first, second) = two_test_shells(root)?;
        // Hold the owner at a test barrier so all four messages are in one batch.
        let (paused, wait_paused) = mpsc::channel();
        let (resume, wait_resume) = mpsc::channel();
        bridge
            .commands
            .send(Command::TestPause {
                paused,
                resume: wait_resume,
            })
            .map_err(|_| anyhow!("runtime command channel closed"))?;
        wait_paused.recv_timeout(Duration::from_secs(8))?;
        let input = |session: &str| Command::Input {
            session_id: session.to_owned(),
            bytes: vec![13],
            defer_ordering: true,
        };
        for command in [
            input(&second),
            Command::FocusSession {
                scene_id: scene,
                session_id: first.clone(),
            },
            input(&first),
            Command::Shutdown,
        ] {
            bridge
                .commands
                .send(command)
                .map_err(|_| anyhow!("runtime command channel closed"))?;
        }
        resume.send(())?;
        let events = bridge.events.clone();
        bridge.shutdown()?;

        let focus_graph = std::iter::from_fn(|| events.try_recv().ok())
            .find_map(|event| match event {
                Event::Navigation { graph, .. } => Some(graph),
                _ => None,
            })
            .context("focus navigation graph")?;
        let previous = focus_graph["nodes"]
            .as_array()
            .context("focus navigation nodes")?
            .iter()
            .find(|node| node["sessionId"] == second)
            .context("previously focused Shell")?;
        let connection = startup::open_read_only(&database)?;
        let membership = |session: &str| {
            connection.query_row(
                "SELECT last_user_interaction_seq, pending_user_interaction_seq
                 FROM session_canvas_memberships WHERE session_id = ?",
                [session],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
        };
        let receipts: i64 = connection.query_row(
            "SELECT count(*) FROM command_deduplication WHERE command_type = 'session.user-interaction'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            (
                previous["lastUserInteractionSeq"].as_i64(),
                membership(&second)?,
                membership(&first)?,
                receipts
            ),
            (Some(1), (1, 0), (2, 0), 2),
            "focus must settle the first input, and shutdown must settle the next one"
        );
        Ok(())
    }
}

// Only the isolated stock-TUI fixture invokes this test. Its temporary
// wrapper confines the CLI to a signed-out synthetic root and loopback.
#[cfg(all(test, target_os = "macos"))]
#[test]
#[ignore = "requires scripts/check-dsh-switch.py --standard-runtime"]
fn standard_overlay_fixture() -> Result<()> {
    use matou_native_core::provider_config::AgentRoute;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let root = std::env::current_dir()?;
    let port = std::env::var("FIXTURE_PORT")?.parse::<u16>()?;
    let endpoint = format!("http://127.0.0.1:{port}/v1");
    let make = |id: &str, model: &str| AgentRoute {
        thinking_switch: false,
        upstream_protocol: None,
        via_chat: false,
        target: AgentTarget {
            source: "claude-code".into(),
            provider_id: id.into(),
            model: model.into(),
        },
        endpoint: endpoint.clone(),
        api_key: "synthetic".into(),
        capacity: 128000,
        context_window: None,
        effort: None,
        compaction: None,
    };
    let mut route = make("fixture-A", "fixture-A");
    route.compaction = Some(Box::new(make("fixture-B", "summary-b")));
    let plan = crate::dsh_launch::DshLaunchPlan {
        cwd: root.join("work"),
        executable: root.join("probe"),
        argv: vec![crate::dsh_launch::DUMP_CONFIG_ARGS[0].into()],
        environment: std::env::vars_os().collect(),
        mode: crate::dsh_launch::DshLaunchMode::Fresh,
    };
    let base = dump_dsh_config(&plan, &root)?;
    verify_dsh_summary(&plan, &root, &base, &route)?;
    let observer = crate::dsh_launch::observation_patch(
        &base,
        root.join("observer/bridge.mjs").to_str().unwrap(),
        &format!("http://127.0.0.1:{port}/observe"),
        "synthetic",
    )?;
    let checked = crate::dsh_launch::require_standard(&observer, &route.binding())?;
    let patch = crate::dsh_launch::model_patch(&base, &route)?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(root.join("observation.yml"))?;
    file.write_all(checked.as_bytes())?;
    file.write_all(patch.as_bytes())?;
    Ok(())
}
