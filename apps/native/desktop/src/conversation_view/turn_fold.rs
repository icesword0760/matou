use matou_native_core::sessions::InterfaceLocale;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ActionBarMeta {
    pub branch_unavailable: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct TurnFoldStats {
    pub duration_ms: Option<u64>,
    pub tool_calls: usize,
    pub subagent_calls: usize,
    pub interim_messages: usize,
    pub failed_calls: usize,
    pub interrupted: bool,
}

const MAX_INTERIM_CHARS: usize = 320;
const MIN_DURATION_MS: u64 = 1_000;
const MAX_DURATION_MS: u64 = 12 * 3600 * 1_000;

/// Decide whether a pre-tool intermediate assistant message is short
/// transitional narration that can fold into the settled turn header, versus a
/// substantive deliverable that must remain visible in the main stream.
pub(super) fn is_foldable_interim_reply(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with("错误：") || trimmed.starts_with("Error:") {
        return false;
    }
    if trimmed.chars().count() >= MAX_INTERIM_CHARS {
        return false;
    }
    if trimmed.contains("```") || trimmed.contains("\n\n") || trimmed.contains("\r\n\r\n") {
        return false;
    }

    let mut list_items = 0usize;
    let mut table_rows = 0usize;
    for raw_line in trimmed.lines() {
        let line = raw_line.trim_start();
        if line.starts_with("# ")
            || line.starts_with("## ")
            || line.starts_with("### ")
            || line.starts_with("#### ")
        {
            return false;
        }
        if is_list_line(line) {
            list_items += 1;
            if list_items >= 2 {
                return false;
            }
        }
        if line.starts_with('|') && line.ends_with('|') && line.len() >= 3 {
            table_rows += 1;
            if table_rows >= 2 {
                return false;
            }
        }
    }
    true
}

fn is_list_line(line: &str) -> bool {
    if line.starts_with("- ") || line.starts_with("* ") || line.starts_with("+ ") {
        return true;
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && line[digits..].starts_with(". ")
}

pub(super) fn bounded_turn_duration(start_ms: Option<u64>, end_ms: Option<u64>) -> Option<u64> {
    let (start, end) = (start_ms?, end_ms?);
    let elapsed = end.checked_sub(start)?;
    (MIN_DURATION_MS..=MAX_DURATION_MS)
        .contains(&elapsed)
        .then_some(elapsed)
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
    fn duration_part(&self, locale: InterfaceLocale) -> Option<String> {
        let d = self.duration_ms.and_then(format_compact_duration)?;
        Some(if self.interrupted {
            match locale {
                InterfaceLocale::Chinese => format!("已停止（{d}）"),
                InterfaceLocale::English => format!("Stopped after {d}"),
            }
        } else {
            match locale {
                InterfaceLocale::Chinese => format!("已工作 {d}"),
                InterfaceLocale::English => format!("Worked for {d}"),
            }
        })
    }

    fn tools_part(&self, locale: InterfaceLocale) -> Option<String> {
        (self.tool_calls > 0).then(|| match locale {
            InterfaceLocale::Chinese => format!("{} 次工具调用", self.tool_calls),
            InterfaceLocale::English if self.tool_calls == 1 => "1 tool call".into(),
            InterfaceLocale::English => format!("{} tool calls", self.tool_calls),
        })
    }

    fn subagents_part(&self, locale: InterfaceLocale) -> Option<String> {
        (self.subagent_calls > 0).then(|| match locale {
            InterfaceLocale::Chinese => format!("{} 个子代理", self.subagent_calls),
            InterfaceLocale::English if self.subagent_calls == 1 => "1 subagent".into(),
            InterfaceLocale::English => format!("{} subagents", self.subagent_calls),
        })
    }

    fn interim_part(&self, locale: InterfaceLocale) -> Option<String> {
        (self.interim_messages > 0).then(|| match locale {
            InterfaceLocale::Chinese => format!("{} 条中间说明", self.interim_messages),
            InterfaceLocale::English if self.interim_messages == 1 => "1 interim note".into(),
            InterfaceLocale::English => format!("{} interim notes", self.interim_messages),
        })
    }

    fn failure_part(&self, locale: InterfaceLocale) -> Option<String> {
        (self.failed_calls > 0).then(|| match locale {
            InterfaceLocale::Chinese => format!("含 {} 项失败", self.failed_calls),
            InterfaceLocale::English => format!("{} failed", self.failed_calls),
        })
    }

    /// Ordered summary candidates from richest to most compact so narrow cards
    /// shed lower-priority counts before ever clipping failure cues or arrows.
    pub(super) fn summary_candidates(&self, locale: InterfaceLocale) -> Vec<String> {
        let duration = self.duration_part(locale);
        let tools = self.tools_part(locale);
        let subagents = self.subagents_part(locale);
        let interim = self.interim_part(locale);
        let failure = self.failure_part(locale);

        let fallback = locale.text("已思考", "Thought");
        let join = |parts: &[Option<&str>]| -> String {
            let active: Vec<&str> = parts.iter().copied().flatten().collect();
            if active.is_empty() {
                fallback.into()
            } else {
                active.join(" · ")
            }
        };

        let mut candidates = Vec::with_capacity(4);
        let push_unique = |list: &mut Vec<String>, item: String| {
            if !list.contains(&item) {
                list.push(item);
            }
        };

        // 1. Full hybrid summary: duration + tools + subagents + interim + failure
        push_unique(
            &mut candidates,
            join(&[
                duration.as_deref(),
                tools.as_deref(),
                subagents.as_deref(),
                interim.as_deref(),
                failure.as_deref(),
            ]),
        );

        // 2. Drop interim message count if tools/subagents already quantify the work
        if tools.is_some() || subagents.is_some() {
            push_unique(
                &mut candidates,
                join(&[
                    duration.as_deref(),
                    tools.as_deref(),
                    subagents.as_deref(),
                    failure.as_deref(),
                ]),
            );
        }

        // 3. Drop duration on very narrow cards while preserving work count + failure
        if tools.is_some() || subagents.is_some() {
            push_unique(
                &mut candidates,
                join(&[
                    tools.as_deref(),
                    subagents.as_deref(),
                    failure.as_deref(),
                ]),
            );
        }

        // 4. Minimal core count + failure
        let primary_work = tools
            .as_deref()
            .or(subagents.as_deref())
            .or(interim.as_deref())
            .or(duration.as_deref());
        push_unique(&mut candidates, join(&[primary_work, failure.as_deref()]));

        candidates
    }

    #[cfg(test)]
    pub(super) fn primary_summary(&self, locale: InterfaceLocale) -> String {
        self.summary_candidates(locale)
            .into_iter()
            .next()
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use InterfaceLocale::{Chinese, English};

    #[test]
    fn classifies_short_transitional_notes_versus_substantive_replies() {
        assert!(is_foldable_interim_reply(
            "基线也复现了同一个缓存测试失败，说明它是仓库里既有的问题，不是这次菜单改动引入的。继续核对菜单实现。"
        ));
        assert!(is_foldable_interim_reply(
            "Opus · GPT-6.3-Astra (启动时)\n描述: ChatGPT · gpt-6.3-astra · 872K"
        ));
        assert!(!is_foldable_interim_reply(""));
        assert!(!is_foldable_interim_reply("   \n  "));
        assert!(!is_foldable_interim_reply("错误：模型连接中断"));
        assert!(!is_foldable_interim_reply("Error: stream closed"));
        assert!(!is_foldable_interim_reply(&"长段落排查结论。".repeat(45)));
        assert!(!is_foldable_interim_reply("第一段结论。\n\n第二段补充说明。"));
        assert!(!is_foldable_interim_reply("修复代码如下：\n```rust\nfn main() {}\n```"));
        assert!(!is_foldable_interim_reply("## 核对结果\n一致"));
        assert!(!is_foldable_interim_reply("- 第一项通过\n- 第二项通过"));
        assert!(!is_foldable_interim_reply("1. 检查配置\n2. 复跑单测"));
        assert!(!is_foldable_interim_reply("| 模块 | 状态 |\n|---|---|\n| HUD | 通过 |"));
    }

    #[test]
    fn formats_hybrid_turn_summary_in_both_locales_and_degrades_gracefully() {
        let full = TurnFoldStats {
            duration_ms: Some(18_200),
            tool_calls: 12,
            subagent_calls: 0,
            interim_messages: 2,
            failed_calls: 1,
            interrupted: false,
        };
        assert_eq!(
            full.primary_summary(Chinese),
            "已工作 18s · 12 次工具调用 · 2 条中间说明 · 含 1 项失败"
        );
        assert_eq!(
            full.primary_summary(English),
            "Worked for 18s · 12 tool calls · 2 interim notes · 1 failed"
        );
        let candidates = full.summary_candidates(Chinese);
        assert_eq!(
            candidates,
            vec![
                "已工作 18s · 12 次工具调用 · 2 条中间说明 · 含 1 项失败",
                "已工作 18s · 12 次工具调用 · 含 1 项失败",
                "12 次工具调用 · 含 1 项失败",
            ]
        );

        let timeless = TurnFoldStats {
            duration_ms: None,
            tool_calls: 5,
            subagent_calls: 1,
            interim_messages: 1,
            failed_calls: 0,
            interrupted: false,
        };
        assert_eq!(
            timeless.primary_summary(Chinese),
            "5 次工具调用 · 1 个子代理 · 1 条中间说明"
        );
        assert_eq!(
            timeless.primary_summary(English),
            "5 tool calls · 1 subagent · 1 interim note"
        );

        let stopped = TurnFoldStats {
            duration_ms: Some(102_000),
            tool_calls: 3,
            subagent_calls: 0,
            interim_messages: 0,
            failed_calls: 0,
            interrupted: true,
        };
        assert_eq!(stopped.primary_summary(Chinese), "已停止（1m 42s） · 3 次工具调用");
        assert_eq!(stopped.primary_summary(English), "Stopped after 1m 42s · 3 tool calls");
    }
}
