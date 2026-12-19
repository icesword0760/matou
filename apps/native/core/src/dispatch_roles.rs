//! Matou-local role roster and per-role execution defaults for task dispatch.
//!
//! Stored inside Matou's own `data_root/dispatch-roles.json` so it only applies
//! inside Matou-managed sessions and never modifies external foreman configs.
//! Supports freely adding, renaming, reordering and deleting roles independently
//! of the underlying CLI agent (`codex`, `dsh`, `agy`), while losslessly
//! migrating legacy v1 agent-keyed files.

use std::{
    collections::HashSet,
    fmt,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DispatchDocument {
    Handbook,
    Brief,
    Report,
    Kickoff,
    Review,
}

impl DispatchDocument {
    pub fn default_text(self) -> &'static str {
        // The installed skill and the settings editor must ship the same templates.
        match self {
            Self::Handbook => include_str!("dispatch-handbook.md"),
            Self::Brief => include_str!("../../runtime/control-assets/providers/claude-plugin/skills/agent-foreman/brief-template.md"),
            Self::Kickoff => include_str!("../../runtime/control-assets/providers/claude-plugin/skills/agent-foreman/kickoff.md"),
            Self::Review => include_str!("../../runtime/control-assets/providers/claude-plugin/skills/agent-foreman/review.md"),
            Self::Report => include_str!("../../runtime/control-assets/providers/claude-plugin/skills/agent-foreman/report-template.md"),
        }
    }

    fn filename(self) -> &'static str {
        match self {
            Self::Handbook => "dispatch-handbook.md",
            Self::Brief => "dispatch-brief-template.md",
            Self::Kickoff => "dispatch-kickoff.md",
            Self::Review => "dispatch-review.md",
            Self::Report => "dispatch-report-template.md",
        }
    }
}

pub const ROLES_FILENAME: &str = "dispatch-roles.json";
pub const BUILTIN_AGENTS: [&str; 3] = ["codex", "dsh", "agy"];
pub const ROLE_MAX_CHARS: usize = 2000;
pub const ROLE_NAME_MAX_CHARS: usize = 32;

pub const CODEX_MODELS: [&str; 5] = ["sol", "best", "astra", "terra", "luna"];
pub const CODEX_EFFORTS: [&str; 4] = ["low", "medium", "high", "xhigh"];
pub const CODEX_NATIVE_EFFORTS: [&str; 7] =
    ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
pub const CODEX_SPEEDS: [&str; 3] = ["default", "fast", "ultrafast"];

pub const DSH_PROVIDER_EFFORTS: [&str; 8] = [
    "none", "off", "minimal", "low", "medium", "high", "xhigh", "max",
];
pub const DSH_EFFORTS: [&str; 4] = ["off", "low", "high", "max"];

pub const AGY_EFFORTS: [&str; 4] = ["low", "medium", "high", "xhigh"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DispatchRoleMode {
    Auto,
    Explicit,
}

impl DispatchRoleMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Explicit => "explicit",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Auto => "按职责自动派",
            Self::Explicit => "仅点名时派",
        }
    }
}

/// Legacy v1 per-agent record, kept solely for lossless migration on load.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRoleConfig {
    pub id: String,
    pub enabled: bool,
    pub mode: DispatchRoleMode,
    pub model: String,
    pub effort: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<String>,
    pub role: String,
}

/// A user-configurable dispatch role decoupled from the underlying CLI agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchRole {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_key: Option<String>,
    pub name: String,
    pub enabled: bool,
    pub mode: DispatchRoleMode,
    pub agent: String,
    pub model: String,
    pub effort: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<String>,
    pub role: String,
}

