use std::collections::HashSet;

use matou_native_core::sessions::InterfaceLocale;
use matou_native_runtime::conversation::AssistantMessagePhase;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ActionBarMeta {
    pub branch_unavailable: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct TurnFoldStats {
    pub duration_ms: Option<u64>,
    pub interrupted: bool,
    pub continued: bool,
}

const MIN_DURATION_MS: u64 = 1_000;
const MAX_DURATION_MS: u64 = 12 * 3600 * 1_000;

const MAX_SHORT_INTERIM_CHARS: usize = 320;
const MAX_THIN_REPLY_CHARS: usize = 260;
const MIN_SUBSTANTIVE_CHARS: usize = 120;
const MIN_SIGN_OFF_ANSWER_CHARS: usize = 180;
const TURN_FOLD_CLASSIFICATION_TEXT_MAX_CHARS: usize = 400;
const MAX_HOUSEKEEPING_TOOLS: usize = 4;
const MAX_WORK_AFTER_LONG_ANSWER: usize = 1;

/// Reduced sequence of one settled turn used to decide which intermediate
/// assistant replies remain visible outside the collapsed turn fold.
#[derive(Debug, Clone)]
pub(super) enum TurnFoldReplyEntry<'a> {
    Assistant {
        id: &'a str,
        text: &'a str,
        phase: Option<AssistantMessagePhase>,
        async_delivery: bool,
    },
    Steer,
    Wake,
    QuestionAnswer,
    InteractivePause,
    Reasoning,
    Work {
        tool_name: Option<&'a str>,
    },
}

pub(super) fn is_error_reply_text(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with("错误：") || trimmed.starts_with("Error:")
}

fn is_list_line(line: &str) -> bool {
    let rest = if let Some(rest) = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| line.strip_prefix("+ "))
    {
        rest
    } else {
        let digits = line.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return false;
        }
        let Some(rest) = line[digits..].strip_prefix(". ") else {
            return false;
        };
        rest
    };
    !rest.trim().is_empty()
}

fn is_heading_line(line: &str) -> bool {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    (1..=6).contains(&hashes)
        && line[hashes..].starts_with(char::is_whitespace)
        && !line[hashes..].trim().is_empty()
}

fn has_rich_structure(trimmed: &str) -> bool {
    for raw_line in trimmed.lines() {
        let line = raw_line.trim_start();
        if is_heading_line(line) || line.starts_with("```") {
            return true;
        }
        let right_trimmed = line.trim_end();
        if right_trimmed.starts_with('|')
            && right_trimmed.ends_with('|')
            && right_trimmed.len() >= 3
        {
            return true;
        }
    }
    false
}

fn list_item_count(trimmed: &str) -> usize {
    trimmed
        .lines()
        .filter(|raw| is_list_line(raw.trim_start()))
        .count()
}

const EN_ACTION_VERBS: &[&str] = &[
    "check",
    "read",
    "look",
    "inspect",
    "run",
    "search",
    "edit",
    "update",
    "fix",
    "test",
    "verify",
    "start",
    "open",
    "create",
    "write",
    "build",
    "investigate",
    "fetch",
    "pull",
    "push",
    "commit",
    "wait",
    "watch",
    "review",
    "compare",
    "trace",
    "find",
    "grep",
    "scan",
    "query",
    "continue",
    "proceed",
    "try",
    "clean",
    "kill",
    "stop",
];

const EN_PROGRESS_VERBS: &[&str] = &[
    "checking",
    "reading",
    "looking",
    "inspecting",
    "running",
    "searching",
    "editing",
    "updating",
    "fixing",
    "testing",
    "verifying",
    "starting",
    "opening",
    "creating",
    "writing",
    "building",
    "investigating",
    "fetching",
    "pulling",
    "pushing",
    "committing",
    "waiting",
    "watching",
    "reviewing",
    "comparing",
    "tracing",
    "finding",
    "grepping",
    "scanning",
    "querying",
    "continuing",
    "proceeding",
    "trying",
    "cleaning",
    "killing",
    "stopping",
];

fn strip_ascii_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() || !s.is_char_boundary(prefix.len()) {
        return None;
    }
    s[..prefix.len()]
        .eq_ignore_ascii_case(prefix)
        .then_some(&s[prefix.len()..])
}

