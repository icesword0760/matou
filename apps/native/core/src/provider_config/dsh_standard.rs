//! A Cordis preset owns its plugin list as a single value. Never serialize
//! the resolved document: sibling plugins can contain opaque YAML tags.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::path::Path;

const HEADER: &str = "- id: preset-standard\n";
const BASIC: &str =
    "          - id: compaction-basic\n            name: '@deepseek-ai/dsh-compaction-basic'\n";
const GROUP: &str = "      - id: compaction\n        name: cordis:group\n        group: true\n        isolate:\n          compaction: true\n          toolResultPruner: true\n        config:\n";
const UNSUPPORTED: &str = "DSH standard compaction owner or policy cannot be verified";

fn section(dump: &str) -> Result<&str> {
    ensure!(
        dump.matches(HEADER).count()==1
        && dump.lines().filter(|line| line.trim().strip_prefix("name: ")
            .is_some_and(|v|v.trim_matches(['\'','"'])=="@deepseek-ai/dsh-agent-preset")).count()==1
        && dump.matches("@deepseek-ai/dsh-compaction-basic").count()==2
        && dump.contains("- id: compaction-basic\n  name: '@deepseek-ai/dsh-compaction-basic'\n  disabled: true\n")
        && !dump.contains('\r'), UNSUPPORTED);
    let start = dump.find(HEADER).context(UNSUPPORTED)?;
    ensure!(start == 0 || dump[..start].ends_with('\n'), UNSUPPORTED);
    let tail = &dump[start..];
    let end = tail
        .find("\n- ")
        .into_iter()
        .chain(tail.find("\n# =="))
        .min()
        .map_or(tail.len(), |at| at + 1);
    let block = &tail[..end];
    ensure!(block.starts_with("- id: preset-standard\n  name: '@deepseek-ai/dsh-agent-preset'\n  config:\n    id: standard\n")
        && block.matches("    plugins:\n").count()==1
        && block.lines().filter(|l|l.starts_with("    ") && !l.starts_with("     ")).all(|l|matches!(l,"    id: standard"|"    order: 1"|"    plugins:")) && block.contains(&format!("{GROUP}{BASIC}"))
        && !block.contains("<<:") && block.ends_with('\n')
        && block.lines().skip(1).all(|l|l.is_empty() || l.starts_with("    ") || l=="  config:" || l=="  name: '@deepseek-ai/dsh-agent-preset'"), UNSUPPORTED);
    for id in [
        "persona",
        "compaction",
        "compaction-basic",
        "command-compact",
        "tool-result-pruner",
    ] {
        ensure!(
            block
                .lines()
                .filter(|l| l.trim() == format!("- id: {id}"))
                .count()
                == 1,
            UNSUPPORTED
        );
    }
    Ok(block)
}

/// Only returns the one declaration. Never include input text or parser
/// errors in diagnostics. The old top-level policy validator also checks
/// model-specific conflicts and budgets.
pub fn standard_summary(
    dump: &str,
    main: &str,
    model: &str,
    window: u64,
    provider: &str,
    summary: &str,
    capacity: u64,
) -> Result<String> {
    let block = section(dump).context("Unsupported DSH standard declaration")?;
    let (before, after) = block.split_once(BASIC).context(UNSUPPORTED)?;
    let stop = after
        .find("          - id: command-compact\n")
        .context(UNSUPPORTED)?;
    let config = &after[..stop];
    ensure!(
        config.is_empty()
            || (config.starts_with("            config:\n")
                && config
                    .lines()
                    .skip(1)
                    .all(|l| l.starts_with("              "))),
        UNSUPPORTED
    );
    let basic = format!("{BASIC}{config}")
        .lines()
        .map(|line| line.strip_prefix("          ").context(UNSUPPORTED))
        .collect::<Result<Vec<_>>>()?
        .join("\n");
    let policy =
        super::dsh_summary_config(&basic, main, model, window, provider, summary, capacity)?;
    let mut result = format!("{before}{BASIC}            config:\n");
    for key in ["summarizationProvider", "summarizationModel"] {
        let value = policy[key].as_str().context(UNSUPPORTED)?;
        ensure!(
            !value.is_empty()
                && value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-._/:".contains(&c))
                && serde_yaml_ng::from_str::<Value>(value).ok().as_ref() == Some(&policy[key]),
            UNSUPPORTED
        );
        result.push_str(&format!("              {key}: {value}\n"));
    }
    for line in config.split_inclusive('\n').skip(1) {
        if !line.starts_with("              summarizationProvider: ")
            && !line.starts_with("              summarizationModel: ")
        {
            result.push_str(line);
        }
    }
    result.push_str(&after[stop..]);
    Ok(result)
}