impl DispatchRole {
    pub fn new_custom(agent: &str) -> Self {
        let id = format!("role-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let (model, effort, speed) = default_agent_params(agent);
        Self {
            id,
            preset_key: None,
            name: String::new(),
            enabled: true,
            mode: DispatchRoleMode::Auto,
            agent: agent.into(),
            model: model.into(),
            effort: effort.into(),
            speed: speed.map(str::to_owned),
            role: String::new(),
        }
    }

    pub fn preset_default_text(&self) -> Option<&'static str> {
        self.preset_key
            .as_deref()
            .map(default_preset_role_text)
            .filter(|text| !text.is_empty())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct StarterRoleTemplate {
    pub title_zh: &'static str,
    pub title_en: &'static str,
    pub name_zh: &'static str,
    pub name_en: &'static str,
    pub agent: &'static str,
    pub model: &'static str,
    pub effort: &'static str,
    pub mode: DispatchRoleMode,
    pub role: &'static str,
}

pub const STARTER_ROLE_TEMPLATES: [StarterRoleTemplate; 3] = [
    StarterRoleTemplate {
        title_zh: "快速源码调研",
        title_en: "Fast code research",
        name_zh: "快速调研",
        name_en: "research",
        agent: "codex",
        model: "luna",
        effort: "medium",
        mode: DispatchRoleMode::Auto,
        role: "只读源码检索、调用链梳理与竞品实现对比：快速给出文件行号出处、事实结论与反例，不修改业务代码，不替主会话做产品拍板。",
    },
    StarterRoleTemplate {
        title_zh: "实机界面走查",
        title_en: "Live UI walkthrough",
        name_zh: "实机走查",
        name_en: "ui-walkthrough",
        agent: "codex",
        model: "terra",
        effort: "high",
        mode: DispatchRoleMode::Auto,
        role: "启动隔离临时数据目录的开发版窗口，从真实用户入口走完键鼠、焦点、窄窗与各 Agent 状态切换，拍下实机画面并与确认稿逐项比对；不把无头单测当作界面通过。",
    },
    StarterRoleTemplate {
        title_zh: "协议与并发反例审查",
        title_en: "Protocol adversarial audit",
        name_zh: "协议反例审查",
        name_en: "protocol-audit",
        agent: "agy",
        model: "neon",
        effort: "high",
        mode: DispatchRoleMode::Explicit,
        role: "针对状态机、跨进程协议、权限与恢复逻辑做只读对抗审查：专门构造时序交错、半截写入、重启中断与异常输入反例，只交带行号证据的疑点清单。",
    },
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DispatchRolesConfig {
    pub version: u32,
    pub allow_sub_dispatch: bool,
    pub default_role: String,
    pub default_agent: String,
    #[serde(serialize_with = "crate::dispatch_config::serialize_minutes")]
    pub idle_min: f64,
    #[serde(serialize_with = "crate::dispatch_config::serialize_minutes")]
    pub max_min: f64,
    #[serde(serialize_with = "crate::dispatch_config::serialize_minutes")]
    pub ask_wait_min: f64,
    pub retries: u8,
    pub roles: Vec<DispatchRole>,
    /// Legacy v1 list; read during migration and omitted when writing v2 JSON.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<AgentRoleConfig>,
}

impl Default for DispatchRolesConfig {
    fn default() -> Self {
        Self {
            version: 2,
            allow_sub_dispatch: false,
            default_role: "dev".into(),
            default_agent: "codex".into(),
            idle_min: 10.,
            max_min: 45.,
            ask_wait_min: 10.,
            retries: 3,
            roles: default_roles(),
            agents: Vec::new(),
        }
    }
}

pub fn default_agent_params(agent: &str) -> (&'static str, &'static str, Option<&'static str>) {
    match agent {
        "codex" => ("sol", "high", Some("default")),
        "dsh" => ("deepseek-flash", "high", None),
        "agy" => ("gemini-pro-orchestrator", "high", None),
        _ => ("sol", "high", None),
    }
}

fn legacy_default_role_text(agent_id: &str) -> &'static str {
    match agent_id {
        "codex" => {
            "方案定好后的一切落地：细节设计、编码与测试、重构、源码阅读与调研、图片/媒体生成、数据处理与打包；电脑界面操作（含 Blender）自动派 terra 最新版子代理完成。"
        }
        "dsh" => {
            "前端 UI 设计与界面代码实现：页面和组件的视觉设计、布局、样式、交互外观，以及将其落地为前端界面代码。"
        }
        "agy" => {
            "用户点名时接手落地执行：编码、调研与复杂任务执行（Orchestrator 可自派子代理并行推进；额度耗尽或型号不可用时直接停下汇报，不自动换人）。"
        }
        _ => "",
    }
}

pub fn default_preset_role_text(preset_key: &str) -> &'static str {
    match preset_key {
        "dev" | "codex" => {
            "方案定好后的后端、架构与功能落地：细节设计、编码与测试、重构、源码阅读与调研、数据处理与打包；涉及点击软件界面或操作桌面时，按运行说明派界面操作子代理完成；原定方案现场受阻时带证据回报发起方拍板，不替用户改产品交互或验收口径。"
        }
        "ui" | "dsh" => {
            "前端与原生界面的视觉设计与实现：页面与组件的布局、样式、交互状态与 1:1 确认稿还原。须完整阅读设计稿结构与样式并核对真实渲染画面，保留既有未变更的控件与交互，不把内部工程术语写成界面文案。"
        }
        "review" => {
            "仅在复杂逻辑/协议改动、多端对齐或界面交互交付时按需派发（简单小改动不派）；只读审查，不直接改业务代码。对照用户原话、确认稿与真实运行产物挑刺：逻辑改动专查边界反例与存量回归；界面与多端改动不看原执行者自测报告，站普通用户视角逐端核对画面一致性、既有功能完整性与文案可读性。"
        }
        "agy" => {
            "用户点名时接手复杂调研、跨模块攻坚或独立第二视角复核（选 Orchestrator 模型时可自派内部子代理并行推进；额度耗尽或型号不可用时直接停下汇报，不自动换人）。"
        }
        _ => "",
    }
}

fn is_legacy_default_role_text(agent_id: &str, text: &str) -> bool {
    if text == legacy_default_role_text(agent_id) {
        return true;
    }
    agent_id == "codex"
        && text
            == "方案定好后的一切落地：细节设计、编码与测试、重构、源码阅读与调研、图片/媒体生成、数据处理与打包；电脑界面操作（含 Blender）自动派 terra 最新版子代理完成；原定方案现场受阻时带证据回报发起方拍板，不替用户改产品交互或验收口径。"
}
pub fn default_role_text(key: &str) -> &'static str {
    default_preset_role_text(key)
}

