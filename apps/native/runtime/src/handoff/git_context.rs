use std::{path::Path, sync::LazyLock};

use regex::Regex;
use serde_json::Value;

use super::redact_secrets;

pub(crate) fn redact(text: &str, secrets: &[String]) -> String {
    let mut text = text.to_owned();
    for secret in secrets.iter().filter(|secret| !secret.is_empty()) {
        text = text.replace(secret, "[REDACTED]");
    }
    static CREDENTIALS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r#"(?ix)
        (\b(?:api[_-]?key|access[_-]?token|refresh[_-]?token|client[_-]?secret|password|passwd)
             ["']?\s*[:=]\s*)
             (?:"[^"\r\n]+"|'[^'\r\n]+'|[^\s,;'"<>`]+)
        | (\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+)
        | (-----BEGIN\x20(?:[A-Z]+\x20)?PRIVATE\x20KEY-----[\s\S]*?(?:-----END\x20(?:[A-Z]+\x20)?PRIVATE\x20KEY-----|\z))
        "#
    ).expect("credential redaction pattern")
    });
    CREDENTIALS
        .replace_all(&redact_secrets(&text), "${1}[REDACTED]")
        .into_owned()
}

pub(crate) fn display_path(cwd: &Path, path: &Path) -> String {
    let path = if path.is_absolute() {
        path.strip_prefix(cwd).unwrap_or(path)
    } else {
        path.strip_prefix(".").unwrap_or(path)
    };
    path.to_string_lossy().into_owned()
}

/// Only paths in input fields that a known write tool treats as targets.
pub(crate) fn write_targets(name: &str, input: &Value) -> Vec<String> {
    if !matches!(
        name.to_ascii_lowercase().as_str(),
        "edit"
            | "multiedit"
            | "write"
            | "notebookedit"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "apply_patch"
            | "write_file"
            | "edit_file"
    ) {
        return Vec::new();
    }

    let mut targets: Vec<_> = [
        "file_path",
        "filePath",
        "notebook_path",
        "notebookPath",
        "path",
        "TargetFile",
        "targetFile",
        "target_file",
        "AbsolutePath",
        "Path",
    ]
    .into_iter()
    .filter_map(|key| input[key].as_str())
    .map(str::to_owned)
    .collect();
    if name.eq_ignore_ascii_case("apply_patch") {
        if let Some(patch) = input
            .as_str()
            .or_else(|| input["patch"].as_str())
            .or_else(|| input["input"].as_str())
        {
            targets.extend(patch.lines().filter_map(|line| {
                [
                    "*** Add File: ",
                    "*** Update File: ",
                    "*** Delete File: ",
                    "*** Move to: ",
                ]
                .into_iter()
                .find_map(|prefix| line.strip_prefix(prefix).map(str::to_owned))
            }));
        }
    }
    targets
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn patch_targets_match_written_files_without_taking_context_lines() {
        let patch =
            "*** Update File: src/lib.rs\n+text\n*** Add File: new file.rs\n*** Move to: moved.rs";
        assert_eq!(
            write_targets("apply_patch", &json!({"patch": patch})),
            ["src/lib.rs", "new file.rs", "moved.rs"]
        );
        assert!(write_targets("Read", &json!({"file_path":"other.rs"})).is_empty());
        assert_eq!(
            write_targets("NotebookEdit", &json!({"notebook_path":"math.ipynb"})),
            ["math.ipynb"]
        );
    }
}
