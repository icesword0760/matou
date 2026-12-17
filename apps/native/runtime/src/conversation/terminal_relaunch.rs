//! Provider-bound plans for reopening the original CLI after a conversation
//! view handoff.
//!
//! This module only resolves a launch plan. The owner still starts the PTY
//! through its existing provider-specific launch methods.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
};

use anyhow::Result;
use matou_native_core::{provider_launch::prepare_claude_launch, sessions::ProviderBinding};
use matou_native_terminal::TerminalOptions;

use super::ProviderId;
use crate::{
    antigravity_launch::{
        self, LaunchInput, LaunchMode as AntigravityMode, PermissionMode as AntigravityPermission,
    },
    codex_launch::CodexLaunch,
    codex_resume::Resume as CodexResume,
    dsh_launch::{self, DshLaunchInput, DshLaunchPlan},
    subscription_service::PreparedClaudeLaunch,
};

/// The provider-specific launch plans used by the existing owner launch APIs.
pub enum TerminalRelaunch {
    Claude(PreparedClaudeLaunch),
    Codex(CodexLaunch, Option<CodexResume>),
    Antigravity(antigravity_launch::LaunchPlan, AntigravityPermission),
    Dsh(DshLaunchPlan),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelaunchError {
    EmptySessionId,
    InvalidSessionId,
    EmptyCardId,
    ProviderMismatch {
        expected: ProviderId,
        actual: String,
    },
    BindingNotResumable,
    BindingIdentityMismatch {
        expected: String,
        actual: String,
    },
    MissingWorkingDirectory,
    WorkingDirectoryUnavailable(String),
    UnsupportedProvider(ProviderId),
    PreparationFailed(String),
}

impl std::fmt::Display for RelaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptySessionId => f.write_str("terminal relaunch requires a session ID"),
            Self::InvalidSessionId => {
                f.write_str("terminal relaunch received an invalid session ID")
            }
            Self::EmptyCardId => f.write_str("terminal relaunch requires a card ID"),
            Self::ProviderMismatch { expected, actual } => write!(
                f,
                "terminal relaunch provider mismatch: expected {expected:?}, binding is {actual}"
            ),
            Self::BindingNotResumable => {
                f.write_str("the saved provider binding cannot be resumed")
            }
            Self::BindingIdentityMismatch { expected, actual } => write!(
                f,
                "terminal relaunch session ID mismatch: expected {expected}, binding is {actual}"
            ),
            Self::MissingWorkingDirectory => {
                f.write_str("terminal relaunch is missing the saved working directory")
            }
            Self::WorkingDirectoryUnavailable(path) => {
                write!(
                    f,
                    "terminal relaunch working directory is unavailable: {path}"
                )
            }
            Self::UnsupportedProvider(provider) => {
                write!(f, "terminal relaunch is unsupported for {provider:?}")
            }
            Self::PreparationFailed(message) => {
                write!(f, "terminal relaunch preparation failed: {message}")
            }
        }
    }
}

impl std::error::Error for RelaunchError {}

impl TerminalRelaunch {
    pub fn provider(&self) -> ProviderId {
        match self {
            Self::Claude(_) => ProviderId::Claude,
            Self::Codex(_, _) => ProviderId::Codex,
            Self::Antigravity(_, _) => ProviderId::Antigravity,
            Self::Dsh(_) => ProviderId::Dsh,
        }
    }

    pub fn cwd(&self) -> &Path {
        match self {
            Self::Claude(plan) => &plan.launch.launch.cwd,
            Self::Codex(plan, _) => &plan.launch.cwd,
            Self::Antigravity(plan, _) => &plan.cwd,
            Self::Dsh(plan) => &plan.cwd,
        }
    }

    pub fn argv(&self) -> Vec<OsString> {
        match self {
            Self::Claude(plan) => plan
                .launch
                .launch
                .argv
                .iter()
                .cloned()
                .map(Into::into)
                .collect(),
            Self::Codex(plan, resume) => {
                let mut argv: Vec<OsString> =
                    plan.launch.argv.iter().cloned().map(Into::into).collect();
                if resume.is_some() {
                    argv.extend([
                        "resume".into(),
                        resume
                            .as_ref()
                            .expect("checked resume")
                            .provider_session_id
                            .clone()
                            .into(),
                    ]);
                }
                argv
            }
            Self::Antigravity(plan, _) => plan.argv.clone(),
            Self::Dsh(plan) => plan.argv.clone(),
        }
    }

    pub fn environment(&self) -> BTreeMap<OsString, OsString> {
        match self {
            Self::Claude(plan) => plan.launch.launch.env.clone(),
            Self::Codex(plan, _) => plan.launch.env.clone(),
            Self::Antigravity(plan, _) => plan.environment.clone(),
            Self::Dsh(plan) => plan.environment.clone(),
        }
    }
}

