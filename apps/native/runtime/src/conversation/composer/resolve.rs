//! Pure routing for explicit submits. No provider I/O or draft mutation.
use super::catalog;
use crate::conversation::ProviderId;
use std::ops::Range;

pub(crate) struct SubmitContext<'a> {
    /// Final draft, including any cross-card append.
    pub text: &'a str,
    pub provider: ProviderId,
    pub composing: bool,
    pub cross_card: bool,
    pub has_materials: bool,
    pub selection: Selection,
    pub slash_intent: SlashIntent,
}

/// Trusted runtime evidence for this exact final draft, including its tails.
/// Never infer Clear from a second slash or a missing catalog match.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SlashIntent {
    Unverified,
    /// The original draft carried command intent that append would disguise,
    /// or a path and a command could both explain the same spelling.
    Conflict,
    /// No conflicting original intent or catalog/path collision.
    Clear,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Selection {
    None,
    /// The caller revalidated the exact selection against the current scope,
    /// catalog, source and draft. Never set this from a client flag.
    Checked,
    Stale,
}

/// Semantics proven for this candidate on this connection. A provider name
/// alone never grants support for a tail.
#[derive(Clone, Copy)]
pub(crate) enum Action {
    Panel,
    Compact,
    CompactWithSummary,
    CompactThenTask,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Decision<'a> {
    Present,
    /// Preview only. The range excludes the separator and task text.
    Confirm {
        task: &'a str,
        command: Range<usize>,
    },
    /// Proposed UTF-8 byte consumption, conditional on a matching receipt.
    Execute(Route<'a>, Range<usize>),
    Reject(Reason),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Route<'a> {
    Text,
    Compact { summary: Option<&'a str> },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    TooLarge,
    Empty,
    Composing,
    CrossCardConflict,
    StaleSelection,
    UncheckedMaterials,
    UnknownCommand,
    AmbiguousIntent,
    InvalidArguments,
}

// A closing fence uses the same marker, at least the opening width and
// no trailing content. Only line-start fences with 0..3 spaces qualify.
fn fence(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let marker = match trimmed.as_bytes().first()? {
        b'`' => '`',
        b'~' => '~',
        _ => return None,
    };
    let suffix = trimmed.trim_start_matches(marker);
    let width = trimmed.len() - suffix.len();
    (width >= 3).then(|| (&trimmed[..width], suffix))
}

/// Shell variables and path expansions are ordinary text.
pub fn skill_word(word: &str) -> bool {
    let Some(name) = word.strip_prefix('$') else {
        return false;
    };
    !name.contains(['/', '\\'])
        && !matches!(name, "PATH" | "HOME" | "PWD" | "SHELL" | "USER" | "TMPDIR")
        && !name.starts_with(['{', '('])
}

fn command_shaped(word: &str) -> bool {
    word.strip_prefix('/')
        .is_some_and(|name| !name.contains('/'))
}

const COMMENT_END: &str = "*/";

fn has_closing_fence<'a>(mut remaining: impl Iterator<Item = &'a str>, marker: &str) -> bool {
    remaining.any(|line| {
        fence(line).is_some_and(|(mark, suffix)| {
            mark.starts_with(marker) && suffix.trim_matches([' ', '\t']).is_empty()
        })
    })
}

/// Only leading comments consume a closing delimiter. Inside a path
/// the same bytes belong to the word, when checking a submission.
fn code_lines(text: &str) -> impl Iterator<Item = Result<&str, Reason>> {
    let mut lines = text.split(['\r', '\n']);
    let mut open: Option<&str> = None;
    std::iter::from_fn(move || {
        let mut in_comment = false;
        'lines: while let Some(line) = lines.next() {
            if let Some(marker) = open {
                // A comment inside a fence cannot extend past its closing line.
                if fence(line).is_some_and(|(mark, suffix)| {
                    mark.starts_with(marker) && suffix.trim_matches([' ', '\t']).is_empty()
                }) {
                    open = None;
                    in_comment = false;
                    continue;
                }
                continue;
            } else if !in_comment
                && let Some((mark, info)) = fence(line)
                && !(mark.starts_with('`') && info.contains('`'))
                && has_closing_fence(lines.clone(), mark)
            {
                open = Some(mark);
                continue;
            }

            let mut code = line.trim_start();
            loop {
                let body = if in_comment {
                    code
                } else if let Some(body) = code.strip_prefix("/*") {
                    body
                } else {
                    return Some(Ok(code));
                };
                let Some((_, rest)) = body.split_once(COMMENT_END) else {
                    in_comment = true;
                    continue 'lines;
                };
                in_comment = false;
                code = rest.trim_start();
            }
        }
        (open.take().is_some() || in_comment).then_some(Err(Reason::AmbiguousIntent))
    })
}