pub fn default_roles() -> Vec<DispatchRole> {
    vec![
        DispatchRole {
            id: "dev".into(),
            preset_key: Some("dev".into()),
            name: "主力开发".into(),
            enabled: true,
            mode: DispatchRoleMode::Auto,
            agent: "codex".into(),
            model: "sol".into(),
            effort: "high".into(),
            speed: Some("default".into()),
            role: default_preset_role_text("dev").into(),
        },
        DispatchRole {
            id: "ui".into(),
            preset_key: Some("ui".into()),
            name: "界面设计".into(),
            enabled: true,
            mode: DispatchRoleMode::Auto,
            agent: "dsh".into(),
            model: "deepseek-flash".into(),
            effort: "high".into(),
            speed: None,
            role: default_preset_role_text("ui").into(),
        },
        DispatchRole {
            id: "review".into(),
            preset_key: Some("review".into()),
            name: "独立审核".into(),
            enabled: true,
            mode: DispatchRoleMode::Auto,
            agent: "codex".into(),
            model: "astra".into(),
            effort: "high".into(),
            speed: Some("default".into()),
            role: default_preset_role_text("review").into(),
        },
        DispatchRole {
            id: "agy".into(),
            preset_key: Some("agy".into()),
            name: "点名攻坚".into(),
            enabled: true,
            mode: DispatchRoleMode::Explicit,
            agent: "agy".into(),
            model: "gemini-pro-orchestrator".into(),
            effort: "high".into(),
            speed: None,
            role: default_preset_role_text("agy").into(),
        },
    ]
}

pub fn agent_display_name(id: &str) -> &str {
    match id {
        "codex" => "Codex",
        "dsh" => "DSH",
        "agy" => "Antigravity（反重力）",
        "claude" => "Claude Code",
        other => other,
    }
}

pub fn model_options(id: &str) -> &'static [(&'static str, &'static str)] {
    match id {
        "codex" => &[
            ("sol", "sol（主力最新版）"),
            ("best", "best（跨系列最高）"),
            ("astra", "astra（前沿）"),
            ("terra", "terra（均衡）"),
            ("luna", "luna（快速）"),
        ],
        "dsh" => &[
            ("deepseek-flash", "deepseek-flash（默认）"),
            ("deepseek-v4-pro", "deepseek-v4-pro"),
        ],
        "agy" => &[
            ("gemini-pro-orchestrator", "Orchestrator（默认）"),
            ("neon", "neon（系列最新）"),
            ("hydrogen", "hydrogen（系列最新）"),
            ("argon", "argon（系列最新）"),
            ("carbon", "carbon（系列最新）"),
        ],
        _ => &[],
    }
}

pub fn speed_options(id: &str) -> &'static [(&'static str, &'static str)] {
    match id {
        "codex" => &[("default", "标准"), ("fast", "快速"), ("ultrafast", "超快")],
        _ => &[],
    }
}

pub fn effort_is_fixed(id: &str, model: &str) -> bool {
    id == "agy" && model.to_ascii_lowercase().contains("orchestrator")
}

pub fn valid_role_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= ROLE_NAME_MAX_CHARS
        && !trimmed
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '\'' | '"' | '`' | '/' | '\\' | '\0'))
}

fn valid_model(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty() && trimmed.len() <= 128 && !trimmed.chars().any(char::is_whitespace)
}

fn valid_effort(id: &str, value: &str) -> bool {
    match id {
        "codex" => CODEX_NATIVE_EFFORTS.contains(&value),
        "dsh" => DSH_PROVIDER_EFFORTS.contains(&value),
        "agy" => AGY_EFFORTS.contains(&value),
        _ => !value.is_empty(),
    }
}

pub fn normalize_codex_speed(value: &str) -> Option<&'static str> {
    if value == "priority" {
        return Some("fast");
    }
    CODEX_SPEEDS.into_iter().find(|speed| *speed == value)
}

