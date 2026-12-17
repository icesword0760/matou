//! Only Codex roots and exact paths announced by the running server may be selected.
use super::CodexLaunch;
use crate::conversation::skill_file;
pub(super) use crate::conversation::skill_file::{Lease, Version, same_path};
use std::path::{Path, PathBuf};

fn home(launch: &CodexLaunch, key: &str) -> Option<PathBuf> {
    let mut values = launch
        .env
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(key));
    let value = values
        .next()
        .map(|(_, v)| v.clone())
        .or_else(|| launch.inherit_env.then(|| std::env::var_os(key)).flatten())?;
    values.next().is_none().then(|| PathBuf::from(value))
}

// initialize comes from the current server. A resumed thread can carry the
// version of an older writer. Only the leading product token reports the server.
pub(super) fn supported_server(
    initialization: &serde_json::Value,
    writer: &serde_json::Value,
) -> bool {
    let Some((product, version)) = initialization["userAgent"]
        .as_str()
        .and_then(|ua| ua.split_ascii_whitespace().next())
        .and_then(|token| token.split_once('/'))
    else {
        return false;
    };
    if product.is_empty() || writer.as_str() != Some(version) {
        return false;
    }
    let mut parts = version.split('.');
    let mut numbers = [0_u32; 3];
    for number in &mut numbers {
        let Some(part) = parts
            .next()
            .and_then(|v| v.parse::<u32>().ok().filter(|n| n.to_string() == v))
        else {
            return false;
        };
        *number = part;
    }
    parts.next().is_none() && numbers >= [0, 169, 1]
}

pub(super) fn personal_root(launch: &CodexLaunch) -> Option<PathBuf> {
    home(launch, "CODEX_HOME").or_else(|| {
        home(launch, if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(|p| p.join(".codex"))
    })
}

pub(super) fn verify(
    personal: Option<&Path>,
    cwd: &Path,
    scope: &str,
    name: &str,
    path: &str,
) -> Option<Lease> {
    let root = match scope {
        "repo" => cwd.join(".agents"),
        "user" => personal?.to_owned(),
        _ => return None,
    };
    let expected = root.join("skills").join(name).join("SKILL.md");
    if !same_path(&expected, path) {
        return None;
    }
    skill_file::read(path, name)
}