struct Scan<'a> {
    key: Option<&'a str>,
    slash_at_line_start: bool,
}

/// Return the exact lookup key, including its native prefix. No alias expansion.
/// A non-command shape still needs runtime disambiguation in decide.
pub(crate) fn recognize(provider: ProviderId, text: &str) -> Result<Option<&str>, Reason> {
    scan(provider, text, |_| {}).map(|result| result.key)
}

fn scan(
    provider: ProviderId,
    text: &str,
    mut inspect_slash: impl FnMut(&str),
) -> Result<Scan<'_>, Reason> {
    if text.len() > 64 * 1024 {
        return Err(Reason::TooLarge);
    }
    let first = text.split_whitespace().next().ok_or(Reason::Empty)?;
    let command = !first.starts_with("/*") && command_shaped(first);
    let skill = provider == ProviderId::Codex && skill_word(first);
    let mut slash_at_line_start = false;
    for line in code_lines(text) {
        let code = line?;
        let mut inline = false;
        let balanced = code.matches('`').count() % 2 == 0;
        for (index, word) in code.split_whitespace().enumerate() {
            let in_code = inline;
            if balanced && word.matches('`').count() % 2 == 1 { inline = !inline; }
            // A word after a skipped comment or fence cannot be the draft key.
            let at_start = word.as_ptr() == first.as_ptr();
            if !in_code && (word.starts_with('@')
                || (!at_start && provider == ProviderId::Codex && skill_word(word)))
            {
                return Err(Reason::AmbiguousIntent);
            }
            if (index == 0 || command) && word.starts_with('/') {
                inspect_slash(word);
                slash_at_line_start |= index == 0;
            }
            // A standalone division sign has no command name.
            if !at_start && (command || index == 0) && word != "/" && command_shaped(word) {
                return Err(Reason::InvalidArguments);
            }
        }
    }
    Ok(Scan {
        key: (command || skill).then_some(first),
        slash_at_line_start,
    })
}

/// Resolve only against the current card's runtime catalog. Legacy callers
/// have neither a catalog nor a selection. Append offsets are sorted UTF-8
/// boundaries in this exact draft, never supplied by the client.
pub(crate) fn resolve<'a>(
    mut input: SubmitContext<'a>,
    catalog: Option<&catalog::Catalog>,
    picked: Option<&catalog::Selection>,
    append_offsets: &[usize],
    restored_slashes: &[usize],
) -> Decision<'a> {
    let mut conflict = input.slash_intent == SlashIntent::Conflict;
    let token = scan(input.provider, input.text, |word| {
        // A second slash alone does not prove this is a path. In particular
        // "/alias" + "/other" has lost the original line-start token.
        let Some((head, tail)) = word[1..].split_once('/') else {
            return;
        };
        if head.is_empty() {
            return; // // comments and UNC paths
        }
        let prefix = &word[..head.len() + 1];
        let start = word.as_ptr() as usize - input.text.as_ptr() as usize;
        let next = append_offsets.partition_point(|&offset| offset <= start);
        let split = append_offsets.get(next).is_some_and(|&offset| {
            offset <= start + prefix.len() + 1
        });
        conflict |= restored_slashes.binary_search(&start).is_ok() || split
            || tail.trim_matches('/').is_empty()
            || matches!(prefix, "/compact" | "/permission" | "/permissions" | "/model"
                | "/plan" | "/goal" | "/review")
            || (input.provider == ProviderId::Codex && prefix == "/stop")
            || catalog.is_some_and(|c| c.mentions(prefix) || c.mentions(word));
    }).ok().and_then(|scan| scan.key);
    input.slash_intent = if conflict { SlashIntent::Conflict } else { SlashIntent::Clear };

    let typed = match (catalog, token, picked) {
        (Some(c), Some(key), None) => c.select_typed(key).ok(),
        _ => None,
    };
    let entry = catalog.zip(picked.or(typed.as_ref()))
        .and_then(|(c, selected)| c.resolve(selected).ok());
    let checked = entry.zip(token).and_then(|(entry, key)| {
        if entry.native_name != key && !entry.aliases.iter().any(|alias| alias == key) {
            return None;
        }
        // Only explicit semantics grant a route. A spelling or provider
        // alone says nothing about whether a compact tail is supported.
        let action = match entry.semantic.as_str() {
            "panel" => Action::Panel,
            "compact" => Action::Compact,
            "compact_with_summary" => Action::CompactWithSummary,
            "compact_then_task" => Action::CompactThenTask,
            _ => return None,
        };
        Some((key, action))
    });
    input.selection = match (picked, input.selection) {
        (_, Selection::Stale) | (None, Selection::Checked) => Selection::Stale,
        (Some(_), _) => Selection::Checked,
        _ => Selection::None,
    };
    decide(&input, checked)
}