fn migrate_v1_agents(input: &DispatchRolesConfig) -> (Vec<DispatchRole>, String) {
    let mut roles = Vec::with_capacity(4);
    let legacy_map = [
        ("codex", "dev", "主力开发"),
        ("dsh", "ui", "界面设计"),
        ("agy", "agy", "点名攻坚"),
    ];
    let codex_enabled = input
        .agents
        .iter()
        .find(|a| a.id == "codex")
        .map_or(true, |a| a.enabled);

    for (agent_id, role_id, role_name) in legacy_map {
        let (def_model, def_effort, def_speed) = default_agent_params(agent_id);
        let default_mode = if agent_id == "agy" {
            DispatchRoleMode::Explicit
        } else {
            DispatchRoleMode::Auto
        };
        if let Some(existing) = input.agents.iter().find(|a| a.id == agent_id) {
            let model = if valid_model(&existing.model) {
                existing.model.trim().to_owned()
            } else {
                def_model.into()
            };
            let effort = if valid_effort(agent_id, &existing.effort) {
                existing.effort.clone()
            } else {
                def_effort.into()
            };
            let speed = if agent_id == "codex" {
                let speed = existing.speed.as_deref().and_then(normalize_codex_speed);
                Some(speed.unwrap_or("default").to_owned())
            } else {
                None
            };
            let trimmed_role = existing.role.trim().replace("\r\n", "\n");
            let role = if trimmed_role.is_empty()
                || is_legacy_default_role_text(agent_id, &trimmed_role)
            {
                default_preset_role_text(role_id).into()
            } else {
                trimmed_role
            };
            roles.push(DispatchRole {
                id: role_id.into(),
                preset_key: Some(role_id.into()),
                name: role_name.into(),
                enabled: existing.enabled,
                mode: existing.mode,
                agent: agent_id.into(),
                model,
                effort,
                speed,
                role,
            });
        } else {
            roles.push(DispatchRole {
                id: role_id.into(),
                preset_key: Some(role_id.into()),
                name: role_name.into(),
                enabled: true,
                mode: default_mode,
                agent: agent_id.into(),
                model: def_model.into(),
                effort: def_effort.into(),
                speed: def_speed.map(str::to_owned),
                role: default_preset_role_text(role_id).into(),
            });
        }
        // Place the new preset review role right after UI design.
        // Only enable it automatically when Codex was enabled in v1, so an agent
        // the user explicitly disabled in v1 never turns back on silently.
        if agent_id == "dsh" {
            roles.push(DispatchRole {
                id: "review".into(),
                preset_key: Some("review".into()),
                name: "独立审核".into(),
                enabled: codex_enabled,
                mode: DispatchRoleMode::Auto,
                agent: "codex".into(),
                model: "astra".into(),
                effort: "high".into(),
                speed: Some("default".into()),
                role: default_preset_role_text("review").into(),
            });
        }
    }

    let default_role = match input.default_agent.as_str() {
        "dsh" => "ui",
        "agy" => "agy",
        _ => "dev",
    }
    .to_owned();
    (roles, default_role)
}

fn normalize_role(role: DispatchRole, used_ids: &mut HashSet<String>) -> DispatchRole {
    let agent = if BUILTIN_AGENTS.contains(&role.agent.as_str()) {
        role.agent
    } else {
        "codex".into()
    };
    let (def_model, def_effort, _) = default_agent_params(&agent);
    let model = if valid_model(&role.model) {
        role.model.trim().to_owned()
    } else {
        def_model.into()
    };
    let effort = if valid_effort(&agent, &role.effort) {
        role.effort
    } else {
        def_effort.into()
    };
    let speed = if agent == "codex" {
        let speed = role.speed.as_deref().and_then(normalize_codex_speed);
        Some(speed.unwrap_or("default").to_owned())
    } else {
        None
    };
    let mut id = role.id.trim().to_owned();
    if id.is_empty() || !used_ids.insert(id.clone()) {
        id = format!("role-{}", &Uuid::new_v4().simple().to_string()[..8]);
        used_ids.insert(id.clone());
    }
    let name = role.name.trim().to_owned();
    let text = role.role.trim().replace("\r\n", "\n");
    let text = if text.is_empty() {
        role.preset_key
            .as_deref()
            .map(default_preset_role_text)
            .unwrap_or("")
            .to_owned()
    } else {
        text
    };
    DispatchRole {
        id,
        preset_key: role.preset_key.filter(|k| !k.trim().is_empty()),
        name,
        enabled: role.enabled,
        mode: role.mode,
        agent,
        model,
        effort,
        speed,
        role: text,
    }
}

fn normalize_config(mut input: DispatchRolesConfig) -> DispatchRolesConfig {
    let is_legacy_v1 = input.version == 1 || (input.roles.is_empty() && !input.agents.is_empty());
    if is_legacy_v1 {
        let (migrated_roles, default_role) = migrate_v1_agents(&input);
        input.roles = migrated_roles;
        input.default_role = default_role;
    } else if input.roles.is_empty() {
        input.roles = default_roles();
    } else {
        let mut used_ids = HashSet::new();
        input.roles = input
            .roles
            .into_iter()
            .map(|role| normalize_role(role, &mut used_ids))
            .collect();
    }
    input.version = 2;
    input.allow_sub_dispatch = false;
    input.agents.clear();
    input
}

impl DispatchRolesConfig {
    /// Parse either v1 (`agents`) or v2 (`roles`) JSON into a normalized v2 config.
    pub fn parse_json(content: &str) -> Option<Self> {
        let raw: serde_json::Value = serde_json::from_str(content).ok()?;
        let version = raw["version"].as_u64()?;
        if version != 1 && version != 2 {
            return None;
        }
        let parsed: Self = serde_json::from_value(raw).ok()?;
        let mut config = normalize_config(parsed);
        config.normalize_default_role();
        let defaults = Self::default();
        if !(1. ..=60.).contains(&config.idle_min) {
            config.idle_min = defaults.idle_min;
        }
        if !(5. ..=180.).contains(&config.max_min) {
            config.max_min = defaults.max_min;
        }
        if !(1. ..=60.).contains(&config.ask_wait_min) {
            config.ask_wait_min = defaults.ask_wait_min;
        }
        if config.retries > 5 {
            config.retries = defaults.retries;
        }
        Some(config)
    }