fn starts_with_word<'a>(s: &'a str, word: &str) -> Option<&'a str> {
    let rest = strip_ascii_prefix(s, word)?;
    if rest.is_empty()
        || !rest
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        Some(rest)
    } else {
        None
    }
}

fn starts_with_any_word(s: &str, words: &[&str]) -> bool {
    words.iter().any(|w| starts_with_word(s, w).is_some())
}

fn is_english_answer_opener(s: &str) -> bool {
    let s = strip_ascii_prefix(s, "now ").unwrap_or(s);
    let Some(mut rest) = starts_with_word(s, "let me") else {
        return false;
    };
    rest = rest.trim_start();
    for opt in ["just ", "briefly "] {
        if let Some(next) = strip_ascii_prefix(rest, opt) {
            rest = next.trim_start();
            break;
        }
    }
    for opt in ["take a moment to ", "take a second to "] {
        if let Some(next) = strip_ascii_prefix(rest, opt) {
            rest = next.trim_start();
            break;
        }
    }
    if starts_with_any_word(
        rest,
        &[
            "know",
            "summarize",
            "summarise",
            "explain",
            "clarify",
            "recap",
            "answer",
            "restate",
            "reiterate",
        ],
    ) {
        return true;
    }
    if let Some(after_be) = strip_ascii_prefix(rest, "be ") {
        return starts_with_any_word(
            after_be.trim_start(),
            &["clear", "honest", "direct", "upfront", "explicit"],
        );
    }
    false
}

fn looks_like_english_interim_narration(trimmed: &str) -> bool {
    if is_english_answer_opener(trimmed) {
        return false;
    }
    let s = strip_ascii_prefix(trimmed, "now ").unwrap_or(trimmed);
    if starts_with_word(s, "let me").is_some() {
        return true;
    }
    for future_prefix in ["i'll ", "i’ll ", "i will ", "i am ", "i'm ", "i’m "] {
        if let Some(mut rest) = strip_ascii_prefix(s, future_prefix) {
            rest = strip_ascii_prefix(rest, "now ").unwrap_or(rest);
            rest = strip_ascii_prefix(rest, "going to ").unwrap_or(rest);
            if starts_with_any_word(rest, EN_ACTION_VERBS) {
                return true;
            }
        }
    }
    for prog_prefix in ["i'm ", "i’m ", "i am "] {
        if let Some(mut rest) = strip_ascii_prefix(s, prog_prefix) {
            for adv in ["now ", "still ", "currently "] {
                if let Some(next) = strip_ascii_prefix(rest, adv) {
                    rest = next;
                    break;
                }
            }
            if starts_with_any_word(rest, EN_PROGRESS_VERBS) {
                return true;
            }
        }
    }
    false
}

fn looks_like_chinese_interim_narration(trimmed: &str) -> bool {
    const ANSWER_OPENERS: &[&str] = &[
        "让我总结",
        "让我先总结",
        "让我解释",
        "让我说明",
        "我先说结论",
        "先说结论",
    ];
    if ANSWER_OPENERS.iter().any(|p| trimmed.starts_with(p)) {
        return false;
    }
    const PROGRESS_OPENERS: &[&str] = &[
        "让我先",
        "让我查",
        "让我看",
        "让我核对",
        "让我检查",
        "我先",
        "我会先",
        "我来先",
        "接下来我",
        "现在我先",
        "正在检查",
        "正在核对",
        "正在查看",
        "正在读取",
        "正在搜索",
        "正在运行",
    ];
    PROGRESS_OPENERS.iter().any(|p| trimmed.starts_with(p))
}

/// First-person transitional progress notes such as "Let me check..." or "我先检查...".
pub(super) fn looks_like_interim_narration(text: &str) -> bool {
    let trimmed = text.trim();
    looks_like_english_interim_narration(trimmed) || looks_like_chinese_interim_narration(trimmed)
}

fn is_short_interim_narration(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.chars().count() < MAX_SHORT_INTERIM_CHARS
        && !trimmed.contains("\n\n")
        && !trimmed.contains("\r\n\r\n")
        && !has_rich_structure(trimmed)
        && list_item_count(trimmed) == 0
        && looks_like_interim_narration(trimmed)
}