/// Resolve the original provider CLI from the saved binding.
///
/// The binding stores the authoritative cwd and provider metadata. The
/// caller supplies the same data root and terminal geometry used by normal
/// launches, so provider-specific preparation remains shared with production.
pub fn resolve_terminal_relaunch(
    provider: ProviderId,
    root: &Path,
    card_id: &str,
    session_id: &str,
    terminal: &TerminalOptions,
    binding: &ProviderBinding,
) -> Result<TerminalRelaunch, RelaunchError> {
    resolve_terminal_relaunch_with_environment(
        provider,
        root,
        card_id,
        session_id,
        terminal,
        binding,
        std::env::vars_os().collect(),
    )
}

pub fn resolve_terminal_relaunch_with_environment(
    provider: ProviderId,
    root: &Path,
    card_id: &str,
    session_id: &str,
    terminal: &TerminalOptions,
    binding: &ProviderBinding,
    environment: BTreeMap<OsString, OsString>,
) -> Result<TerminalRelaunch, RelaunchError> {
    validate_terminal_relaunch(provider, root, card_id, session_id, binding)?;
    let cwd = binding
        .metadata
        .get("cwd")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
        .ok_or(RelaunchError::MissingWorkingDirectory)?;
    if !cwd.is_dir() {
        return Err(RelaunchError::WorkingDirectoryUnavailable(
            cwd.display().to_string(),
        ));
    }
    match provider {
        ProviderId::Claude => {
            let plan = prepare_claude_launch(
                root,
                &cwd,
                &binding.metadata,
                Some(session_id),
                environment,
                terminal.cols,
                terminal.rows,
            )
            .map(Into::into)
            .map_err(|error| RelaunchError::PreparationFailed(error.to_string()))?;
            Ok(TerminalRelaunch::Claude(plan))
        }
        ProviderId::Codex => {
            let (plan, resume) = crate::codex_resume::prepare(
                root,
                &cwd,
                Some(binding),
                false,
                environment,
                terminal.cols,
                terminal.rows,
                None,
            )
            .map_err(|error| RelaunchError::PreparationFailed(error.to_string()))?;
            Ok(TerminalRelaunch::Codex(plan, resume))
        }
        ProviderId::Antigravity => {
            let permission = AntigravityPermission::from_saved(
                binding.metadata["permissionMode"]
                    .as_str()
                    .unwrap_or_default(),
            );
            let plan = antigravity_launch::prepare(LaunchInput {
                cwd: &cwd,
                settings_path: None,
                model: binding.metadata["model"].as_str(),
                permission,
                mode: AntigravityMode::Resume(session_id.to_owned()),
                inherited_environment: environment,
                run_environment: Default::default(),
            })
            .map_err(|error| RelaunchError::PreparationFailed(error.to_string()))?;
            Ok(TerminalRelaunch::Antigravity(plan, permission))
        }
        ProviderId::Dsh => {
            let plan = dsh_launch::prepare(DshLaunchInput {
                cwd: &cwd,
                patch_path: None,
                resume_session_id: Some(session_id),
                inherited_environment: environment,
                run_environment: Default::default(),
            })
            .map_err(|error| RelaunchError::PreparationFailed(error.to_string()))?;
            Ok(TerminalRelaunch::Dsh(plan))
        }
    }
}

/// Validate the identity and saved working directory before the owner asks a
/// provider launcher to prepare a PTY. This keeps the transaction gate small
/// when the caller already has a prepared plan from the normal launch path.
pub fn validate_terminal_relaunch(
    provider: ProviderId,
    root: &Path,
    card_id: &str,
    session_id: &str,
    binding: &ProviderBinding,
) -> Result<(), RelaunchError> {
    validate_request(provider, root, card_id, session_id, binding)?;
    let cwd = binding
        .metadata
        .get("cwd")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .map(Path::new)
        .ok_or(RelaunchError::MissingWorkingDirectory)?;
    if !cwd.is_dir() {
        return Err(RelaunchError::WorkingDirectoryUnavailable(
            cwd.display().to_string(),
        ));
    }
    Ok(())
}

fn validate_request(
    provider: ProviderId,
    root: &Path,
    card_id: &str,
    session_id: &str,
    binding: &ProviderBinding,
) -> Result<(), RelaunchError> {
    if root.as_os_str().is_empty() {
        return Err(RelaunchError::PreparationFailed(
            "data root is missing".into(),
        ));
    }
    if card_id.trim().is_empty() {
        return Err(RelaunchError::EmptyCardId);
    }
    if session_id.is_empty() {
        return Err(RelaunchError::EmptySessionId);
    }
    if session_id.len() > 160
        || session_id
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(RelaunchError::InvalidSessionId);
    }
    if !binding.resumable {
        return Err(RelaunchError::BindingNotResumable);
    }
    if binding.provider_session_id != session_id {
        return Err(RelaunchError::BindingIdentityMismatch {
            expected: session_id.to_owned(),
            actual: binding.provider_session_id.clone(),
        });
    }
    let expected_kind = match provider {
        ProviderId::Claude => "claude-code",
        ProviderId::Codex => "codex",
        ProviderId::Antigravity => "antigravity",
        ProviderId::Dsh => "dsh",
    };
    if let Some(actual) = binding.metadata["provider"].as_str()
        && actual != expected_kind
    {
        return Err(RelaunchError::ProviderMismatch {
            expected: provider,
            actual: actual.to_owned(),
        });
    }
    Ok(())
}
