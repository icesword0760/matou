//! Built-in context & KV-cache optimizer engine (Phase 1: observation,
//! KV-cache countdown, context pressure reminders, and redacted handoff briefs).
//!
//! All state stays in-process inside `matou-native-runtime` with zero MCP
//! servers and zero extra background processes. Behavior is gated per-agent by
//! `matou_native_core::context_optimizer_config::AgentOptimizerSettings`.

use std::collections::{HashSet, VecDeque};

mod claude_output;
pub mod cli;
pub mod dedup;
pub mod filter;
mod handoff;
pub mod interceptor;
pub mod outline;
pub mod store;

use matou_native_core::{
    context_optimizer_config::{AgentOptimizerSettings, ContextOptimizerConfig},
    sessions::InterfaceLocale,
};
use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::LazyLock;

use crate::agent_hud_projection::{ContextUsageSample, HudProvider, ToolActivity, ToolStatus};

#[path = "rescue.rs"]
pub(crate) mod rescue;

const CACHE_EXPIRING_SOON_SEC: u64 = 60;
pub const LARGE_CONTEXT_TOKENS: u64 = 80_000;
pub(crate) const MANUAL_WARM_MAX_PER_TURN: u8 = 1;

const MT_CTX_MANAGED_INSTRUCTIONS: &str = "\
## Matou Context Helpers (`mt ctx`)
- Before reading an unfamiliar large file, run `mt ctx outline <file>` and read only targeted line ranges.
- Combine multiple symbol lookups in one call with `mt ctx batch-search <q1> <q2> ...`.
- When a log is trimmed and saved as `log_XXXX`, search it with `mt ctx search <query> --source log_XXXX`.
- After `/compact`, run `mt ctx resume` to recover saved log sources and progress clues.";

/// Returns the short opt-in `mt ctx` routing note only when `cli_tools` is
/// enabled for `agent_id`. Disabled agents receive `None` (zero extra tokens).
pub fn managed_cli_instructions(data_root: &Path, agent_id: &str) -> Option<&'static str> {
    let settings = ContextOptimizerConfig::for_data_root(data_root)
        .effective_for(agent_id)
        .ok()?;
    (settings.enabled && settings.cli_tools).then_some(MT_CTX_MANAGED_INSTRUCTIONS)
}

const CONTEXT_WARN_PERCENT: f64 = 75.0;
const CONTEXT_CRITICAL_PERCENT: f64 = 85.0;

const MAX_RECENT_FILES: usize = 20;
const MAX_RECENT_TOOLS: usize = 10;