/// Called only on explicit submit, never on selection, paste or restore.
/// The caller supplies the exact matched spelling and its checked semantics.
/// A missing match must never fall through to a provider's text/query route.
pub(crate) fn decide<'a>(
    input: &SubmitContext<'a>,
    checked: Option<(&str, Action)>,
) -> Decision<'a> {
    use Decision::Reject;
    if input.composing {
        return Reject(Reason::Composing);
    }
    if input.cross_card
        && (input.has_materials || input.selection != Selection::None || checked.is_some())
    {
        return Reject(Reason::CrossCardConflict);
    }
    if input.selection == Selection::Stale
        || (input.selection == Selection::Checked && checked.is_none())
    {
        return Reject(Reason::StaleSelection);
    }
    if input.has_materials {
        return Reject(Reason::UncheckedMaterials);
    }

    let text = input.text;
    let recognized = match scan(input.provider, text, |_| {}) {
        Err(reason) => return Reject(reason),
        Ok(result) => result,
    };
    if input.slash_intent == SlashIntent::Conflict
        || (input.slash_intent == SlashIntent::Unverified && recognized.slash_at_line_start)
    {
        return Reject(Reason::AmbiguousIntent);
    }
    let token = match recognized.key {
        None if checked.is_none() => return Decision::Execute(Route::Text, 0..text.len()),
        None => return Reject(Reason::AmbiguousIntent),
        Some(token) => token,
    };
    if input.cross_card {
        return Reject(Reason::CrossCardConflict);
    }
    let Some((key, action)) = checked else {
        return Reject(Reason::UnknownCommand);
    };
    if key != token || !token.starts_with('/') || token == "/" {
        return Reject(Reason::AmbiguousIntent);
    }

    let end = text.len() - text.trim_start().len() + token.len();
    let rest = &text[end..];
    let tail = rest.trim_start();
    let compact = |summary| Decision::Execute(Route::Compact { summary }, 0..text.len());
    if tail.is_empty() {
        return match action {
            Action::Panel => Decision::Present,
            _ => compact(None),
        };
    }
    if rest.contains(['\r', '\n']) {
        return Reject(Reason::InvalidArguments);
    }
    match (input.provider, action) {
        (ProviderId::Claude, Action::CompactWithSummary) => compact(Some(tail)),
        (ProviderId::Antigravity, Action::CompactThenTask) => Decision::Confirm {
            task: tail,
            command: 0..end,
        },
        _ => Reject(Reason::InvalidArguments),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::ProviderId::*;

    fn desktop(text: &str) -> SubmitContext<'_> {
        SubmitContext {
            text,
            provider: Dsh,
            composing: false,
            cross_card: false,
            has_materials: false,
            selection: Selection::None,
            slash_intent: SlashIntent::Clear,
        }
    }

    #[test]
    fn runtime_revalidates_typed_and_selected_entries() {
        use catalog::{Catalog, CatalogUpdate, Entry, Scope, Status};
        let scope = Scope { provider: Dsh, scope_id: 1 };
        let mut catalog = Catalog::new(scope);
        for status in [Status::Loading, Status::Ready] {
            assert!(catalog.apply(CatalogUpdate {
                scope,
                source: "native".into(),
                request_seq: 1,
                status,
                entries: if status == Status::Ready {
                    vec![Entry {
                        action_id: "compact".into(),
                        semantic: "compact".into(),
                        native_name: "/compact".into(),
                        aliases: vec!["/alias".into()],
                        identity: None,
                        version: "1".into(),
                    }]
                } else {
                    vec![]
                },
            }));
        }
        let picked = catalog.select_typed("/alias").unwrap();
        for selection in [None, Some(&picked)] {
            assert_eq!(
                resolve(desktop("/alias"), Some(&catalog), selection, &[], &[]),
                Decision::Execute(Route::Compact { summary: None }, 0..6)
            );
        }
        for text in ["/alias/other", "正文\n/alias/other"] {
            assert_eq!(
                resolve(desktop(text), Some(&catalog), None, &[], &[]),
                Decision::Reject(Reason::AmbiguousIntent)
            );
        }
        catalog.replace_scope(Scope { scope_id: 2, ..scope });
        assert_eq!(
            resolve(desktop("/alias"), Some(&catalog), Some(&picked), &[], &[]),
            Decision::Reject(Reason::StaleSelection)
        );
    }

    #[test]
    fn typed_and_picked_share_route() {
        for (token, action, expected) in [
            ("/model", Action::Panel, Decision::Present),
            ("/permission", Action::Panel, Decision::Present),
            (
                "/compact",
                Action::Compact,
                Decision::Execute(Route::Compact { summary: None }, 0..8),
            ),
        ] {
            let mut input = desktop(token);
            let checked = Some((token, action));
            assert_eq!(decide(&input, checked), expected);
            input.selection = Selection::Checked;
            assert_eq!(decide(&input, checked), expected);
        }
    }

    #[test]
    fn compact_tail_requires_proven_semantics() {
        let text = "  /compact  保留登录结论  ";
        let mut input = desktop(text);
        for selection in [Selection::None, Selection::Checked] {
            input.selection = selection;
            for provider in [Dsh, Codex, Claude, Antigravity] {
                input.provider = provider;
                assert_eq!(
                    decide(&input, Some(("/compact", Action::Compact))),
                    Decision::Reject(Reason::InvalidArguments)
                );
                let action = match provider {
                    Claude => Action::CompactWithSummary,
                    Antigravity => Action::CompactThenTask,
                    _ => continue,
                };
                let expected = if provider == Claude {
                    Decision::Execute(
                        Route::Compact {
                            summary: Some("保留登录结论  "),
                        },
                        0..text.len(),
                    )
                } else {
                    Decision::Confirm {
                        task: "保留登录结论  ",
                        command: 0..10,
                    }
                };
                assert_eq!(decide(&input, Some(("/compact", action))), expected);
            }
        }
    }

    #[test]
    fn cross_append_cannot_execute_control() {
        let joined = ["/com", "pact"].concat();
        let mut input = desktop(&joined);
        input.cross_card = true;
        assert_eq!(
            decide(&input, None),
            Decision::Reject(Reason::CrossCardConflict)
        );
        assert_eq!(
            decide(&input, Some(("/compact", Action::Compact))),
            Decision::Reject(Reason::CrossCardConflict)
        );
        input.text = "";
        input.has_materials = true;
        assert_eq!(
            decide(&input, None),
            Decision::Reject(Reason::CrossCardConflict)
        );
        input.text = "hello";
        input.has_materials = false;
        input.selection = Selection::Checked;
        assert_eq!(
            decide(&input, None),
            Decision::Reject(Reason::CrossCardConflict)
        );
    }

    #[test]
    fn composing_never_dispatches() {
        for text in ["输入中", "/compact"] {
            let mut input = desktop(text);
            input.composing = true;
            assert_eq!(decide(&input, None), Decision::Reject(Reason::Composing));
            assert_eq!(
                decide(&input, Some(("/compact", Action::Compact))),
                Decision::Reject(Reason::Composing)
            );
        }
    }

    #[test]
    fn stale_or_missing_match_never_falls_back() {
        let mut input = desktop("/compact");
        input.selection = Selection::Stale;
        assert_eq!(
            decide(&input, Some(("/compact", Action::Compact))),
            Decision::Reject(Reason::StaleSelection)
        );
        input.selection = Selection::Checked;
        assert_eq!(
            decide(&input, None),
            Decision::Reject(Reason::StaleSelection)
        );
        for text in ["/", "/comp", "/tmp", "/goal status", "/plan on", "/unknown"] {
            assert!(matches!(decide(&desktop(text), None), Decision::Reject(_)));
            assert!(matches!(
                decide(&desktop(text), Some(("/compact", Action::Compact))),
                Decision::Reject(_)
            ));
        }
    }

    #[test]
    fn ordinary_text_survives_both_sources() {
        for text in ["$PATH", "echo $PATH", "$HOME/src", "`echo $review`"] {
            assert_eq!(recognize(ProviderId::Codex,text), Ok(None), "{text}");
        }
        for text in [
            "  继续  ",
            "a@b.test",
            "https://example.test",
            "/usr/bin/env python",
            "./src",
            r"C:\src",
            "$PATH",
            "方程 x / y",
            "```\n/compact\n```",
        ] {
            let mut input = desktop(text);
            for cross in [false, true] {
                input.cross_card = cross;
                assert_eq!(
                    decide(&input, None),
                    Decision::Execute(Route::Text, 0..text.len())
                );
            }
        }
    }

    #[test]
    fn unresolved_references_and_ambiguous_paths_require_review() {
        for text in ["@file", "看看 @agent"] {
            assert_eq!(
                decide(&desktop(text), None),
                Decision::Reject(Reason::AmbiguousIntent)
            );
        }
        for path in ["/tmp", "/var", "/project"] {
            let mut input = desktop(path);
            input.slash_intent = SlashIntent::Conflict;
            assert_eq!(
                decide(&input, Some((path, Action::Panel))),
                Decision::Reject(Reason::AmbiguousIntent)
            );
        }
        assert_eq!(
            decide(&desktop("  /压缩"), Some(("/压缩", Action::Compact))),
            Decision::Execute(Route::Compact { summary: None }, 0..9)
        );
    }

    #[test]
    fn exact_native_token_and_byte_limit() {
        for token in ["/review", "$review", "/插件:查阅"] {
            let text = format!("  {token}\tmore");
            assert_eq!(recognize(Codex, &text), Ok(Some(token)));
        }
        let mut text = "字".repeat(21845);
        text.push('x');
        assert_eq!(
            decide(&desktop(&text), None),
            Decision::Execute(Route::Text, 0..65536)
        );
        text.push('y');
        assert_eq!(
            decide(&desktop(&text), None),
            Decision::Reject(Reason::TooLarge)
        );
    }

    #[test]
    fn unsafe_arguments_and_unverified_materials_are_not_text() {
        for text in ["/compact extra", "/compact\n/model", "/compact /permission"] {
            assert_eq!(
                decide(&desktop(text), Some(("/compact", Action::Compact))),
                Decision::Reject(Reason::InvalidArguments)
            );
        }
        let mut input = desktop("/compact extra");
        for action in [Action::CompactWithSummary, Action::CompactThenTask] {
            assert!(matches!(
                decide(&input, Some(("/compact", action))),
                Decision::Reject(_)
            ));
        }
        input.provider = Claude;
        input.text = "/compact focus\n/permission";
        assert!(matches!(
            decide(&input, Some(("/compact", Action::CompactWithSummary))),
            Decision::Reject(_)
        ));
        input.text = " ";
        assert_eq!(decide(&input, None), Decision::Reject(Reason::Empty));
        input.has_materials = true;
        for text in ["", "hello"] {
            input.text = text;
            assert_eq!(
                decide(&input, None),
                Decision::Reject(Reason::UncheckedMaterials)
            );
        }
    }

    #[test]
    fn skills_cannot_be_promoted_to_control() {
        let mut input = desktop("$review");
        input.provider = Codex;
        for token in ["/review", "$review"] {
            assert!(matches!(
                decide(&input, Some((token, Action::Compact))),
                Decision::Reject(_)
            ));
        }
        input.text = "请 $review";
        input.cross_card = true;
        assert!(matches!(decide(&input, None), Decision::Reject(_)));
    }

    #[test]
    fn closed_fences_preserve_code_and_surrounding_prose() {
        for provider in [Claude, Codex, Antigravity, Dsh] {
            for text in [
                "```python\n@staticmethod\ndef f(): pass\n```",
                "```sh\necho $HOME\n```",
                "说明 a@b.test\r\n  ~~~py\r\n@staticmethod\r\n  ~~~~\r\n结束",
                "说明\n````\n```\n@file $review\n/unknown\n````\n正文\n```sh\necho $HOME\n```",
            ] {
                let mut input = desktop(text);
                input.provider = provider;
                for cross in [false, true] {
                    input.cross_card = cross;
                    assert_eq!(
                        decide(&input, None),
                        Decision::Execute(Route::Text, 0..text.len()),
                        "{provider:?} {text:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn fences_do_not_hide_outside_or_unclosed_markers() {
        for text in [
            "@file\n```\nx\n```",
            "```\nx\n```\n@file",
            "```\nx\n```\n$review",
            "a@b.test\n@file",
            "说明\n$review",
            "```py\n@file",
            "```\n$review\n~~~",
            "````\n@file\n```",
            "```\n@file\n``` trailing",
            "/unknown\n```\n@file\n```",
            "```\nx\n```\n/unknown",
            "```\nx\n```\n@file\n```\ny\n```",
        ] {
            let mut input = desktop(text);
            input.provider = Codex;
            for cross in [false, true] {
                input.cross_card = cross;
                assert!(
                    matches!(decide(&input, None), Decision::Reject(_)),
                    "{text:?}"
                );
            }
        }
    }

    #[test]
    fn command_tails_cannot_hide_references_or_another_command() {
        for (provider, action) in [
            (Claude, Action::CompactWithSummary),
            (Antigravity, Action::CompactThenTask),
        ] {
            for text in [
                "/compact 看看 @agent",
                "/compact @file",
                "/compact 看看 /permission",
            ] {
                let mut input = desktop(text);
                input.provider = provider;
                assert!(
                    matches!(
                        decide(&input, Some(("/compact", action))),
                        Decision::Reject(_)
                    ),
                    "{text}"
                );
            }
        }
    }

    #[test]
    fn summary_may_start_with_a_verified_absolute_path() {
        let mut input = desktop("/compact /usr/bin 出错");
        input.provider = Claude;
        assert_eq!(
            decide(&input, Some(("/compact", Action::CompactWithSummary))),
            Decision::Execute(
                Route::Compact {
                    summary: Some("/usr/bin 出错")
                },
                0..input.text.len()
            )
        );
    }

    #[test]
    fn conflicting_tail_path_is_not_a_summary() {
        let mut input = desktop("/compact /usr/bin 出错");
        input.provider = Claude;
        for evidence in [SlashIntent::Conflict, SlashIntent::Unverified] {
            input.slash_intent = evidence;
            assert_eq!(
                decide(&input, Some(("/compact", Action::CompactWithSummary))),
                Decision::Reject(Reason::AmbiguousIntent)
            );
        }
    }

    #[test]
    fn ambiguous_append_is_not_a_path() {
        for text in ["/compact/permission", "/unknown/", "/alias/other"] {
            let mut input = desktop(text);
            for cross in [false, true] {
                input.cross_card = cross;
                for evidence in [SlashIntent::Conflict, SlashIntent::Unverified] {
                    input.slash_intent = evidence;
                    assert!(matches!(decide(&input, None), Decision::Reject(_)));
                }
            }
        }
        let mut input = desktop("/usr/bin");
        input.cross_card = true;
        assert_eq!(decide(&input, None), Decision::Execute(Route::Text, 0..8));
        input.slash_intent = SlashIntent::Conflict;
        assert!(matches!(decide(&input, None), Decision::Reject(_)));
    }

    #[test]
    fn every_unfenced_line_requires_slash_evidence() {
        for text in [
            "说明\n/compact/permission",
            "说明\r  /compact/permission",
            "说明\r\n/unknown/",
            "~~~\nx\n~~~\n\t/alias/other",
            "/unknown/",
        ] {
            let mut input = desktop(text);
            input.slash_intent = SlashIntent::Unverified;
            for cross in [true, false] {
                input.cross_card = cross;
                assert!(
                    matches!(decide(&input, None), Decision::Reject(_)),
                    "{text:?}"
                );
            }
        }
    }

    #[test]
    fn mixed_line_endings_preserve_fence_boundaries_and_byte_ranges() {
        for (provider, marker) in [(Claude, "@file"), (Codex, "$review")] {
            for sep in ["\r", "\n", "\r\n"] {
                let text = format!("~~~sh\nx\n~~~{sep}{marker}{sep}~~~py\ny\n~~~");
                let mut input = desktop(&text);
                input.provider = provider;
                input.slash_intent = SlashIntent::Unverified;
                for cross in [false, true] {
                    input.cross_card = cross;
                    assert_eq!(
                        decide(&input, None),
                        Decision::Reject(Reason::AmbiguousIntent)
                    );
                }
            }
        }
        let text = "说明\r~~~py\r\n@file\n/compact/permission\r$review\r~~~\r\n尾";
        let mut input = desktop(text);
        input.provider = Codex;
        input.slash_intent = SlashIntent::Unverified;
        assert_eq!(
            decide(&input, None),
            Decision::Execute(Route::Text, 0..text.len())
        );
        input.text = "\r\n\r  /压缩  继续";
        input.provider = Antigravity;
        input.slash_intent = SlashIntent::Clear;
        assert_eq!(
            decide(&input, Some(("/压缩", Action::CompactThenTask))),
            Decision::Confirm {
                task: "继续",
                command: 0..12
            }
        );
    }

    #[test]
    fn verified_directory_with_trailing_slash_is_a_path() {
        for provider in [Claude, Codex, Dsh, Antigravity] {
            for text in ["/tmp/", "说明\r\n/project/"] {
                let mut input = desktop(text);
                input.provider = provider;
                for cross in [false, true] {
                    input.cross_card = cross;
                    assert_eq!(
                        decide(&input, None),
                        Decision::Execute(Route::Text, 0..text.len())
                    );
                }
            }
        }
        let mut input = desktop("/compact /tmp/ 出错");
        input.provider = Claude;
        assert_eq!(
            decide(&input, Some(("/compact", Action::CompactWithSummary))),
            Decision::Execute(
                Route::Compact {
                    summary: Some("/tmp/ 出错")
                },
                0..input.text.len()
            )
        );
    }

    #[test]
    fn unclosed_plain_prose_fence_sends_while_still_blocking_embedded_markers() {
        // Typing directly after a handoff draft's closing `~~~` breaks the closing
        // fence line, but ordinary prose with no commands/@/$ must still send cleanly.
        let handoff_continuation = "只执行下文。\n~~~text\n来源 · 合规审计\n~~~\n~~~text\n第 33 轮 · 用户\n已复核 `docs/02-EXECUTION-LOG.md`。\n~~~本轮唯一新要求：整理报告，证据 /screenshots/s3-13-ok.png。";
        for provider in [Claude, Codex, Antigravity, Dsh] {
            let mut input = desktop(handoff_continuation);
            input.provider = provider;
            assert_eq!(
                decide(&input, None),
                Decision::Execute(Route::Text, 0..handoff_continuation.len()),
                "{provider:?}"
            );
        }
        // Unclosed fences that actually contain @reference, $skill, or /command remain rejected.
        for bad in [
            "~~~text\n请看 @file\n~~~正文",
            "~~~text\n请跑 $review\n~~~正文",
            "~~~text\n/compact\n~~~正文",
        ] {
            let mut input = desktop(bad);
            input.provider = Codex;
            assert!(
                matches!(decide(&input, None), Decision::Reject(_)),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn division_in_a_summary_is_not_a_second_command() {
        let mut input = desktop("/compact 保留 x / y 的推导");
        input.provider = Claude;
        let checked = Some(("/compact", Action::CompactWithSummary));
        assert_eq!(
            decide(&input, checked),
            Decision::Execute(
                Route::Compact {
                    summary: Some("保留 x / y 的推导")
                },
                0..input.text.len()
            )
        );
        for text in [
            "/compact x / y /permission",
            "/compact /unknown",
            "/compact x\r/permission",
        ] {
            input.text = text;
            assert!(matches!(decide(&input, checked), Decision::Reject(_)));
        }
    }
}