    pub fn normalize_default_role(&mut self) {
        if let Some(role) = self
            .roles
            .iter_mut()
            .find(|r| r.enabled && r.id == self.default_role && BUILTIN_AGENTS.contains(&r.agent.as_str()))
        {
            role.mode = DispatchRoleMode::Auto;
            self.default_agent.clone_from(&role.agent);
        } else if let Some(role) = self
            .roles
            .iter_mut()
            .find(|r| r.enabled && BUILTIN_AGENTS.contains(&r.agent.as_str()))
        {
            self.default_role.clone_from(&role.id);
            self.default_agent.clone_from(&role.agent);
            role.mode = DispatchRoleMode::Auto;
        }
    }

    /// Kept for callers that set `default_agent` before normalizing.
    pub fn normalize_default_agent(&mut self) {
        if !self.default_agent.is_empty()
            && !self
                .roles
                .iter()
                .any(|r| r.enabled && r.id == self.default_role && r.agent == self.default_agent)
            && let Some(role) = self
                .roles
                .iter()
                .find(|r| r.enabled && r.agent == self.default_agent)
        {
            self.default_role.clone_from(&role.id);
        }
        self.normalize_default_role();
    }

    /// True if at least one enabled role uses the given underlying agent CLI.
    pub fn enabled(&self, agent: &str) -> bool {
        self.roles
            .iter()
            .any(|role| role.agent == agent && role.enabled)
    }

    pub fn default_role_config(&self) -> Option<&DispatchRole> {
        self.roles
            .iter()
            .find(|r| r.enabled && r.id == self.default_role)
            .or_else(|| self.roles.iter().find(|r| r.enabled))
    }

    /// Look up a role by its exact `id` or `name` (case-insensitive).
    pub fn find_role(&self, query: &str) -> Option<&DispatchRole> {
        let q = query.trim();
        if q.is_empty() {
            return None;
        }
        self.roles
            .iter()
            .find(|r| r.id.eq_ignore_ascii_case(q) || r.name.eq_ignore_ascii_case(q))
    }

    /// Resolve a legacy `--agent <codex|dsh|agy>` call to the best matching enabled role.
    pub fn find_role_for_agent(&self, agent: &str) -> Option<&DispatchRole> {
        if let Some(default_role) = self.default_role_config()
            && default_role.agent == agent
        {
            return Some(default_role);
        }
        self.roles
            .iter()
            .find(|r| r.enabled && r.agent == agent && r.mode == DispatchRoleMode::Auto)
            .or_else(|| self.roles.iter().find(|r| r.enabled && r.agent == agent))
    }
}

pub fn agy_effort_suffix(model: &str) -> Option<&str> {
    model
        .rsplit_once('-')
        .map(|(_, suffix)| suffix)
        .filter(|suffix| AGY_EFFORTS.contains(suffix))
}

fn role_specs(role: &DispatchRole) -> Vec<String> {
    let mut specs = vec![
        format!("工具: {}", agent_display_name(&role.agent)),
        format!("模型: {}", role.model),
    ];
    if effort_is_fixed(&role.agent, &role.model) {
        specs.push("无推理档位".into());
    } else {
        let effort = if role.agent == "agy" {
            agy_effort_suffix(&role.model).unwrap_or(&role.effort)
        } else {
            &role.effort
        };
        specs.push(format!("推理: {effort}"));
    }
    if role.agent == "codex" {
        let speed = role.speed.as_deref().and_then(normalize_codex_speed);
        if let Some((_, label)) = speed_options("codex")
            .iter()
            .find(|(value, _)| *value != "default" && speed == Some(*value))
        {
            specs.push(format!("速度: {label}"));
        }
    }
    specs
}

fn bounded_role_text(role: &DispatchRole) -> String {
    let raw = if role.role.trim().is_empty() {
        role.preset_default_text().unwrap_or("按岗位名称执行。")
    } else {
        role.role.trim()
    }
    .replace("\r\n", "\n");
    let end = raw
        .char_indices()
        .nth(ROLE_MAX_CHARS)
        .map_or(raw.len(), |(index, _)| index);
    raw[..end].to_owned()
}

