// Some TUI bundles ship both the current runtime and optional fallbacks.
// The loader opens even a conditionally disabled package to evaluate its
// metadata. An obsolete project link in the parent profile can then block
// startup. Materialize only the bundle's own exclusion for this launch. Do
// not override a custom entry, a legacy-only engine, or the user's files.
pub(crate) fn terminal_compatibility(dump: &str) -> String {
    let Some(home) = std::env::var_os("DSH_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".dsh")))
    else {
        return String::new();
    };
    if !cfg!(target_os = "macos") || !home.is_absolute() {
        return String::new();
    }
    let root = home.join("profiles");
    if !dump.contains(&format!(
        "patched by {}",
        root.join("dsh-tui/cordis.patch.yml").display()
    )) {
        return String::new();
    }
    for_profile(dump, &root)
}

fn for_profile(dump: &str, root: &std::path::Path) -> String {
    let linked = |name: &str| {
        root.join("node_modules/@deepseek-ai")
            .join(name)
            .is_symlink()
    };
    let rows: Vec<_> = dump.lines().map(str::trim_end).collect();
    let entry = |id: &str, package: &str| {
        let key = format!("- id: {id}");
        let mut matches = rows.iter().enumerate().filter(|(_, line)| **line == key);
        let (start, _) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let rest = &rows[start + 1..];
        let end = rest
            .iter()
            .position(|s| s.starts_with("- "))
            .unwrap_or(rest.len());
        let fields = &rest[..end];
        (fields.first()? == &format!("  name: '@deepseek-ai/{package}'")).then_some(fields)
    };
    let mut patch = String::new();
    let Some(runtime) = entry("ptc-runtime", "dsh-ptc-runtime-node") else {
        return patch;
    };
    if runtime.iter().any(|s| s.starts_with("  disabled:")) {
        return patch;
    }
    for (id, old, current) in [
        (
            "dsh-tui-code-runtime",
            "dsh-code-runtime-worker-thread",
            "dsh-ptc-runtime-node",
        ),
        (
            "dsh-tui-agent-presets",
            "dsh-agent-presets",
            "dsh-agent-preset-registry",
        ),
    ] {
        if !linked(old) {
            continue;
        }
        let Some(fields) = entry(id, old) else {
            continue;
        };
        if id == "dsh-tui-agent-presets"
            && !entry("dsh-tui-agent-preset-registry", current).is_some_and(|r| r.iter()
                .any(|s| s.contains("require.resolve('@deepseek-ai/dsh-agent-preset-registry/package.json') } catch { return true }")))
        { continue; }
        let condition = format!(
            "try {{ require.resolve('@deepseek-ai/{current}/package.json'); return true }} catch {{}}"
        );
        if fields.get(1) == Some(&"  disabled: !!js |-")
            && fields
                .iter()
                .skip(2)
                .take_while(|s| s.starts_with("    "))
                .any(|s| s.trim() == condition)
        {
            patch.push_str(&format!("- id: {id}\n  disabled: true\n"));
        }
    }
    // The built-in preset is an include, not part of the top-level dump.
    // Use the same file and metadata. Target only the named fallback inside
    // its group. Replacing the group would also remove the delegation tools.
    if linked("dsh-workflow-worker-thread")
        && !dump.contains("dsh-agent-preset'")
        && !dump.contains("preset-patch")
        && entry("workflow-ptc", "dsh-workflow-ptc")
            .is_some_and(|rows| !rows.iter().any(|line| line.starts_with("  disabled:")))
        && patch.contains("- id: dsh-tui-agent-presets")
    {
        let dir = root.join("dsh-tui/node_modules/@deepseek-harness-tui/dsh-tui/presets/liangshen");
        if let Some(overlay) = preset_overlay(&dir) {
            patch.push_str(&overlay);
        }
    }
    patch
}

fn preset_overlay(dir: &std::path::Path) -> Option<String> {
    let path = dir.join("agent.cordis.yml");
    let config = std::fs::read_to_string(&path).ok()?;
    let (_, group) = config.split_once("    - id: workflow-worker-thread\n      name: '@deepseek-ai/dsh-workflow-worker-thread'\n      disabled: !!js")?;
    if !group.split_once("    - id: workflow-ptc")?.0.contains("try { require.resolve('@deepseek-ai/dsh-workflow-ptc/package.json'); return true } catch { return false }") {
        return None;
    }
    let metadata = preset_metadata(&std::fs::read_to_string(dir.join("preset.yml")).ok()?)?;
    let file = serde_json::json!(path.to_str()?);
    Some(format!(
        r#"- insert:
    - id: preset-liangshen
      name: '@deepseek-ai/dsh-agent-preset'
      config:
        id: liangshen
{metadata}        plugins:
          - id: liangshen-plugins
            name: '@deepseek-ai/cordis-plugin-include'
            config:
              path: {file}
              patches:
                - id: workflow-worker-thread
                  name: '@deepseek-ai/dsh-workflow-worker-thread'
                  disabled: true
"#
    ))
}

// Only copy the three scalar display fields. In particular the metadata
// must not introduce YAML tags, references or a second patch.
fn preset_metadata(source: &str) -> Option<String> {
    let mut values = std::collections::BTreeMap::new();
    for line in source.lines() {
        let (key, value) = line.split_once(": ")?;
        let encoded = match key {
            "name" | "description"
                if !value.trim().is_empty()
                    && value.len() <= 4096
                    && value.trim() == value
                    && !value.starts_with(['!', '&', '*', '|', '>', '[', '{', '\'', '"'])
                    && !value.chars().any(char::is_control) =>
            {
                serde_json::to_string(value).ok()?
            }
            "order" => value.parse::<i32>().ok()?.to_string(),
            _ => return None,
        };
        if values.insert(key, encoded).is_some() {
            return None;
        }
    }
    if values.len() != 3 {
        return None;
    }
    Some(
        values
            .into_iter()
            .map(|(k, v)| format!("        {k}: {v}\n"))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preset_metadata_is_display_only() {
        let sample = "name: 示例\ndescription: A # test\norder: 5\n";
        assert!(
            preset_metadata(sample)
                .unwrap()
                .contains("description: \"A # test\"")
        );
        for changed in ["name: Duplicate", "plugins: extra", "  other: extra"] {
            assert!(preset_metadata(&format!("{sample}{changed}")).is_none());
        }
        for changed in ["order: !!js 1", "order: *alias", "order: 3.4"] {
            assert!(preset_metadata(&sample.replace("order: 5", changed)).is_none());
        }
        assert!(preset_metadata(&sample.replace("示例", "!!js test")).is_none());
    }
}