fn is_thin_reply(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.chars().count() <= MAX_THIN_REPLY_CHARS
        && !has_rich_structure(trimmed)
        && list_item_count(trimmed) < 2
}

/// Whether an untagged reply before a steer or wake is a substantive answer
/// rather than short transitional narration.
pub(super) fn is_substantive_reply(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || is_short_interim_narration(trimmed) {
        return false;
    }
    trimmed.chars().count() >= MIN_SUBSTANTIVE_CHARS
        || has_rich_structure(trimmed)
        || list_item_count(trimmed) >= 2
}

fn tool_leaf_name(name: &str) -> &str {
    name.rsplit([' ', '.', '_', ':', '/', '-'])
        .next()
        .unwrap_or(name)
}

fn is_question_tool(tool_name: Option<&str>) -> bool {
    let Some(raw) = tool_name else {
        return false;
    };
    let lower = raw.trim().to_ascii_lowercase();
    lower.ends_with("askuserquestion") || lower.ends_with("ask_question")
}

fn is_interactive_pause_tool(tool_name: Option<&str>) -> bool {
    let Some(raw) = tool_name else {
        return false;
    };
    let lower = raw.trim().to_ascii_lowercase();
    is_question_tool(Some(&lower)) || lower.ends_with("request_secret")
}

fn is_housekeeping_tool(tool_name: Option<&str>) -> bool {
    let Some(raw) = tool_name else {
        return false;
    };
    let lower = raw.trim().to_ascii_lowercase();
    matches!(
        tool_leaf_name(&lower),
        "taskstop"
    ) || lower.ends_with("watch_pull_request")
        || lower.ends_with("unwatch_pull_request")
        || lower.ends_with("link_pull_request")
        || lower.ends_with("link_pull_requests")
        || lower.ends_with("link_issue")
        || lower.ends_with("manage_task")
        || lower.ends_with("preview_close")
        || lower.ends_with("device_close")
}

fn is_async_assistant(entry: &TurnFoldReplyEntry<'_>) -> bool {
    matches!(
        entry,
        TurnFoldReplyEntry::Assistant {
            async_delivery: true,
            ..
        }
    )
}

struct MatchedReply<'a> {
    id: &'a str,
    text: &'a str,
    phase: Option<AssistantMessagePhase>,
}

fn reply_before<'a>(
    entries: &[TurnFoldReplyEntry<'a>],
    index: usize,
    mut skip: impl FnMut(&TurnFoldReplyEntry<'a>) -> bool,
) -> Option<MatchedReply<'a>> {
    for cursor in (0..index).rev() {
        let entry = &entries[cursor];
        if matches!(entry, TurnFoldReplyEntry::Reasoning) || skip(entry) {
            continue;
        }
        return match entry {
            TurnFoldReplyEntry::Assistant {
                id, text, phase, ..
            } => Some(MatchedReply {
                id,
                text,
                phase: *phase,
            }),
            _ => None,
        };
    }
    None
}