static SECRET_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)\b(bearer\s+)[A-Za-z0-9._\-]{16,}",
        r"\bsk-[A-Za-z0-9_\-]{16,}",
        r"\bAIza[0-9A-Za-z_\-]{20,}",
        r"\bgh[pousr]_[A-Za-z0-9]{20,}",
        r"\bAKIA[0-9A-Z]{16}\b",
    ]
    .into_iter()
    .filter_map(|p| Regex::new(p).ok())
    .collect()
});

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContextPressure {
    Normal,
    Warning,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheTiming {
    Precise,
    Estimate,
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheDropReason {
    #[default]
    None,
    Expired,
    ModelOrAccountSwitched,
    PrefixAnomaly,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheHudStatus {
    pub timing: CacheTiming,
    pub ttl_sec: u64,
    pub remaining_sec: u64,
    pub warm: bool,
    pub expiring_soon: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_ratio_percent: Option<f64>,
    pub used_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_read_percent: Option<f64>,
    pub consecutive_low_hits: u32,
    pub drop_reason: CacheDropReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expired_ago_sec: Option<u64>,
    /// The cache deadline once it has passed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cold_since_ms: Option<u64>,
    pub manual_warm_supported: bool,
    pub manual_warm_enabled: bool,
    pub manual_warm_used_this_turn: u8,
    pub manual_warm_max_per_turn: u8,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CardCacheHeat {
    used_tokens: u64,
    timing: CacheTiming,
    remaining_sec: u64,
    warm: bool,
    expiring_soon: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    hit_ratio_percent: Option<f64>,
    drop_reason: CacheDropReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    cold_since_ms: Option<u64>,
}

/// Compact optimizer projection embedded into `HudSnapshot` whenever enabled
/// for the session's agent provider.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextGuardHudSummary {
    pub context_pressure: ContextPressure,
    pub saved_noise_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHudStatus>,
    pub handoff_ready: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolTraceEntry {
    pub tool_name: String,
    pub target: Option<String>,
    pub succeeded: Option<bool>,
    pub exit_code: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HandoffBrief {
    pub provider: HudProvider,
    pub session_name: Option<String>,
    pub cwd: Option<String>,
    pub context_percent: Option<f64>,
    pub modified_files: Vec<String>,
    pub recent_tools: Vec<ToolTraceEntry>,
    pub log_ids: Vec<String>,
    pub markdown: String,
    pub source_kind: String,
    pub target_kind: String,
    pub source_session_id: String,
    pub provider_session_id: Option<String>,
    pub branch: Option<String>,
    pub transcript_path: Option<String>,
    pub turn_count: usize,
    pub included_turns: usize,
    pub modified_file_count: usize,
    pub recent_tool_count: usize,
    pub log_id_count: usize,
    pub estimated_chars: usize,
    pub source_busy: bool,
    pub git_snapshot_timed_out: bool,
    pub transcript_unavailable: bool,
    pub redaction_count: usize,
    pub warnings: Vec<String>,
    pub coverage_notes: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct HandoffOptions<'a> {
    pub source_session_id: Option<&'a str>,
    pub target_kind: Option<&'a str>,
    pub supplement: Option<&'a str>,
    pub provider_session_id: Option<&'a str>,
    pub transcript_path: Option<&'a Path>,
    pub branch: Option<&'a str>,
    pub source_busy: bool,
    pub git_snapshot_timed_out: bool,
}

/// Per-session KV-cache, context pressure, and handoff state.
#[derive(Clone, Debug)]
pub struct SessionContextGuard {
    provider: HudProvider,
    usage: Option<ContextUsageSample>,
    used_tokens: Option<u64>,
    last_model_key: Option<u64>,
    last_usage_manual_warm: bool,
    last_cache_activity: Option<ContextUsageSample>,
    previous_cache_activity: Option<ContextUsageSample>,
    prior_low_hits: u32,
    consecutive_low_hits: u32,
    drop_reason: CacheDropReason,
    manual_warm_supported: bool,
    manual_warm_used_this_turn: u8,
    warned_cache_deadline_ms: Option<f64>,
    has_active_tool: bool,
    context_percent: Option<f64>,
    saved_noise_bytes: u64,
    modified_files: VecDeque<String>,
    recent_tools: VecDeque<ToolTraceEntry>,
    observed_last_tool: Option<ToolActivity>,
}

impl SessionContextGuard {
    pub fn new(provider: HudProvider) -> Self {
        Self {
            provider,
            usage: None,
            used_tokens: None,
            last_model_key: None,
            last_usage_manual_warm: false,
            last_cache_activity: None,
            previous_cache_activity: None,
            prior_low_hits: 0,
            consecutive_low_hits: 0,
            drop_reason: CacheDropReason::None,
            manual_warm_supported: false,
            manual_warm_used_this_turn: 0,
            warned_cache_deadline_ms: None,
            has_active_tool: false,
            context_percent: None,
            saved_noise_bytes: 0,
            modified_files: VecDeque::new(),
            recent_tools: VecDeque::new(),
            observed_last_tool: None,
        }
    }

    pub fn provider_id(&self) -> &'static str {
        provider_id(self.provider)
    }

    pub(crate) fn has_active_tool(&self) -> bool {
        self.has_active_tool
    }

    pub fn record_saved_noise(&mut self, bytes: u64) {
        self.saved_noise_bytes = self.saved_noise_bytes.saturating_add(bytes);
    }

    pub fn set_saved_noise_bytes(&mut self, bytes: u64) {
        self.saved_noise_bytes = bytes;
    }

    pub(crate) fn set_active_tool(&mut self, active: bool) {
        self.has_active_tool = active;
    }

    pub(crate) fn observe_last_tool(&mut self, tool: Option<&ToolActivity>) {
        if self.observed_last_tool.as_ref() == tool {
            return;
        }
        self.observed_last_tool = tool.cloned();
        if let Some(tool) = tool.filter(|tool| tool.status != ToolStatus::Running) {
            self.record_tool_result(
                &tool.tool.name,
                tool.tool.target.as_deref(),
                tool.status == ToolStatus::Completed,
                None,
            );
        }
    }

    pub(crate) fn has_critical_context(&self) -> bool {
        classify_context_pressure(self.context_percent) == ContextPressure::Critical
    }

    pub(crate) fn context_percent(&self) -> Option<f64> {
        self.context_percent
    }

    pub fn on_context_percent(&mut self, percent: Option<f64>) {
        self.context_percent = percent;
    }

    pub(crate) fn observe_usage(
        &mut self,
        sample: Option<ContextUsageSample>,
        used: Option<u64>,
        model_key: Option<u64>,
        manual_warm: bool,
    ) {
        self.used_tokens = used;
        let Some(sample) = sample else {
            return;
        };
        if (self.usage == Some(sample) && self.last_usage_manual_warm == manual_warm)
            || self.usage.is_some_and(|previous| {
                sample
                    .observed_at_ms
                    .zip(previous.observed_at_ms)
                    .is_some_and(|(current, previous)| current < previous)
            })
        {
            return;
        }
        let same_request = self.usage.is_some_and(|previous| {
            sample.observed_at_ms.is_some()
                && sample.observed_at_ms == previous.observed_at_ms
                && model_key.is_none_or(|key| Some(key) == self.last_model_key)
                && manual_warm == self.last_usage_manual_warm
        });
        if !same_request {
            self.prior_low_hits = self.consecutive_low_hits;
            self.previous_cache_activity = self.last_cache_activity;
        }
        let switched = if same_request {
            self.drop_reason == CacheDropReason::ModelOrAccountSwitched
        } else {
            model_key
                .zip(self.last_model_key)
                .is_some_and(|(current, previous)| current != previous)
        };
        if let Some(key) = model_key {
            self.last_model_key = Some(key);
        }
        let large = used.unwrap_or_default() >= LARGE_CONTEXT_TOKENS;
        let low_hit = large && sample.tokens.cache_hit_ratio().is_some_and(|hit| hit < 50.);
        let expired = !switched
            && low_hit
            && self
                .previous_cache_activity
                .and_then(Self::sample_deadline)
                .zip(sample.observed_at_ms)
                .is_some_and(|((deadline, _, _), at)| at >= deadline);
        self.consecutive_low_hits = if switched || expired || !low_hit {
            0
        } else if manual_warm {
            self.prior_low_hits
        } else {
            self.prior_low_hits.saturating_add(1)
        };
        self.drop_reason = if expired {
            CacheDropReason::Expired
        } else if switched {
            CacheDropReason::ModelOrAccountSwitched
        } else if self.consecutive_low_hits >= 2 {
            CacheDropReason::PrefixAnomaly
        } else {
            CacheDropReason::None
        };
        if sample.tokens.has_cache_activity() {
            self.last_cache_activity = Some(sample);
        } else if switched {
            self.last_cache_activity = None;
        }
        self.usage = Some(sample);
        self.last_usage_manual_warm = manual_warm;
    }

    pub(crate) fn set_manual_warm_status(&mut self, supported: bool, used_this_turn: u8) {
        self.manual_warm_supported = supported;
        self.manual_warm_used_this_turn = used_this_turn;
    }

    pub(crate) fn on_compaction(&mut self) {
        self.context_percent = None;
        self.usage = None;
        self.used_tokens = None;
        self.last_cache_activity = None;
        self.previous_cache_activity = None;
        self.prior_low_hits = 0;
        self.consecutive_low_hits = 0;
        self.drop_reason = CacheDropReason::None;
        self.warned_cache_deadline_ms = None;
    }

    pub(crate) fn pending_reminders(
        &self,
        now_ms: f64,
        settings: &AgentOptimizerSettings,
    ) -> impl Iterator<Item = ContextReminder> {
        (settings.enabled && settings.cache_monitor && settings.cache_expiry_notify)
            .then(|| self.cache_deadline())
            .flatten()
            .filter(|(deadline, _, _)| {
                let remaining = *deadline - now_ms;
                remaining > 0.0
                    && remaining <= CACHE_EXPIRING_SOON_SEC as f64 * 1000.0
                    && self.warned_cache_deadline_ms != Some(*deadline)
            })
            .map(|(deadline_ms, timing, _)| ContextReminder::CacheExpiry {
                deadline_ms,
                timing,
            })
            .into_iter()
    }

    pub(crate) fn mark_reminded(&mut self, reminder: ContextReminder) {
        let ContextReminder::CacheExpiry { deadline_ms, .. } = reminder;
        self.warned_cache_deadline_ms = Some(deadline_ms);
    }

    pub(crate) fn record_tool_result(
        &mut self,
        name: &str,
        target: Option<&str>,
        succeeded: bool,
        exit_code: Option<i64>,
    ) {
        self.push_tool_trace(ToolTraceEntry {
            tool_name: name.to_owned(),
            target: target.map(str::to_owned),
            succeeded: Some(succeeded),
            exit_code,
        });
    }

    pub(crate) fn record_modified_file(&mut self, path: &str) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(pos) = self.modified_files.iter().position(|p| p == trimmed) {
            self.modified_files.remove(pos);
        }
        self.modified_files.push_back(trimmed.to_owned());
        while self.modified_files.len() > MAX_RECENT_FILES {
            self.modified_files.pop_front();
        }
    }

    /// Computes the compact HUD projection respecting the effective per-agent
    /// settings. Requires both the master switch and cache monitoring.
    pub fn project_hud(
        &self,
        now_ms: f64,
        raw_settings: &AgentOptimizerSettings,
    ) -> Option<ContextGuardHudSummary> {
        let settings = raw_settings.effective_for(self.provider_id());
        if !settings.enabled || !settings.cache_monitor {
            return None;
        }

        let context_pressure = classify_context_pressure(self.context_percent);
        let handoff_ready = context_pressure == ContextPressure::Critical
            || !self.modified_files.is_empty()
            || !self.recent_tools.is_empty()
            || self.has_active_tool;

        Some(ContextGuardHudSummary {
            context_pressure,
            saved_noise_bytes: self.saved_noise_bytes,
            cache: self.compute_cache_status(now_ms).map(|mut cache| {
                cache.manual_warm_enabled = settings.cache_keepalive;
                cache
            }),
            handoff_ready,
        })
    }

    pub(crate) fn card_cache_heat(
        &self,
        now_ms: f64,
        settings: &AgentOptimizerSettings,
    ) -> Option<CardCacheHeat> {
        if !settings.enabled || !settings.cache_monitor {
            return None;
        }
        let cache = self.compute_cache_status(now_ms)?;
        // Publish distinct, coarse snapshots for the graph. The focused HUD
        // still carries the full estimate for client-side presentation.
        let remaining_sec = if cache.expiring_soon {
            cache.remaining_sec.div_ceil(15) * 15
        } else {
            cache.remaining_sec.saturating_add(30) / 60 * 60
        };
        Some(CardCacheHeat {
            used_tokens: cache.used_tokens,
            timing: cache.timing,
            remaining_sec,
            warm: cache.warm,
            expiring_soon: cache.expiring_soon,
            hit_ratio_percent: cache.hit_ratio_percent,
            drop_reason: cache.drop_reason,
            cold_since_ms: cache.cold_since_ms,
        })
    }

    pub(crate) fn can_warm_cache(&self, now_ms: f64) -> bool {
        self.compute_cache_status(now_ms)
            .is_some_and(|cache| cache.expiring_soon)
    }

    /// Generates a redacted, localized rescue handoff brief ready to copy or
    /// seed into a new/forked session.
    pub fn build_handoff_brief(
        &self,
        session_name: Option<&str>,
        cwd: Option<&str>,
        locale: InterfaceLocale,
    ) -> HandoffBrief {
        self.build_handoff_with_observations(session_name, cwd, locale, &[], &[], &[])
    }

    pub(crate) fn recorded_modified_files(&self) -> impl Iterator<Item = &str> {
        self.modified_files.iter().map(String::as_str)
    }

    pub(crate) fn build_handoff_with_observations(
        &self,
        session_name: Option<&str>,
        cwd: Option<&str>,
        locale: InterfaceLocale,
        modified_files: &[String],
        log_ids: &[String],
        secrets: &[String],
    ) -> HandoffBrief {
        self.build_handoff_with_options(
            session_name,
            cwd.as_deref(),
            locale,
            modified_files,
            log_ids,
            secrets,
            &HandoffOptions::default(),
        )
    }

    pub(crate) fn build_handoff_with_options(
        &self,
        session_name: Option<&str>,
        cwd: Option<&str>,
        locale: InterfaceLocale,
        modified_files: &[String],
        log_ids: &[String],
        secrets: &[String],
        options: &HandoffOptions<'_>,
    ) -> HandoffBrief {
        let mut redaction_count = 0;
        let mut redact = |text: &str| {
            let redacted = rescue::redact(text, secrets);
            redaction_count += redaction_delta(text, &redacted);
            redacted
        };
        let session_name = session_name.map(&mut redact);
        let cwd = cwd.map(&mut redact);
        let mut seen_files = HashSet::new();
        let modified_files: Vec<String> = self
            .recorded_modified_files()
            .chain(modified_files.iter().map(String::as_str))
            .map(&mut redact)
            .filter(|path| seen_files.insert(path.clone()))
            .collect();
        let mut recent_tools: Vec<_> = self
            .recent_tools
            .iter()
            .map(|tool| ToolTraceEntry {
                tool_name: redact(&tool.tool_name),
                target: tool.target.as_deref().map(&mut redact),
                succeeded: tool.succeeded,
                exit_code: tool.exit_code,
            })
            .collect();

        let source_kind = provider_id(self.provider).to_owned();
        let target_kind = options
            .target_kind
            .unwrap_or(source_kind.as_str())
            .to_owned();
        let provider_session_id = options.provider_session_id.map(&mut redact);
        let transcript_path = options
            .transcript_path
            .map(|path| redact(&path.to_string_lossy()));
        let branch = options.branch.map(&mut redact);
        let supplement = options
            .supplement
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(&mut redact);
        let english = matches!(locale, InterfaceLocale::English);
        let mut excerpt = handoff::extract(
            source_kind.as_str(),
            provider_session_id.as_deref(),
            options.transcript_path,
            secrets,
            english,
            options.source_busy,
        );
        if options.git_snapshot_timed_out {
            excerpt.coverage_notes.push(if english {
                "Changed files come from runtime observations and may be incomplete.".into()
            } else {
                "改动文件来自运行时观察，可能不全。".into()
            });
        }
        let mut markdown = render_handoff_markdown(
            self.provider,
            session_name.as_deref(),
            cwd.as_deref(),
            self.context_percent,
            &modified_files,
            &recent_tools,
            locale,
        );
        let source_session_id = redact(
            options
                .source_session_id
                .or(provider_session_id.as_deref())
                .unwrap_or_default(),
        );
        markdown = render_extended_handoff_markdown(
            markdown,
            source_kind.as_str(),
            target_kind.as_str(),
            &source_session_id,
            provider_session_id.as_deref(),
            cwd.as_deref(),
            branch.as_deref(),
            transcript_path.as_deref(),
            supplement.as_deref(),
            &excerpt,
            locale,
        );
        for tool in &mut recent_tools {
            if let Some(target) = &mut tool.target {
                target.truncate(target.floor_char_boundary(target.len().min(640)));
            }
        }

        if !log_ids.is_empty() {
            markdown.push_str(locale.text(
                "\n\n## 可检索的截断日志\n",
                "\n\n## Retrievable truncated logs\n",
            ));
            for id in log_ids {
                markdown.push_str(&format!("- `{id}`\n"));
            }
        }

        let markdown_before_redaction = markdown.clone();
        let mut markdown = redact_secrets(&markdown);
        redaction_count += redaction_delta(&markdown_before_redaction, &markdown);
        if markdown.len() > handoff::HANDOFF_LIMIT {
            let marker = locale.text("\n\n[交接单已按上限截断]\n", "\n\n[Handoff truncated]\n");
            markdown.truncate(markdown.floor_char_boundary(handoff::HANDOFF_LIMIT - marker.len()));
            markdown.push_str(marker);
        }
        redaction_count += excerpt.redaction_count;
        let recent_tool_count = recent_tools.len();
        HandoffBrief {
            provider: self.provider,
            session_name,
            cwd,
            context_percent: self.context_percent,
            modified_file_count: modified_files.len(),
            modified_files,
            recent_tools,
            log_ids: log_ids.to_vec(),
            markdown: markdown.clone(),
            source_kind,
            target_kind,
            source_session_id,
            provider_session_id,
            branch,
            transcript_path: transcript_path.or(excerpt.transcript_path),
            turn_count: excerpt.turn_count,
            included_turns: excerpt.included_turns,
            recent_tool_count,
            log_id_count: log_ids.len(),
            estimated_chars: markdown.chars().count().min(handoff::HANDOFF_LIMIT),
            source_busy: options.source_busy,
            git_snapshot_timed_out: options.git_snapshot_timed_out,
            transcript_unavailable: excerpt.unavailable,
            redaction_count,
            warnings: excerpt.warnings,
            coverage_notes: excerpt.coverage_notes,
        }
    }

    fn cache_deadline(&self) -> Option<(f64, CacheTiming, u64)> {
        self.last_cache_activity.and_then(Self::sample_deadline)
    }

    fn sample_deadline(usage: ContextUsageSample) -> Option<(f64, CacheTiming, u64)> {
        if let Some(expires_at) = usage.cache_expires_at_ms {
            let ttl = usage
                .observed_at_ms
                .map_or(0, |at| ((expires_at - at).max(0.0) / 1000.0).ceil() as u64);
            return Some((expires_at, CacheTiming::Precise, ttl));
        }
        let at = usage.observed_at_ms?;
        let ttl = usage.estimated_cache_ttl_sec?;
        usage.tokens.has_cache_activity().then_some((
            at + ttl as f64 * 1000.0,
            CacheTiming::Estimate,
            ttl,
        ))
    }

    fn compute_cache_status(&self, now_ms: f64) -> Option<CacheHudStatus> {
        let usage = self.usage?;
        let tokens = usage.tokens;
        let hit = tokens.cache_hit_ratio();
        if hit.is_none() && !tokens.has_cache_activity()
            && !(tokens.cache_read_input.is_some()
                && (self.last_cache_activity.is_some()
                    || self.drop_reason != CacheDropReason::None))
        {
            return None;
        }
        let used_tokens = self.used_tokens?;
        let deadline = self.cache_deadline();
        let (remaining_sec, timing, ttl_sec) =
            deadline.map_or((0, CacheTiming::Unknown, 0), |(deadline, timing, ttl)| {
                (
                    ((deadline - now_ms).max(0.0) / 1000.0).ceil() as u64,
                    timing,
                    ttl,
                )
            });
        let warm = remaining_sec > 0;
        let cold_since_ms = deadline
            .filter(|_| !warm)
            .map(|(deadline, _, _)| deadline as u64);
        let drop_reason = if cold_since_ms.is_some() {
            CacheDropReason::Expired
        } else {
            self.drop_reason
        };
        let expired_ago_sec = (drop_reason == CacheDropReason::Expired)
            .then(|| {
                let (before, after) = if cold_since_ms.is_some() {
                    (self.last_cache_activity?.observed_at_ms?, now_ms)
                } else {
                    (
                        self.previous_cache_activity?.observed_at_ms?,
                        usage.observed_at_ms?,
                    )
                };
                Some(((after - before).max(0.) / 1000.) as u64)
            })
            .flatten();
        Some(CacheHudStatus {
            timing,
            ttl_sec,
            remaining_sec,
            warm,
            expiring_soon: warm && remaining_sec <= CACHE_EXPIRING_SOON_SEC,
            hit_ratio_percent: hit,
            used_tokens,
            cache_read_tokens: tokens.cache_read_input.map(|n| n as u64),
            new_input_tokens: tokens
                .input
                .map(|input| (input + tokens.cache_creation_input.unwrap_or_default()) as u64),
            saved_read_percent: hit,
            consecutive_low_hits: self.consecutive_low_hits,
            drop_reason,
            expired_ago_sec,
            cold_since_ms,
            manual_warm_supported: self.manual_warm_supported,
            manual_warm_enabled: false,
            manual_warm_used_this_turn: self.manual_warm_used_this_turn,
            manual_warm_max_per_turn: MANUAL_WARM_MAX_PER_TURN,
        })
    }

    fn push_tool_trace(&mut self, entry: ToolTraceEntry) {
        if let Some(previous) = self.recent_tools.back_mut().filter(|previous| {
            previous.tool_name == entry.tool_name && previous.succeeded == entry.succeeded
        }) {
            // Only these HUD targets are shortened. File paths may literally end in `...`.
            if matches!(entry.tool_name.as_str(), "Bash" | "run_command")
                && let (Some(previous_target), Some(target)) = (&previous.target, &entry.target)
            {
                if is_truncated_target(target, previous_target) {
                    return;
                }
                if is_truncated_target(previous_target, target) {
                    let exit_code = entry.exit_code.or(previous.exit_code);
                    *previous = ToolTraceEntry { exit_code, ..entry };
                    return;
                }
            }
            if entry.exit_code.is_none() && previous.target == entry.target {
                return;
            }
        }
        self.recent_tools.push_back(entry);
        while self.recent_tools.len() > MAX_RECENT_TOOLS {
            self.recent_tools.pop_front();
        }
    }
}

fn is_truncated_target(short: &str, full: &str) -> bool {
    short.len() < full.len()
        && short
            .strip_suffix("...")
            .is_some_and(|prefix| !prefix.is_empty() && full.starts_with(prefix))
}

pub fn provider_id(provider: HudProvider) -> &'static str {
    match provider {
        HudProvider::ClaudeCode => "claude-code",
        HudProvider::Codex => "codex",
        HudProvider::Antigravity => "antigravity",
        HudProvider::Dsh => "dsh",
    }
}

pub fn redact_secrets(input: &str) -> String {
    let mut out = input.to_owned();
    for re in SECRET_PATTERNS.iter() {
        out = re.replace_all(&out, "[REDACTED]").into_owned();
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ContextReminder {
    CacheExpiry {
        deadline_ms: f64,
        timing: CacheTiming,
    },
}

impl ContextReminder {
    pub(crate) fn notification(self, locale: InterfaceLocale) -> Value {
        let Self::CacheExpiry { timing, .. } = self;
        let (title, body) = match timing {
            CacheTiming::Estimate => (
                locale.text("缓存预计即将过期", "Cache estimated to expire soon"),
                locale.text(
                    "按该路由的默认时长估算，剩余不超过 60 秒。点击查看这张卡片。",
                    "About 60 seconds or less based on the route’s default lifetime. Click to open the card.",
                ),
            ),
            _ => (
                locale.text("缓存即将过期", "Cache expiring soon"),
                locale.text(
                    "路由报告的到期时间距现在不超过 60 秒。点击查看这张卡片。",
                    "The route reports an expiry within 60 seconds. Click to open the card.",
                ),
            ),
        };
        json!({"eventType": "context-cache-expiry", "title": title, "body": body, "sound": true})
    }
}

fn classify_context_pressure(percent: Option<f64>) -> ContextPressure {
    match percent {
        Some(p) if p >= CONTEXT_CRITICAL_PERCENT => ContextPressure::Critical,
        Some(p) if p >= CONTEXT_WARN_PERCENT => ContextPressure::Warning,
        _ => ContextPressure::Normal,
    }
}

fn render_handoff_markdown(
    provider: HudProvider,
    session_name: Option<&str>,
    cwd: Option<&str>,
    context_percent: Option<f64>,
    modified_files: &[String],
    recent_tools: &[ToolTraceEntry],
    locale: InterfaceLocale,
) -> String {
    let is_en = matches!(locale, InterfaceLocale::English);
    let mut lines = Vec::new();
    if is_en {
        lines.push("# Session Handoff Brief".to_owned());
        lines.push(format!("- **Agent**: {}", provider_id(provider)));
        if let Some(name) = session_name.filter(|s| !s.trim().is_empty()) {
            lines.push(format!("- **Session**: {}", name.trim()));
        }
        if let Some(dir) = cwd.filter(|s| !s.trim().is_empty()) {
            lines.push(format!("- **Workspace**: `{}`", dir.trim()));
        }
        if let Some(pct) = context_percent {
            lines.push(format!("- **Context Usage**: {:.0}%", pct));
        }
        if !modified_files.is_empty() {
            lines.push(String::new());
            lines.push("## Modified Files".to_owned());
            lines.push("Includes tool writes and shared worktree changes.".to_owned());
            for file in modified_files {
                lines.push(format!("- `{file}`"));
            }
        }
        if !recent_tools.is_empty() {
            lines.push(String::new());
            lines.push("## Recent Steps".to_owned());
            for step in recent_tools {
                let status = match step.succeeded {
                    Some(true) => "ok",
                    Some(false) => "failed",
                    None => "running",
                };
                let status = step.exit_code.map_or_else(
                    || status.to_owned(),
                    |code| format!("{status} (exit {code})"),
                );
                match handoff_target(step, cwd) {
                    Some(target) => {
                        lines.push(format!("- `{}` ({target}) — {status}", step.tool_name));
                    }
                    _ => lines.push(format!("- `{}` — {status}", step.tool_name)),
                }
            }
        }
        lines.push(String::new());
        lines.push(
            "Please continue from the state above without repeating completed edits.".to_owned(),
        );
    } else {
        lines.push("# 会话交接摘要".to_owned());
        lines.push(format!("- **Agent**：{}", provider_id(provider)));
        if let Some(name) = session_name.filter(|s| !s.trim().is_empty()) {
            lines.push(format!("- **原会话**：{}", name.trim()));
        }
        if let Some(dir) = cwd.filter(|s| !s.trim().is_empty()) {
            lines.push(format!("- **工作目录**：`{}`", dir.trim()));
        }
        if let Some(pct) = context_percent {
            lines.push(format!("- **原上下文占用**：{:.0}%", pct));
        }
        if !modified_files.is_empty() {
            lines.push(String::new());
            lines.push("## 已修改文件".to_owned());
            lines.push("来自工具写入记录与共享工作树。".to_owned());
            for file in modified_files {
                lines.push(format!("- `{file}`"));
            }
        }
        if !recent_tools.is_empty() {
            lines.push(String::new());
            lines.push("## 最近执行步骤".to_owned());
            for step in recent_tools {
                let status = match step.succeeded {
                    Some(true) => "成功",
                    Some(false) => "失败",
                    None => "进行中",
                };
                let status = step.exit_code.map_or_else(
                    || status.to_owned(),
                    |code| format!("{status}（退出码 {code}）"),
                );
                match handoff_target(step, cwd) {
                    Some(target) => {
                        lines.push(format!("- `{}`（{target}）— {status}", step.tool_name));
                    }
                    _ => lines.push(format!("- `{}` — {status}", step.tool_name)),
                }
            }
        }
        lines.push(String::new());
        lines.push("请基于以上进度直接继续推进，无需重复已完成改动。".to_owned());
    }
    lines.join("\n")
}

fn render_extended_handoff_markdown(
    markdown: String,
    source_kind: &str,
    target_kind: &str,
    source_session_id: &str,
    provider_session_id: Option<&str>,
    cwd: Option<&str>,
    branch: Option<&str>,
    transcript_path: Option<&str>,
    supplement: Option<&str>,
    excerpt: &handoff::TranscriptExcerpt,
    locale: InterfaceLocale,
) -> String {
    let english = matches!(locale, InterfaceLocale::English);
    let mut header = String::new();
    header.push_str(if english {
        "# Cross-agent handoff\n"
    } else {
        "# 跨 Agent 现场交接\n"
    });
    header.push_str(&format!(
        "- **{}**: {} → {}\n",
        if english {
            "Agent"
        } else {
            "来源 Agent → 目标 Agent"
        },
        source_kind,
        target_kind
    ));
    header.push_str(&format!(
        "- **{}**: `{}`\n",
        if english {
            "Matou session"
        } else {
            "Matou 会话"
        },
        source_session_id
    ));
    if let Some(provider_session_id) = provider_session_id.filter(|id| !id.is_empty()) {
        header.push_str(&format!(
            "- **{}**: `{}`\n",
            if english {
                "Provider session"
            } else {
                "原厂会话"
            },
            provider_session_id
        ));
    }
    if let Some(cwd) = cwd.filter(|cwd| !cwd.trim().is_empty()) {
        header.push_str(&format!("- **cwd**: `{}`\n", cwd.trim()));
    }
    if let Some(branch) = branch.filter(|branch| !branch.trim().is_empty()) {
        header.push_str(&format!(
            "- **{}**: `{}`\n",
            if english { "Branch" } else { "分支" },
            branch.trim()
        ));
    }
    if !excerpt.warnings.is_empty() {
        header.push_str(&format!(
            "- **{}**: {}\n",
            if english { "Status" } else { "状态" },
            excerpt.warnings.join("; ")
        ));
    }
    if !excerpt.coverage_notes.is_empty() {
        header.push_str(&format!("- **{}**: {}\n", locale.text("覆盖范围", "Coverage"), excerpt.coverage_notes.join(" ")));
    }
    header.push('\n');
    // Reserve the rendered conversation before spending any space on the
    // supplement. Header pointers can themselves be unusually long.
    let conversation_heading = locale.text("## 原始目标与近期对话脉络\n", "## Original goal and recent conversation\n");
    let marker = locale.text("\n\n[交接单已按上限截断]\n", "\n\n[Handoff truncated]\n");
    let before_conversation = handoff::HANDOFF_LIMIT - excerpt.text.len() - conversation_heading.len() - marker.len() - 3;
    header.truncate(header.floor_char_boundary(header.len().min(before_conversation)));
    if let Some(supplement) = supplement {
        let title = locale.text("## 本次交接补充交代\n", "## Handoff instructions\n");
        let available = before_conversation.saturating_sub(header.len() + title.len() + 2);
        if available >= "…".len() {
            header.push_str(title);
            if supplement.len() <= available {
                header.push_str(supplement);
            } else {
                header.push_str(&supplement[..supplement.floor_char_boundary(available - "…".len())]);
                header.push('…');
            }
            header.push_str("\n\n");
        }
    }
    header.push_str(conversation_heading);
    if excerpt.text.is_empty() {
        header.push_str(if english {
            "Transcript content is unavailable. Continue from the runtime observations below.\n"
        } else {
            "原厂对话正文暂不可用，请根据下面的运行时观察值继续。\n"
        });
    } else {
        header.push_str(&excerpt.text);
        header.push('\n');
    }
    if let Some(path) = transcript_path.filter(|path| !path.is_empty()) {
        header.push_str(&format!(
            "\n- **{}**: `{}`\n",
            if english {
                "Read-only source pointer"
            } else {
                "原会话只读回查路径"
            },
            path
        ));
    }
    header.push_str(if english {
        "- Read the source session by provider session ID when needed. Do not modify the source session.\n\n"
    } else {
        "- 需要回查时按原厂会话 ID 只读打开，切勿修改源会话。\n\n"
    });
    header.push_str(&markdown);
    header
}

fn redaction_delta(original: &str, redacted: &str) -> usize {
    redacted
        .matches("[REDACTED]")
        .count()
        .saturating_sub(original.matches("[REDACTED]").count())
}

fn handoff_target(step: &ToolTraceEntry, cwd: Option<&str>) -> Option<String> {
    let target = step.target.as_deref()?.trim();
    let command = matches!(
        step.tool_name.as_str(),
        "Bash" | "run_command" | "shell" | "exec_command"
    );
    let target = if command {
        cwd.and_then(|cwd| strip_workspace_cd(target, cwd))
            .unwrap_or(target)
    } else {
        target
    };
    let separator = if command { "; " } else { " " };
    let mut text = target
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(separator);
    if let Some((end, _)) = text.char_indices().nth(320) {
        text.truncate(end);
        text.push('…');
    }
    (!text.is_empty()).then_some(text)
}

fn strip_workspace_cd<'a>(target: &'a str, cwd: &str) -> Option<&'a str> {
    let cwd = cwd.trim();
    if cwd.is_empty() {
        return None;
    }
    let after_cd = target.strip_prefix("cd")?;
    if !after_cd.starts_with([' ', '\t']) {
        return None;
    }
    let after_cd = after_cd.trim_start_matches([' ', '\t']);
    let quoted = [format!("'{cwd}'"), format!("\"{cwd}\"")];
    let after_path = quoted
        .iter()
        .map(String::as_str)
        .chain((!cwd.contains(char::is_whitespace)).then_some(cwd))
        .find_map(|path| after_cd.strip_prefix(path))?
        .trim_start_matches([' ', '\t']);
    let command = after_path
        .strip_prefix("&&")
        .or_else(|| after_path.strip_prefix(';'))
        .or_else(|| after_path.strip_prefix("\r\n"))
        .or_else(|| after_path.strip_prefix('\n'))?
        .trim_start();
    (!command.is_empty()).then_some(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::agent_hud_projection::ContextTokens;

    fn cache_sample(at: f64, expires_at: Option<f64>) -> ContextUsageSample {
        ContextUsageSample {
            tokens: ContextTokens {
                input: Some(10_000.),
                output: Some(2_000.),
                cache_creation_input: Some(20_000.),
                cache_read_input: Some(40_000.),
                total: None,
            },
            observed_at_ms: Some(at),
            cache_expires_at_ms: expires_at,
            estimated_cache_ttl_sec: Some(300),
            window: Some(200_000),
        }
    }

    #[test]
    fn cache_timing_uses_request_timestamp_and_distinguishes_all_three_levels() {
        let mut guard = SessionContextGuard::new(HudProvider::ClaudeCode);
        let settings = AgentOptimizerSettings::default();
        let at = 1_000_000.;
        let sample = cache_sample(at, None);
        guard.observe_usage(Some(sample), Some(72_000), None, false);
        let cache = guard
            .project_hud(at + 250_000., &settings)
            .unwrap()
            .cache
            .unwrap();
        assert_eq!(cache.timing, CacheTiming::Estimate);
        assert_eq!(cache.remaining_sec, 50);
        assert!(cache.expiring_soon);
        assert!((cache.hit_ratio_percent.unwrap() - 57.142857).abs() < 0.001);

        guard.observe_usage(
            Some(cache_sample(at, Some(at + 310_500.))),
            Some(72_000),
            None,
            false,
        );
        let cache = guard
            .project_hud(at + 250_000., &settings)
            .unwrap()
            .cache
            .unwrap();
        assert_eq!(cache.timing, CacheTiming::Precise);
        assert_eq!(cache.remaining_sec, 61);
        assert!(!cache.expiring_soon);

        for sample in [
            ContextUsageSample {
                observed_at_ms: None,
                ..sample
            },
            ContextUsageSample {
                estimated_cache_ttl_sec: None,
                ..sample
            },
        ] {
            guard.observe_usage(Some(sample), Some(72_000), None, false);
            let cache = guard
                .project_hud(at + 250_000., &settings)
                .unwrap()
                .cache
                .unwrap();
            assert_eq!(cache.timing, CacheTiming::Unknown);
            assert!(!cache.warm);
        }
        guard.observe_usage(
            Some(ContextUsageSample {
                tokens: ContextTokens {
                    input: Some(10_000.),
                    ..Default::default()
                },
                ..sample
            }),
            Some(10_000),
            None,
            false,
        );
        assert!(guard.compute_cache_status(at).is_none());
    }

    #[test]
    fn first_measured_cache_miss_is_visible_without_starting_a_timer() {
        let at = 1_000.;
        let mut guard = SessionContextGuard::new(HudProvider::ClaudeCode);
        let mut sample = cache_sample(at, None);
        sample.tokens = ContextTokens {
            input: Some(6_297.),
            ..Default::default()
        };
        guard.observe_usage(Some(sample), Some(6_297), None, false);
        assert!(guard.compute_cache_status(at).is_none());
        sample.tokens.cache_read_input = Some(0.);
        guard.observe_usage(Some(sample), Some(6_297), None, false);
        let status = guard.compute_cache_status(at).unwrap();
        assert_eq!(status.hit_ratio_percent, Some(0.));
        assert_eq!(status.cache_read_tokens, Some(0));
        assert_eq!(status.timing, CacheTiming::Unknown);
    }

    #[test]
    fn context_reminders_only_fire_for_opted_in_cache_deadlines() {
        let mut guard = SessionContextGuard::new(HudProvider::ClaudeCode);
        let at = 1_000_000.;
        let settings = AgentOptimizerSettings {
            cache_expiry_notify: true,
            ..Default::default()
        };
        let due = at + 240_000.;
        guard.observe_usage(Some(cache_sample(at, None)), Some(72_000), None, false);
        guard.on_context_percent(Some(74.99));
        assert_eq!(guard.pending_reminders(due - 1., &settings).count(), 0);
        guard.on_context_percent(Some(75.));
        assert_eq!(guard.pending_reminders(due - 1., &settings).count(), 0);
        let cache_expiry = ContextReminder::CacheExpiry {
            deadline_ms: at + 300_000.,
            timing: CacheTiming::Estimate,
        };
        let reminders: Vec<_> = guard.pending_reminders(due, &settings).collect();
        assert_eq!(reminders, [cache_expiry]);
        guard.mark_reminded(cache_expiry);
        assert_eq!(guard.pending_reminders(due + 1., &settings).count(), 0);
        guard.on_context_percent(Some(85.));
        assert_eq!(guard.pending_reminders(due, &settings).count(), 0);
        let hud = guard.project_hud(due, &settings).unwrap();
        assert_eq!(hud.context_pressure, ContextPressure::Critical);
        assert!(hud.handoff_ready);
        guard.on_context_percent(Some(80.));
        assert_eq!(guard.pending_reminders(due, &settings).count(), 0);

        guard.on_compaction();
        assert_eq!(guard.pending_reminders(due, &settings).count(), 0);
        guard.on_context_percent(Some(85.));
        guard.observe_usage(Some(cache_sample(at, None)), Some(72_000), None, false);
        for disabled in [
            AgentOptimizerSettings {
                enabled: false,
                ..settings.clone()
            },
            AgentOptimizerSettings {
                cache_monitor: false,
                ..settings.clone()
            },
            AgentOptimizerSettings::default(),
        ] {
            assert_eq!(guard.pending_reminders(due, &disabled).count(), 0);
        }
        assert_eq!(
            guard.pending_reminders(due, &settings).collect::<Vec<_>>(),
            [cache_expiry]
        );

        guard.on_context_percent(Some(22.));
        guard.record_modified_file("src/main.rs");
        let hud = guard.project_hud(due, &settings).unwrap();
        assert_eq!(hud.context_pressure, ContextPressure::Normal);
        assert!(hud.handoff_ready);
    }

    #[test]
    fn handoff_brief_redacts_secrets_and_respects_locale() {
        let mut guard = SessionContextGuard::new(HudProvider::Antigravity);
        guard.on_context_percent(Some(88.0));
        guard.record_modified_file("apps/native/runtime/src/host.rs");
        guard.record_tool_result(
            "Bash",
            Some("curl -H 'Authorization: Bearer sk-secret1234567890abcdef'"),
            false,
            None,
        );

        let brief_zh = guard.build_handoff_brief(
            Some("修复路由"),
            Some("/repo/matou"),
            InterfaceLocale::Chinese,
        );
        assert!(brief_zh.markdown.contains("# 会话交接摘要"));
        assert!(
            brief_zh
                .markdown
                .contains("apps/native/runtime/src/host.rs")
        );
        assert!(!brief_zh.markdown.contains("sk-secret1234567890abcdef"));
        assert!(brief_zh.markdown.contains("[REDACTED]"));

        let brief_en = guard.build_handoff_brief(
            Some("Fix router"),
            Some("/repo/matou"),
            InterfaceLocale::English,
        );
        assert!(brief_en.markdown.contains("# Session Handoff Brief"));
    }

    #[test]
    fn handoff_reserves_the_latest_request_in_the_final_markdown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.jsonl");
        let text = "中文🙂".repeat(900);
        let mut rows = Vec::new();
        for index in 0..9 {
            rows.push(serde_json::json!({"type":"user","message":{"role":"user","content":[
                {"type":"text","text":format!("要求{index}-{text}-结尾{index}")},
                {"type":"image","source":{"data":"IMAGE_BYTES_MUST_STAY_OUT"}}
            ]}}).to_string());
            rows.push(serde_json::json!({"type":"assistant","message":{"role":"assistant","content":text}}).to_string());
        }
        std::fs::write(&path, rows.join("\n")).unwrap();
        let supplement = "很长的补充交代".repeat(3000);
        let observations = vec!["很长的运行记录".repeat(2000)];
        let logs = vec!["log".repeat(1000)];
        let guard = SessionContextGuard::new(HudProvider::ClaudeCode);
        for locale in [InterfaceLocale::Chinese, InterfaceLocale::English] {
            let options = HandoffOptions {
                transcript_path: Some(&path),
                git_snapshot_timed_out: true,
                supplement: Some(&supplement),
                ..Default::default()
            };
            let build = || guard.build_handoff_with_options(None, None, locale, &observations, &logs, &[], &options);
            let brief = build();
            assert_eq!(brief.markdown, build().markdown);
            assert!(brief.markdown.len() <= handoff::HANDOFF_LIMIT);
            assert!(brief.markdown.contains("要求0-") && brief.markdown.contains("要求8-"));
            assert!(brief.markdown.contains(&format!("结尾8\n{}", locale.text("（原消息含截图，交接单仅含文字）", "(Original message included a screenshot; only text is included.)"))));
            assert!(!brief.markdown.contains("IMAGE_BYTES_MUST_STAY_OUT"));
            assert!(brief.warnings.is_empty());
            assert!(!brief.markdown.contains(locale.text("**状态**", "**Status**")));
            assert!(brief.markdown.contains(locale.text("**覆盖范围**", "**Coverage**")));
            assert!(brief.coverage_notes.iter().all(|s| brief.markdown.contains(s)));
            assert_eq!(brief.included_turns, brief.markdown.matches("要求").count());
            assert!(brief.coverage_notes[0].contains(&(9-brief.included_turns).to_string()));
            let excerpt = handoff::extract("claude-code", None, Some(&path), &[], matches!(locale,InterfaceLocale::English), false);
            assert!(excerpt.text.len() <= handoff::CONVERSATION_BUDGET);
        }
    }

    #[test]
    fn handoff_keeps_full_commands_when_hud_reports_truncated_targets() {
        use crate::agent_hud_projection::{RunningTool, target_for_tool};

        let mut guard = SessionContextGuard::new(HudProvider::ClaudeCode);
        let command = "cd '/repo/long workspace name' && printf first\n\tprintf    second";
        let hud_tool = ToolActivity {
            tool: RunningTool {
                name: "Bash".into(),
                target: target_for_tool("Bash", &serde_json::json!({"command": command})),
            },
            status: ToolStatus::Completed,
        };
        for hud_first in [false, true] {
            guard.recent_tools.clear();
            guard.observed_last_tool = None;
            if hud_first {
                guard.observe_last_tool(Some(&hud_tool));
            }
            guard.record_tool_result("Bash", Some(command), true, Some(0));
            if !hud_first {
                guard.observe_last_tool(Some(&hud_tool));
            }

            for locale in [InterfaceLocale::Chinese, InterfaceLocale::English] {
                let brief =
                    guard.build_handoff_brief(None, Some("/repo/long workspace name"), locale);
                assert_eq!(brief.recent_tools.len(), 1);
                assert_eq!(brief.recent_tools[0].target.as_deref(), Some(command));
                assert_eq!(brief.recent_tools[0].exit_code, Some(0));
                let steps: Vec<_> = brief
                    .markdown
                    .lines()
                    .filter(|line| line.starts_with("- `Bash`"))
                    .collect();
                assert_eq!(steps.len(), 1);
                assert!(steps[0].contains("printf first; printf second"));
                assert!(!steps[0].contains("cd "));
            }
        }

        guard.record_tool_result("Bash", Some(command), false, Some(1));
        assert_eq!(guard.recent_tools.len(), 2);

        guard.record_tool_result("Read", Some("/repo/file..."), true, None);
        guard.record_tool_result("Read", Some("/repo/filename"), true, None);
        assert_eq!(guard.recent_tools.len(), 4);
    }

    #[test]
    fn handoff_display_preserves_other_directories_and_a_useful_command_prefix() {
        let mut guard = SessionContextGuard::new(HudProvider::ClaudeCode);
        let cwd = format!("/repo/{}", "x".repeat(700));
        let command = format!("cd {cwd}\r\nprintf {}", "测试".repeat(170));
        guard.record_tool_result("Bash", Some(&command), true, None);
        guard.record_tool_result("Bash", Some("cd /repo/other && pwd"), true, None);
        let brief = guard.build_handoff_brief(None, Some(&cwd), InterfaceLocale::English);
        let mut steps = brief
            .markdown
            .lines()
            .filter(|line| line.starts_with("- `Bash`"));
        let first = steps.next().unwrap();
        assert!(first.starts_with("- `Bash` (printf 测试"));
        let (target, _) = first
            .strip_prefix("- `Bash` (")
            .unwrap()
            .split_once('…')
            .unwrap();
        assert_eq!(target.chars().count(), 320);
        assert_eq!(steps.next(), Some("- `Bash` (cd /repo/other && pwd) — ok"));
    }

    #[test]
    fn hud_projection_requires_an_enabled_cache_monitor() {
        let mut guard = SessionContextGuard::new(HudProvider::ClaudeCode);
        guard.on_context_percent(Some(90.0));
        for settings in [
            AgentOptimizerSettings {
                enabled: false,
                ..Default::default()
            },
            AgentOptimizerSettings {
                cache_monitor: false,
                ..Default::default()
            },
        ] {
            assert!(guard.project_hud(2_000.0, &settings).is_none());
        }
    }

    #[test]
    fn managed_cli_instructions_respect_recommendations_and_saved_opt_out() {
        let dir = tempfile::tempdir().unwrap();
        let text = managed_cli_instructions(dir.path(), "claude-code").unwrap();
        assert!(text.contains("mt ctx outline"));

        let cfg = ContextOptimizerConfig::for_data_root(dir.path());
        cfg.set_agent_settings(
            "claude-code",
            AgentOptimizerSettings {
                cli_tools: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(managed_cli_instructions(dir.path(), "claude-code").is_none());
        assert!(managed_cli_instructions(dir.path(), "codex").is_some());
    }

    #[test]
    fn small_cache_heat_tracks_expiry_and_warming() {
        let settings = AgentOptimizerSettings::default();
        let at = 1_000_000.;
        let mut guard = SessionContextGuard::new(HudProvider::ClaudeCode);
        let mut sample = cache_sample(at, None);
        sample.tokens.input = Some(1_000.);
        sample.tokens.cache_read_input = Some(20_000.);
        sample.tokens.cache_creation_input = None;
        guard.observe_usage(Some(sample), Some(21_000), Some(1), false);
        let soon = at + 270_000.;
        assert!(
            guard
                .card_cache_heat(soon, &settings)
                .unwrap()
                .expiring_soon
        );
        assert!(guard.can_warm_cache(soon));
        let cold = guard.card_cache_heat(at + 300_000., &settings).unwrap();
        assert_eq!(cold.cold_since_ms, Some(1_300_000));
        assert_eq!(cold.drop_reason, CacheDropReason::Expired);
        assert!(!guard.can_warm_cache(at + 300_000.));
    }

    #[test]
    fn large_cache_heat_uses_distinct_requests_and_explains_drops() {
        let settings = AgentOptimizerSettings::default();
        let at = 1_000_000.;
        let mut guard = SessionContextGuard::new(HudProvider::ClaudeCode);
        let mut sample = cache_sample(at, None);
        sample.tokens.input = Some(70_000.);
        sample.tokens.cache_read_input = Some(10_000.);
        guard.observe_usage(Some(sample), Some(LARGE_CONTEXT_TOKENS - 1), Some(1), false);
        guard.observe_usage(Some(sample), Some(LARGE_CONTEXT_TOKENS), Some(1), false);
        assert!(guard.card_cache_heat(at, &settings).is_some());

        sample.observed_at_ms = Some(at + 1_000.);
        guard.observe_usage(Some(sample), Some(104_000), Some(1), false);
        sample.tokens.output = Some(4_000.);
        guard.observe_usage(Some(sample), Some(104_000), Some(1), false);
        let cache = guard.compute_cache_status(at + 1_000.).unwrap();
        assert_eq!(cache.consecutive_low_hits, 1);
        assert_eq!(cache.new_input_tokens, Some(90_000));
        assert_eq!(cache.saved_read_percent, Some(10.));

        sample.observed_at_ms = Some(at + 2_000.);
        guard.observe_usage(Some(sample), Some(104_000), Some(1), false);
        let cache = guard.compute_cache_status(at + 2_000.).unwrap();
        assert_eq!(cache.drop_reason, CacheDropReason::PrefixAnomaly);
        assert_eq!(cache.consecutive_low_hits, 2);

        sample.observed_at_ms = Some(at + 3_000.);
        guard.observe_usage(Some(sample), Some(104_000), Some(2), false);
        assert_eq!(
            guard.compute_cache_status(at + 3_000.).unwrap().drop_reason,
            CacheDropReason::ModelOrAccountSwitched
        );
        let cold = guard.compute_cache_status(at + 305_000.).unwrap();
        assert_eq!(cold.drop_reason, CacheDropReason::Expired);
        assert_eq!(cold.expired_ago_sec, Some(302));
        assert_eq!(cold.cold_since_ms, Some(1_303_000));

        sample.observed_at_ms = Some(at + 306_000.);
        guard.observe_usage(Some(sample), Some(104_000), Some(2), false);
        let cache = guard.compute_cache_status(at + 306_000.).unwrap();
        assert!(cache.warm);
        assert_eq!(cache.drop_reason, CacheDropReason::Expired);
        assert_eq!(cache.expired_ago_sec, Some(303));
    }
}