pub fn format_roles_markdown(config: &DispatchRolesConfig) -> String {
    let mut lines = vec![
        "## 当前派活岗位配置（以用户在 Matou 设置页保存为准）".to_owned(),
        String::new(),
    ];
    if let Some(fallback) = config.default_role_config() {
        lines.push(format!(
            "- **默认兜底岗位**：{}（{}）",
            fallback.name,
            agent_display_name(&fallback.agent)
        ));
    }
    for role in config.roles.iter().filter(|role| role.enabled) {
        let tag = if role.id == config.default_role {
            "默认兜底主力"
        } else {
            role.mode.label_zh()
        };
        let specs = role_specs(role);
        let body = bounded_role_text(role).replace('\n', "\n  ");
        lines.push(format!(
            "- **{}**（`--role {}` | {tag} | {}）：{body}",
            role.name,
            role.name,
            specs.join(" · ")
        ));
    }
    let disabled = config
        .roles
        .iter()
        .filter(|r| !r.enabled)
        .map(|r| r.name.as_str())
        .collect::<Vec<_>>();
    if !disabled.is_empty() {
        lines.push(format!("- **已停用岗位（禁止派发）**：{}", disabled.join("、")));
    }
    lines.push("- **二次转包策略**：已关闭（所有协作者禁止二次转包，只允许顶层主会话派活；Orchestrator 模型内部自带的并行子代理不受影响）".into());
    lines.push("- 派活时用 `mt-foreman start <任务名> --role <岗位名> --cd <目录>`，不要显式传 `--speed`、`--model` 或 `--effort`；这些配置与岗位职责由 `mt-foreman` 按所选岗位自动带入。".into());
    lines.join("\n")
}

/// The exact role block injected into the worker's prompt and shown in Settings preview.
pub fn format_worker_role_section(
    role_name: &str,
    agent: &str,
    model: &str,
    effort: Option<&str>,
    role_text: &str,
) -> String {
    let name = role_name.trim();
    let text = role_text.trim();
    if name.is_empty() && text.is_empty() {
        return String::new();
    }
    let mut parts = vec![agent_display_name(agent).to_owned()];
    if !model.trim().is_empty() {
        parts.push(model.trim().to_owned());
    }
    if let Some(effort) = effort.filter(|e| !e.trim().is_empty() && !effort_is_fixed(agent, model)) {
        parts.push(effort.to_owned());
    }
    let mut out = format!(
        "## 本轮担任岗位：{}（由 {} 执行）\n",
        if name.is_empty() { "协作者" } else { name },
        parts.join(" · ")
    );
    if !text.is_empty() {
        out.push_str(&format!("- 岗位职责与准则：{}\n", text.replace("\r\n", "\n")));
    }
    out
}

pub fn format_worker_role_preview(role: &DispatchRole) -> String {
    let effort = if effort_is_fixed(&role.agent, &role.model) {
        None
    } else if role.agent == "agy" {
        Some(agy_effort_suffix(&role.model).unwrap_or(&role.effort))
    } else {
        Some(role.effort.as_str())
    };
    let text = bounded_role_text(role);
    let mut out = format_worker_role_section(&role.name, &role.agent, &role.model, effort, &text);
    out.push_str("- 你是协作者，与发起方是并肩同事，共同对用户的原始意图负责。\n");
    out.push_str("- 有分歧先用 ask 讨论，双方都以用户原始意图为准；答复后仍有实质分歧，暂停争议项并标明「请升级给用户」。\n");
    out
}

fn has_enabled_role(config: &DispatchRolesConfig) -> bool {
    config
        .roles
        .iter()
        .any(|r| r.enabled && BUILTIN_AGENTS.contains(&r.agent.as_str()))
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DispatchRolesSnapshot {
    pub exists: bool,
    pub path: PathBuf,
    pub config: DispatchRolesConfig,
}

#[derive(Debug)]
pub enum DispatchRolesError {
    NoEnabledAgent,
    InvalidRange(&'static str, &'static str),
    InvalidRoleName(String),
    DuplicateRoleName(String),
    InvalidRoleAgent(String),
    RoleTooLong(String),
    Io(io::Error),
}

impl fmt::Display for DispatchRolesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoEnabledAgent => write!(f, "至少保留一个启用的岗位"),
            Self::InvalidRange(field, range) => write!(f, "{field}必须在 {range} 范围内"),
            Self::InvalidRoleName(name) if name.trim().is_empty() => write!(f, "岗位名称不能为空"),
            Self::InvalidRoleName(name) => write!(
                f,
                "岗位名称「{name}」不能含空格、引号或斜杠，且不超过 {ROLE_NAME_MAX_CHARS} 字"
            ),
            Self::DuplicateRoleName(name) => write!(f, "岗位名称「{name}」重复，请区分命名"),
            Self::InvalidRoleAgent(agent) => write!(f, "不支持的执行工具：{agent}"),
            Self::RoleTooLong(label) => write!(f, "「{label}」的职责文案最多 {ROLE_MAX_CHARS} 字"),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for DispatchRolesError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for DispatchRolesError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Clone, Debug)]
pub struct DispatchRolesStore {
    path: PathBuf,
}

