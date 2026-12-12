//! One command selection policy for diagnostics, model discovery and execution.
use crate::{provider_launch::search_command, pty::get_var};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

type Environment = BTreeMap<OsString, OsString>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentCli {
    Codex,
    Claude,
    Dsh,
    Agy,
}

impl AgentCli {
    pub fn names(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Codex => ("codex", "CODEX_BIN", "MATOU_CODEX_COMMAND"),
            Self::Claude => ("claude", "CLAUDE_BIN", "MATOU_CLAUDE_COMMAND"),
            Self::Dsh => ("dsh", "DSH_BIN", "MATOU_DSH_COMMAND"),
            Self::Agy => ("agy", "AGY_BIN", "MATOU_ANTIGRAVITY_COMMAND"),
        }
    }

    pub fn command(self, env: &Environment) -> PathBuf {
        let (name, bin, override_key) = self.names();
        let var = |key| get_var(env, key).filter(|s| !s.is_empty());
        if let Some(explicit) = var(bin).or_else(|| var(override_key)) {
            return explicit.into();
        }
        let home = if cfg!(windows) {
            var("USERPROFILE").or_else(|| var("HOME"))
        } else {
            var("HOME")
        }
        .map(Path::new)
        .filter(|p| p.is_absolute());
        let usable = |path: PathBuf| {
            if !path.is_absolute() {
                return None;
            }
            search_command(&path, Path::new(""), env)
                .ok()
                .filter(|p| p.is_file())
        };
        // Follow the updater's active selection, including rollbacks. Never scan
        // staged releases. Pin this invocation to the resolved release directory.
        if self == Self::Codex
            && let Some(root) = var("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| home.map(|h| h.join(".codex")))
            && root.is_absolute()
            && let Ok(active) = fs::canonicalize(root.join("packages/app-server-daemon/current"))
            && let Some(path) = usable(active.join("bin/codex"))
        {
            return path;
        }
        if let Some(home) = home
            && let Some(path) = usable(home.join(".local/bin").join(name))
        {
            return path;
        }
        #[cfg(windows)]
        if self == Self::Agy
            && let Some(root) = var("LOCALAPPDATA")
            && let Some(path) = usable(Path::new(root).join("agy/bin/agy"))
        {
            return path;
        }
        PathBuf::from(name)
    }
}

// No subprocess or version check on the UI thread. Also detects in-place replacements.
pub fn executable_id(path: &Path) -> Option<String> {
    let path = fs::canonicalize(path).ok()?;
    let meta = fs::metadata(&path).ok()?;
    let time = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(format!("{}:{}:{time}", path.display(), meta.len()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn explicit_commands_win_and_missing_local_binaries_fall_back() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let local = home.join(".local/bin");
        fs::create_dir_all(&local).unwrap();
        for cli in [
            AgentCli::Codex,
            AgentCli::Claude,
            AgentCli::Dsh,
            AgentCli::Agy,
        ] {
            let (name, bin, key) = cli.names();
            let mut env = Environment::from([("HOME".into(), home.into())]);
            let exe = local.join(name);
            fs::write(&exe, "#!/bin/sh\n").unwrap();
            assert_eq!(cli.command(&env), Path::new(name));
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(cli.command(&env), exe);
            env.insert(key.into(), "/custom/command".into());
            assert_eq!(cli.command(&env), Path::new("/custom/command"));
            env.insert(bin.into(), "/custom/bin".into());
            assert_eq!(cli.command(&env), Path::new("/custom/bin"));
        }
    }

    #[test]
    fn active_release_follows_upgrade_and_rollback_without_scanning_staged_versions() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let env = Environment::from([("CODEX_HOME".into(), root.clone().into())]);
        let package = root.join("packages/app-server-daemon");
        let current = package.join("current");
        for release in ["old", "new", "staged"] {
            let bin = package.join(release).join("bin");
            fs::create_dir_all(&bin).unwrap();
            symlink("/bin/sh", bin.join("codex")).unwrap();
        }
        for release in ["old", "new", "old"] {
            symlink(release, &current).unwrap();
            assert_eq!(
                AgentCli::Codex.command(&env),
                package.join(release).join("bin/codex")
            );
            fs::remove_file(&current).unwrap();
        }
        symlink("missing", current).unwrap();
        assert_eq!(AgentCli::Codex.command(&env), Path::new("codex"));
    }
}