/// Index of the turn's terminal assistant reply, excluding async notifications.
pub(super) fn find_terminal_turn_fold_assistant_index(
    entries: &[TurnFoldReplyEntry<'_>],
) -> Option<usize> {
    entries.iter().rposition(|entry| {
        matches!(
            entry,
            TurnFoldReplyEntry::Assistant {
                async_delivery: false,
                ..
            }
        )
    })
}

/// Replies a collapsed settled turn keeps visible besides its terminal answer:
/// explicit `FinalAnswer` / `async` / error replies, the reply before an
/// answered question, the reply a user steer responded to, the substantive
/// answer before a background wakeup, and the long answer followed by a thin
/// closing sign-off.
pub(super) fn select_retained_turn_fold_assistant_ids(
    entries: &[TurnFoldReplyEntry<'_>],
    has_terminal: bool,
) -> HashSet<String> {
    let mut retained = HashSet::new();

    for (index, entry) in entries.iter().enumerate() {
        match entry {
            TurnFoldReplyEntry::Assistant {
                id,
                text,
                phase,
                async_delivery,
            } => {
                if *async_delivery
                    || *phase == Some(AssistantMessagePhase::FinalAnswer)
                    || is_error_reply_text(text)
                {
                    retained.insert((*id).to_owned());
                }
            }
            TurnFoldReplyEntry::QuestionAnswer => {
                let reply = reply_before(entries, index, |skipped| {
                    is_async_assistant(skipped)
                        || matches!(skipped, TurnFoldReplyEntry::Work { tool_name } if is_question_tool(*tool_name))
                });
                if let Some(reply) = reply
                    && reply.phase != Some(AssistantMessagePhase::Commentary)
                {
                    retained.insert(reply.id.to_owned());
                }
            }
            TurnFoldReplyEntry::Steer => {
                let mut crossed_pause = false;
                let reply = reply_before(entries, index, |skipped| {
                    if is_async_assistant(skipped) {
                        return true;
                    }
                    let pause = matches!(
                        skipped,
                        TurnFoldReplyEntry::InteractivePause | TurnFoldReplyEntry::QuestionAnswer
                    ) || matches!(
                        skipped,
                        TurnFoldReplyEntry::Work { tool_name } if is_interactive_pause_tool(*tool_name)
                    );
                    crossed_pause |= pause;
                    pause
                });
                if let Some(reply) = reply
                    && reply.phase != Some(AssistantMessagePhase::Commentary)
                    && (crossed_pause || is_substantive_reply(reply.text))
                {
                    retained.insert(reply.id.to_owned());
                }
            }
            TurnFoldReplyEntry::Wake => {
                let reply = reply_before(entries, index, is_async_assistant);
                if let Some(reply) = reply
                    && reply.phase != Some(AssistantMessagePhase::Commentary)
                    && is_substantive_reply(reply.text)
                {
                    retained.insert(reply.id.to_owned());
                }
            }
            _ => {}
        }
    }

    if !has_terminal {
        return retained;
    }
    let Some(terminal_index) = find_terminal_turn_fold_assistant_index(entries) else {
        return retained;
    };
    let TurnFoldReplyEntry::Assistant {
        text: terminal_raw, ..
    } = &entries[terminal_index]
    else {
        return retained;
    };
    let terminal_text = terminal_raw.trim();
    if !is_thin_reply(terminal_text) {
        return retained;
    }

    let mut housekeeping_tools = 0usize;
    let mut work_items = 0usize;
    let reply = reply_before(entries, terminal_index, |skipped| match skipped {
        TurnFoldReplyEntry::Wake => true,
        TurnFoldReplyEntry::Assistant {
            text,
            async_delivery,
            ..
        } => *async_delivery || text.trim().chars().count() < MIN_SIGN_OFF_ANSWER_CHARS,
        TurnFoldReplyEntry::Work { tool_name } if is_housekeeping_tool(*tool_name) => {
            housekeeping_tools += 1;
            housekeeping_tools <= MAX_HOUSEKEEPING_TOOLS
        }
        TurnFoldReplyEntry::Work { .. } => {
            work_items += 1;
            work_items <= MAX_WORK_AFTER_LONG_ANSWER
        }
        _ => false,
    });
    let Some(reply) = reply else {
        return retained;
    };
    if reply.phase.is_some() {
        return retained;
    }
    let reply_text = reply.text.trim();
    let reply_chars = reply_text.chars().count();
    let terminal_chars = terminal_text.chars().count();
    if work_items > 0 && reply_chars < TURN_FOLD_CLASSIFICATION_TEXT_MAX_CHARS {
        return retained;
    }
    if reply_chars * 2 >= terminal_chars * 3 && !is_short_interim_narration(reply_text) {
        retained.insert(reply.id.to_owned());
    }
    retained
}

pub(super) fn bounded_turn_duration(start_ms: Option<u64>, end_ms: Option<u64>) -> Option<u64> {
    let (start, end) = (start_ms?, end_ms?);
    let elapsed = end.checked_sub(start)?;
    (MIN_DURATION_MS..=MAX_DURATION_MS)
        .contains(&elapsed)
        .then_some(elapsed)
}

pub(super) fn sum_turn_span_durations(spans: &[(Option<u64>, Option<u64>)]) -> Option<u64> {
    if spans.is_empty() {
        return None;
    }
    let mut total = 0u64;
    for &(start, end) in spans {
        let (s, e) = (start?, end?);
        let elapsed = e.checked_sub(s)?;
        if elapsed > MAX_DURATION_MS {
            return None;
        }
        total = total.checked_add(elapsed)?;
    }
    (MIN_DURATION_MS..=MAX_DURATION_MS)
        .contains(&total)
        .then_some(total)
}

pub(super) fn format_compact_duration(ms: u64) -> Option<String> {
    if !(MIN_DURATION_MS..=MAX_DURATION_MS).contains(&ms) {
        return None;
    }
    let secs = (ms + 500) / 1_000;
    if secs < 60 {
        return Some(format!("{secs}s"));
    }
    if secs < 3600 {
        let m = secs / 60;
        let s = secs % 60;
        return Some(if s == 0 {
            format!("{m}m")
        } else {
            format!("{m}m {s}s")
        });
    }
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    Some(if m == 0 {
        format!("{h}h")
    } else {
        format!("{h}h {m}m")
    })
}

impl TurnFoldStats {
    pub(super) fn label(&self, locale: InterfaceLocale) -> String {
        let duration = self.duration_ms.and_then(format_compact_duration);
        if self.continued {
            match (locale, duration) {
                (InterfaceLocale::Chinese, Some(d)) => format!("继续工作了 {d}"),
                (InterfaceLocale::Chinese, None) => "继续工作".into(),
                (InterfaceLocale::English, Some(d)) => format!("Continued for {d}"),
                (InterfaceLocale::English, None) => "Continued".into(),
            }
        } else if self.interrupted {
            match (locale, duration) {
                (InterfaceLocale::Chinese, Some(d)) => format!("已停止（{d}）"),
                (InterfaceLocale::Chinese, None) => "已停止".into(),
                (InterfaceLocale::English, Some(d)) => format!("Stopped after {d}"),
                (InterfaceLocale::English, None) => "Stopped".into(),
            }
        } else {
            match (locale, duration) {
                (InterfaceLocale::Chinese, Some(d)) => format!("已工作 {d}"),
                (InterfaceLocale::Chinese, None) => "已工作".into(),
                (InterfaceLocale::English, Some(d)) => format!("Worked for {d}"),
                (InterfaceLocale::English, None) => "Worked".into(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AssistantMessagePhase::{Commentary, FinalAnswer};
    use InterfaceLocale::{Chinese, English};

    #[test]
    fn commentary_never_retains_while_collapsed_and_final_answer_always_retains() {
        let entries = vec![
            TurnFoldReplyEntry::Assistant {
                id: "c1",
                text: "我会用码头派活请反重力独立复核：\n\n1. 找反例\n2. 核实接口",
                phase: Some(Commentary),
                async_delivery: false,
            },
            TurnFoldReplyEntry::Work {
                tool_name: Some("commandExecution"),
            },
            TurnFoldReplyEntry::Wake,
            TurnFoldReplyEntry::Assistant {
                id: "c2",
                text: "反重力已完成源码和公开资料核对，正在整理结论。",
                phase: Some(Commentary),
                async_delivery: false,
            },
            TurnFoldReplyEntry::Work {
                tool_name: Some("commandExecution"),
            },
            TurnFoldReplyEntry::Assistant {
                id: "f1",
                text: "已经通过派活完成独立审查。",
                phase: Some(FinalAnswer),
                async_delivery: false,
            },
        ];
        let retained = select_retained_turn_fold_assistant_ids(&entries, true);
        assert!(!retained.contains("c1"));
        assert!(!retained.contains("c2"));
        assert!(retained.contains("f1"));
    }

    #[test]
    fn retains_pre_question_pre_wake_substantive_and_long_answer_before_thin_sign_off() {
        // 1. Pre-question untagged reply is retained, whereas commentary before question is not.
        let question_turn = vec![
            TurnFoldReplyEntry::Assistant {
                id: "q-explain",
                text: "有两个候选目录，请确认你要处理哪一个：",
                phase: None,
                async_delivery: false,
            },
            TurnFoldReplyEntry::Work {
                tool_name: Some("AskUserQuestion"),
            },
            TurnFoldReplyEntry::QuestionAnswer,
            TurnFoldReplyEntry::Work {
                tool_name: Some("Bash"),
            },
            TurnFoldReplyEntry::Assistant {
                id: "q-done",
                text: "已按你的选择处理完成。",
                phase: None,
                async_delivery: false,
            },
        ];
        let retained_q = select_retained_turn_fold_assistant_ids(&question_turn, true);
        assert!(retained_q.contains("q-explain"));

        // 2. Pre-wake substantive answer is retained, while short interim narration is folded.
        let wake_turn = vec![
            TurnFoldReplyEntry::Work {
                tool_name: Some("Bash"),
            },
            TurnFoldReplyEntry::Assistant {
                id: "wake-answer",
                text: "第一阶段答复：\n\n- 默认窗口 272K\n- 当前实际生效 872K",
                phase: None,
                async_delivery: false,
            },
            TurnFoldReplyEntry::Wake,
            TurnFoldReplyEntry::Assistant {
                id: "wake-note",
                text: "基线测试复现了既有失败，继续核对菜单实现。",
                phase: None,
                async_delivery: false,
            },
            TurnFoldReplyEntry::Work {
                tool_name: Some("Bash"),
            },
            TurnFoldReplyEntry::Assistant {
                id: "wake-close",
                text: "菜单这块做完了，代码和测试都过了验收。",
                phase: None,
                async_delivery: false,
            },
        ];
        let retained_w = select_retained_turn_fold_assistant_ids(&wake_turn, true);
        assert!(retained_w.contains("wake-answer"));
        assert!(!retained_w.contains("wake-note"));

        // 3. Long answer followed by 1 cleanup tool call and a thin sign-off stays visible.
        let long_body = "排查结论与完整修复说明。".repeat(36); // > 400 chars
        let sign_off_turn = vec![
            TurnFoldReplyEntry::Work {
                tool_name: Some("Read"),
            },
            TurnFoldReplyEntry::Assistant {
                id: "main-deliverable",
                text: &long_body,
                phase: None,
                async_delivery: false,
            },
            TurnFoldReplyEntry::Work {
                tool_name: Some("Bash"),
            },
            TurnFoldReplyEntry::Assistant {
                id: "thin-sign-off",
                text: "临时测试文件已顺手清理干净。",
                phase: None,
                async_delivery: false,
            },
        ];
        let retained_s = select_retained_turn_fold_assistant_ids(&sign_off_turn, true);
        assert!(retained_s.contains("main-deliverable"));
    }

    #[test]
    fn formats_clean_turn_fold_labels_in_both_locales() {
        let worked = TurnFoldStats {
            duration_ms: Some(322_000),
            interrupted: false,
            continued: false,
        };
        assert_eq!(worked.label(Chinese), "已工作 5m 22s");
        assert_eq!(worked.label(English), "Worked for 5m 22s");

        let timeless = TurnFoldStats {
            duration_ms: None,
            interrupted: false,
            continued: false,
        };
        assert_eq!(timeless.label(Chinese), "已工作");
        assert_eq!(timeless.label(English), "Worked");

        let stopped = TurnFoldStats {
            duration_ms: Some(102_000),
            interrupted: true,
            continued: false,
        };
        assert_eq!(stopped.label(Chinese), "已停止（1m 42s）");
        assert_eq!(stopped.label(English), "Stopped after 1m 42s");

        let stopped_timeless = TurnFoldStats {
            duration_ms: None,
            interrupted: true,
            continued: false,
        };
        assert_eq!(stopped_timeless.label(Chinese), "已停止");
        assert_eq!(stopped_timeless.label(English), "Stopped");

        let continued = TurnFoldStats {
            duration_ms: Some(85_000),
            interrupted: false,
            continued: true,
        };
        assert_eq!(continued.label(Chinese), "继续工作了 1m 25s");
        assert_eq!(continued.label(English), "Continued for 1m 25s");

        let continued_timeless = TurnFoldStats {
            duration_ms: None,
            interrupted: false,
            continued: true,
        };
        assert_eq!(continued_timeless.label(Chinese), "继续工作");
        assert_eq!(continued_timeless.label(English), "Continued");
    }
}