impl DispatchRolesStore {
    pub fn for_data_root(data_root: &Path) -> Self {
        Self {
            path: data_root.join(ROLES_FILENAME),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn document(&self, kind: DispatchDocument) -> io::Result<String> {
        match fs::read_to_string(self.path.with_file_name(kind.filename())) {
            Ok(text) if !text.trim().is_empty() => Ok(text),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Empty dispatch document",
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(kind.default_text().into()),
            Err(e) => Err(e),
        }
    }

    pub fn save_document(&self, kind: DispatchDocument, text: &str) -> io::Result<()> {
        let path = self.path.with_file_name(kind.filename());
        if text.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Empty dispatch document",
            ));
        }
        if text == kind.default_text() {
            return match fs::remove_file(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                result => result,
            };
        }
        write_dispatch_file(&path, text)
    }

    pub fn snapshot(&self) -> io::Result<DispatchRolesSnapshot> {
        let fallback = DispatchRolesSnapshot {
            exists: false,
            path: self.path.clone(),
            config: DispatchRolesConfig::default(),
        };
        let content = match fs::read_to_string(&self.path) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(fallback),
            Err(error) => return Err(error),
        };
        let Some(config) = DispatchRolesConfig::parse_json(&content) else {
            return Ok(fallback);
        };
        Ok(DispatchRolesSnapshot {
            exists: true,
            path: self.path.clone(),
            config,
        })
    }

    pub fn save(
        &self,
        config: DispatchRolesConfig,
    ) -> Result<DispatchRolesSnapshot, DispatchRolesError> {
        for (valid, field, range) in [
            ((1. ..=60.).contains(&config.idle_min), "没动静判卡", "1–60"),
            ((5. ..=180.).contains(&config.max_min), "单轮最长", "5–180"),
            ((1. ..=60.).contains(&config.ask_wait_min), "等回答", "1–60"),
            (config.retries <= 5, "重试次数", "0–5"),
        ] {
            if !valid {
                return Err(DispatchRolesError::InvalidRange(field, range));
            }
        }
        let is_legacy = config.version == 1 || (config.roles.is_empty() && !config.agents.is_empty());
        if !is_legacy {
            let mut seen_names = HashSet::new();
            for role in &config.roles {
                if !valid_role_name(&role.name) {
                    return Err(DispatchRolesError::InvalidRoleName(role.name.clone()));
                }
                let lower = role.name.trim().to_lowercase();
                if !seen_names.insert(lower) {
                    return Err(DispatchRolesError::DuplicateRoleName(
                        role.name.trim().to_owned(),
                    ));
                }
                if !BUILTIN_AGENTS.contains(&role.agent.as_str()) {
                    return Err(DispatchRolesError::InvalidRoleAgent(role.agent.clone()));
                }
                if role.role.replace("\r\n", "\n").chars().count() > ROLE_MAX_CHARS {
                    return Err(DispatchRolesError::RoleTooLong(role.name.trim().to_owned()));
                }
            }
        } else if let Some(agent) = config
            .agents
            .iter()
            .find(|a| a.role.replace("\r\n", "\n").chars().count() > ROLE_MAX_CHARS)
        {
            return Err(DispatchRolesError::RoleTooLong(
                agent_display_name(&agent.id).to_owned(),
            ));
        }

        let mut normalized = normalize_config(config);
        if !has_enabled_role(&normalized) {
            return Err(DispatchRolesError::NoEnabledAgent);
        }
        normalized.normalize_default_role();
        write_dispatch_json(&self.path, &normalized)?;
        Ok(DispatchRolesSnapshot {
            exists: true,
            path: self.path.clone(),
            config: normalized,
        })
    }
}

pub(crate) fn write_dispatch_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let body = format!("{}\n", serde_json::to_string_pretty(value)?);
    write_dispatch_file(path, &body)
}