/// Only the Loader's exact, single source attribution immediately preceding
/// this declaration may change. Both probes use the same private patch path.
pub fn verify_standard_summary(before: &str, after: &str, block: &str, path: &Path) -> Result<()> {
    let original = section(before).context("Unsupported DSH baseline")?;
    ensure!(
        section(after).context("Unsupported DSH patched declaration")? == block
            && before.matches(original).count() == 1,
        UNSUPPORTED
    );
    let expected = before.replacen(original, block, 1);
    if expected == after {
        return Ok(());
    }
    let head = before.split_once(HEADER).context(UNSUPPORTED)?.0;
    let label = head.lines().last().context(UNSUPPORTED)?;
    let source = label.strip_prefix("# == ").context(UNSUPPORTED)?;
    ensure!(
        Path::new(source).is_absolute()
            && source.ends_with("/cordis.patch.yml")
            && !source.contains(", patched by ")
            && before.matches(label).count() == 1,
        UNSUPPORTED
    );
    let patch = path.to_str().context(UNSUPPORTED)?;
    ensure!(
        path.is_absolute()
            && !patch.contains(['\n', '\r'])
            && expected.replacen(
                &format!("{label}\n{HEADER}"),
                &format!("{label}, patched by {patch}\n{HEADER}"),
                1
            ) == after,
        UNSUPPORTED
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> String {
        format!(
            "- id: compaction-basic\n  name: '@deepseek-ai/dsh-compaction-basic'\n  disabled: true\n# == /fake/cordis.patch.yml\n{HEADER}  name: '@deepseek-ai/dsh-agent-preset'\n  config:\n    id: standard\n    plugins:\n      - id: persona\n        config: !!js opaque\n{GROUP}{BASIC}            config:\n              headroomTokens: 4096\n              retainRatio: 0.16\n              summarizationModel: old\n          - id: command-compact\n          - id: tool-result-pruner\n- id: other\n"
        )
    }

    fn build(dump: &str) -> Result<String> {
        standard_summary(dump, "a", "main", 64000, "b", "summary", 64000)
    }

    #[test]
    fn only_summary_and_one_exact_source_label_can_change() -> Result<()> {
        let before = base();
        let block = build(&before)?;
        assert!(block.contains("retainRatio: 0.16") && block.contains("headroomTokens: 4096"));
        assert_eq!(block.matches("summarizationModel:").count(), 1);
        let after = before
            .replace(section(&before)?, &block)
            .replace("patch.yml", "patch.yml, patched by /fake/run.yml");
        let verify =
            |text: &str| verify_standard_summary(&before, text, &block, Path::new("/fake/run.yml"));
        verify(&after)?;
        for value in [
            "opaque",
            "/fake/run.yml",
            "other",
            "0.16",
            "persona",
            "command-compact",
            "tool-result-pruner",
        ] {
            assert!(verify(&after.replace(value, "changed")).is_err());
        }
        Ok(())
    }

    #[test]
    fn ambiguous_disabled_and_dynamic_policies_stay_closed() {
        for bad in [
            base().replace("disabled: true", "disabled: false"),
            base().replace(BASIC, &format!("{BASIC}            disabled: true\n")),
            base().replace("0.16", "!!js opaque"),
            base().replace("headroomTokens: 4096", "headroomTokens: 64000"),
            base().replace(
                "retainRatio: 0.16",
                "modelPolicies: [{provider: a, model: main, summarizationModel: other}]",
            ),
            base() + "- id: other-preset\n  name: \"@deepseek-ai/dsh-agent-preset\"\n",
        ] {
            let error = build(&bad).unwrap_err();
            assert!(!format!("{error:#}").contains("opaque"));
        }
    }
}