fn write_dispatch_file(path: &Path, body: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(body.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn default_snapshot_contains_four_presets_including_review() {
        let root = tempfile::tempdir().unwrap();
        let store = DispatchRolesStore::for_data_root(root.path());
        let initial = store.snapshot().unwrap();
        assert!(!initial.exists);
        assert_eq!(initial.config.version, 2);
        assert_eq!(initial.config.default_role, "dev");
        assert_eq!(initial.config.default_agent, "codex");
        assert_eq!(initial.config.roles.len(), 4);
        assert_eq!(initial.config.roles[0].name, "主力开发");
        assert_eq!(initial.config.roles[1].name, "界面设计");
        assert_eq!(initial.config.roles[2].name, "独立审核");
        assert_eq!(initial.config.roles[3].name, "点名攻坚");
        assert!(!initial.config.allow_sub_dispatch);
    }

    #[test]
    fn supports_adding_reordering_deleting_custom_roles_on_same_agent() {
        let root = tempfile::tempdir().unwrap();
        let store = DispatchRolesStore::for_data_root(root.path());
        let mut config = DispatchRolesConfig::default();
        let mut research = DispatchRole::new_custom("codex");
        research.name = "快速调研".into();
        research.model = "luna".into();
        research.effort = "medium".into();
        research.speed = Some("fast".into());
        research.role = "只读源码检索与竞品核对。".into();
        config.roles.push(research);
        // Deleting a built-in preset stays deleted after save & reload.
        config.roles.retain(|r| r.id != "agy");

        let saved = store.save(config).unwrap();
        assert_eq!(saved.config.version, 2);
        assert!(saved.config.agents.is_empty());
        assert_eq!(saved.config.roles.len(), 4);
        assert!(saved.config.find_role("快速调研").is_some());
        assert!(saved.config.find_role("点名攻坚").is_none());

        let reloaded = store.snapshot().unwrap();
        assert_eq!(reloaded.config.roles.len(), 4);
        let md = format_roles_markdown(&reloaded.config);
        assert!(md.contains("--role 快速调研"));
        assert!(md.contains("--role 独立审核"));
        assert!(!md.contains("点名攻坚"));
    }

    #[test]
    fn migrates_legacy_v1_config_losslessly_and_respects_disabled_agents() {
        let root = tempfile::tempdir().unwrap();
        let store = DispatchRolesStore::for_data_root(root.path());
        let legacy = json!({
            "version": 1,
            "allowSubDispatch": true,
            "defaultAgent": "dsh",
            "idleMin": 12,
            "maxMin": 90,
            "askWaitMin": 15,
            "retries": 2,
            "agents": [
                {
                    "id": "codex",
                    "enabled": false,
                    "mode": "auto",
                    "model": "best",
                    "effort": "medium",
                    "speed": "fast",
                    "role": "我的自定义 Codex 职责"
                },
                {
                    "id": "dsh",
                    "enabled": true,
                    "mode": "auto",
                    "model": "deepseek-v4-pro",
                    "effort": "max",
                    "role": "前端 UI 设计与界面代码实现：页面和组件的视觉设计、布局、样式、交互外观，以及将其落地为前端界面代码。"
                },
                {
                    "id": "agy",
                    "enabled": true,
                    "mode": "explicit",
                    "model": "neon",
                    "effort": "medium",
                    "role": "我的反重力职责"
                }
            ]
        });
        fs::write(store.path(), serde_json::to_string_pretty(&legacy).unwrap()).unwrap();

        let snap = store.snapshot().unwrap();
        assert!(snap.exists);
        let cfg = snap.config;
        assert_eq!(cfg.version, 2);
        assert!(!cfg.allow_sub_dispatch);
        assert_eq!(cfg.default_role, "ui");
        assert_eq!(cfg.default_agent, "dsh");
        assert_eq!((cfg.idle_min, cfg.max_min, cfg.ask_wait_min, cfg.retries), (12., 90., 15., 2));
        // Codex was disabled in v1, so both dev and preset review stay disabled.
        assert!(!cfg.enabled("codex"));
        assert_eq!(cfg.find_role("dev").unwrap().role, "我的自定义 Codex 职责");
        assert_eq!(cfg.find_role("dev").unwrap().model, "best");
        // Unmodified legacy DSH role text upgrades smoothly to the new UI preset text.
        assert_eq!(cfg.find_role("ui").unwrap().role, default_preset_role_text("ui"));
        assert_eq!(cfg.find_role("ui").unwrap().model, "deepseek-v4-pro");
        assert_eq!(cfg.find_role("agy").unwrap().role, "我的反重力职责");
    }

    #[test]
    fn rejects_invalid_duplicate_or_empty_role_names_and_zero_enabled_roles() {
        let root = tempfile::tempdir().unwrap();
        let store = DispatchRolesStore::for_data_root(root.path());

        let mut dup = DispatchRolesConfig::default();
        dup.roles[1].name = "主力开发".into();
        assert!(matches!(
            store.save(dup),
            Err(DispatchRolesError::DuplicateRoleName(_))
        ));

        let mut bad_space = DispatchRolesConfig::default();
        bad_space.roles[0].name = "主力 开发".into();
        assert!(matches!(
            store.save(bad_space),
            Err(DispatchRolesError::InvalidRoleName(_))
        ));

        let mut none_enabled = DispatchRolesConfig::default();
        for role in &mut none_enabled.roles {
            role.enabled = false;
        }
        assert!(matches!(
            store.save(none_enabled),
            Err(DispatchRolesError::NoEnabledAgent)
        ));
    }

    #[test]
    fn worker_role_section_formats_name_specs_and_shared_text() {
        let role = &DispatchRolesConfig::default().roles[2];
        let section = format_worker_role_preview(role);
        assert!(section.contains("## 本轮担任岗位：独立审核（由 Codex · astra · high 执行）"));
        assert!(section.contains("只读审查，不直接改业务代码"));
    }

    #[test]
    fn documents_default_save_and_reset_to_built_in() {
        let root = tempfile::tempdir().unwrap();
        let store = DispatchRolesStore::for_data_root(root.path());
        assert_eq!(
            store.document(DispatchDocument::Handbook).unwrap(),
            DispatchDocument::Handbook.default_text()
        );
        store
            .save_document(DispatchDocument::Handbook, "自定义手册")
            .unwrap();
        assert_eq!(
            store.document(DispatchDocument::Handbook).unwrap(),
            "自定义手册"
        );
        // Saving the default text removes the override file.
        store
            .save_document(
                DispatchDocument::Handbook,
                DispatchDocument::Handbook.default_text(),
            )
            .unwrap();
        assert!(!root.path().join("dispatch-handbook.md").exists());
    }
}
