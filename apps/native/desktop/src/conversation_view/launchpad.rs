use std::{path::{Path, PathBuf}, rc::Rc};

use gpui::{prelude::*, *};
use matou_native_runtime::conversation::ProviderId;

use crate::{
    conversation_style::ConversationStyle,
    provider_brand::ProviderBrand,
};

use super::ConversationView;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchpadDirEntry {
    pub label: String,
    pub badge: String,
    pub path: PathBuf,
    pub is_worktree: bool,
}

#[derive(Clone, Debug)]
pub enum LaunchpadAction {
    SelectAgent {
        target_kind: String,
        draft_text: String,
    },
    SetPrimaryAgent(String),
    SelectDirectory {
        target_cwd: PathBuf,
        draft_text: String,
    },
    ConvertToPlainShell,
    StartFreshInSameDir,
}

pub type LaunchpadCallback = Rc<dyn Fn(LaunchpadAction, &mut App)>;

#[derive(Clone, Debug)]
pub struct LaunchpadState {
    pub enabled: bool,
    pub primary_kind: String,
    pub current_cwd: Option<PathBuf>,
    pub current_dir_badge: String,
    pub dir_entries: Vec<LaunchpadDirEntry>,
    pub dir_menu_open: bool,
}

impl Default for LaunchpadState {
    fn default() -> Self {
        Self {
            enabled: false,
            primary_kind: "codex".into(),
            current_cwd: None,
            current_dir_badge: String::new(),
            dir_entries: Vec::new(),
            dir_menu_open: false,
        }
    }
}

struct AgentOption {
    kind: &'static str,
    provider_id: ProviderId,
    name: &'static str,
    brand: ProviderBrand,
    default_zh: &'static str,
    default_en: &'static str,
    shortcut_mac: &'static str,
    shortcut_win: &'static str,
}

const AGENT_OPTIONS: [AgentOption; 4] = [
    AgentOption {
        kind: "codex",
        provider_id: ProviderId::Codex,
        name: "Codex",
        brand: ProviderBrand::OpenAi,
        default_zh: "OpenAI Codex · 多档深度推理",
        default_en: "OpenAI Codex · Multi-level reasoning",
        shortcut_mac: "⌥1",
        shortcut_win: "Alt+1",
    },
    AgentOption {
        kind: "claude-code",
        provider_id: ProviderId::Claude,
        name: "Claude Code",
        brand: ProviderBrand::Claude,
        default_zh: "Anthropic Claude · 代码与架构",
        default_en: "Anthropic Claude · Coding & design",
        shortcut_mac: "⌥2",
        shortcut_win: "Alt+2",
    },
    AgentOption {
        kind: "antigravity",
        provider_id: ProviderId::Antigravity,
        name: "Antigravity",
        brand: ProviderBrand::Antigravity,
        default_zh: "Antigravity · 多模态网关",
        default_en: "Antigravity · Multimodal gateway",
        shortcut_mac: "⌥3",
        shortcut_win: "Alt+3",
    },
    AgentOption {
        kind: "dsh",
        provider_id: ProviderId::Dsh,
        name: "DSH",
        brand: ProviderBrand::DeepSeek,
        default_zh: "DeepSeek · 高速直连",
        default_en: "DeepSeek · Fast direct",
        shortcut_mac: "⌥4",
        shortcut_win: "Alt+4",
    },
];

/// Parse `@codex `, `@claude `, `@cc `, `@agy `, `@antigravity `, `@dsh ` (or `/` equivalents)
/// at the start of an empty-card draft right when a trailing ASCII space is typed.
pub fn parse_agent_prefix_shortcut(text: &str) -> Option<(usize, &'static str)> {
    let bytes = text.as_bytes();
    let first = *bytes.first()?;
    if first != b'@' && first != b'/' {
        return None;
    }
    let space_idx = text.find(' ')?;
    if space_idx <= 1 {
        return None;
    }
    let token = &text[1..space_idx];
    let target = if token.eq_ignore_ascii_case("codex") {
        "codex"
    } else if token.eq_ignore_ascii_case("claude")
        || token.eq_ignore_ascii_case("claude-code")
        || token.eq_ignore_ascii_case("cc")
    {
        "claude-code"
    } else if token.eq_ignore_ascii_case("agy") || token.eq_ignore_ascii_case("antigravity") {
        "antigravity"
    } else if token.eq_ignore_ascii_case("dsh") || token.eq_ignore_ascii_case("deepseek") {
        "dsh"
    } else {
        return None;
    };
    Some((space_idx + 1, target))
}

pub fn agent_kind_for_alt_digit(key: &str) -> Option<&'static str> {
    match key {
        "1" | "¡" => Some("codex"),
        "2" | "™" => Some("claude-code"),
        "3" | "£" => Some("antigravity"),
        "4" | "¢" => Some("dsh"),
        _ => None,
    }
}

pub fn collect_workspace_directories(
    workspace_root: Option<&Path>,
    current_cwd: Option<&Path>,
    current_branch: Option<&str>,
    known_worktrees: &[(String, PathBuf)],
    is_english: bool,
) -> (String, Vec<LaunchpadDirEntry>) {
    let mut entries = Vec::new();
    let mut seen = Vec::<PathBuf>::new();
    fn push_unique(
        entries: &mut Vec<LaunchpadDirEntry>,
        seen: &mut Vec<PathBuf>,
        entry: LaunchpadDirEntry,
    ) {
        if !seen.iter().any(|existing| existing == &entry.path) {
            seen.push(entry.path.clone());
            entries.push(entry);
        }
    }

    if let Some(root) = workspace_root.filter(|p| p.is_dir()) {
        let root_name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.display().to_string());
        let root_badge = current_branch
            .filter(|b| !b.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| root_name.clone());
        let root_label = if is_english {
            format!("{root_name} (workspace root)")
        } else {
            format!("{root_name}（项目根目录）")
        };
        push_unique(
            &mut entries,
            &mut seen,
            LaunchpadDirEntry {
                label: root_label,
                badge: root_badge,
                path: root.to_path_buf(),
                is_worktree: false,
            },
        );

        for (branch, wt_path) in known_worktrees {
            if wt_path.is_dir() && wt_path != root {
                let wt_name = wt_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| wt_path.display().to_string());
                let badge = if branch.is_empty() {
                    wt_name.clone()
                } else {
                    branch.clone()
                };
                push_unique(
                    &mut entries,
                    &mut seen,
                    LaunchpadDirEntry {
                        label: format!("Worktree · {badge} ({wt_name})"),
                        badge,
                        path: wt_path.clone(),
                        is_worktree: true,
                    },
                );
            }
        }

        const SKIP_DIRS: &[&str] = &[
            "target",
            "node_modules",
            "dist",
            "build",
            "out",
            "vendor",
            "__pycache__",
            "coverage",
        ];
        if let Ok(read_dir) = std::fs::read_dir(root) {
            let mut subdirs: Vec<PathBuf> = read_dir
                .filter_map(Result::ok)
                .filter(|entry| entry.file_type().is_ok_and(|ft| ft.is_dir()))
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|name| !name.starts_with('.') && !SKIP_DIRS.contains(&name))
                })
                .collect();
            subdirs.sort();

            let mut expanded = Vec::new();
            for dir in subdirs {
                let name = dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                expanded.push((name.clone(), dir.clone()));
                if matches!(name.as_str(), "apps" | "packages" | "crates" | "services")
                    && let Ok(children) = std::fs::read_dir(&dir)
                {
                    let mut nested: Vec<PathBuf> = children
                        .filter_map(Result::ok)
                        .filter(|e| e.file_type().is_ok_and(|ft| ft.is_dir()))
                        .map(|e| e.path())
                        .filter(|p| {
                            p.file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|n| !n.starts_with('.') && !SKIP_DIRS.contains(&n))
                        })
                        .collect();
                    nested.sort();
                    for child in nested.into_iter().take(4) {
                        if let Ok(rel) = child.strip_prefix(root) {
                            expanded.push((rel.display().to_string(), child));
                        }
                    }
                }
            }

            for (rel_label, path) in expanded.into_iter().take(8) {
                let badge = match current_branch.filter(|b| !b.is_empty()) {
                    Some(b) => format!("{rel_label} · {b}"),
                    None => rel_label.clone(),
                };
                push_unique(
                    &mut entries,
                    &mut seen,
                    LaunchpadDirEntry {
                        label: rel_label,
                        badge,
                        path,
                        is_worktree: false,
                    },
                );
            }
        }
    }

    let badge = if let Some(cwd) = current_cwd {
        if let Some(found) = entries.iter().find(|e| e.path == cwd) {
            found.badge.clone()
        } else if let Some(root) = workspace_root
            && let Ok(rel) = cwd.strip_prefix(root)
            && !rel.as_os_str().is_empty()
        {
            let rel_str = rel.display().to_string();
            match current_branch.filter(|b| !b.is_empty()) {
                Some(b) => format!("{rel_str} · {b}"),
                None => rel_str,
            }
        } else {
            let folder = cwd
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| cwd.display().to_string());
            let badge = match current_branch.filter(|b| !b.is_empty()) {
                Some(b) => format!("{folder} · {b}"),
                None => folder.clone(),
            };
            if cwd.is_dir() {
                push_unique(
                    &mut entries,
                    &mut seen,
                    LaunchpadDirEntry {
                        label: cwd.display().to_string(),
                        badge: badge.clone(),
                        path: cwd.to_path_buf(),
                        is_worktree: false,
                    },
                );
            }
            badge
        }
    } else {
        entries
            .first()
            .map(|e| e.badge.clone())
            .unwrap_or_else(|| "main".into())
    };

    (badge, entries)
}

impl ConversationView {
    pub(crate) fn current_agent_kind(&self) -> &'static str {
        match self.provider.map(|p| p.id()) {
            Some(ProviderId::Codex) | None => "codex",
            Some(ProviderId::Claude) => "claude-code",
            Some(ProviderId::Antigravity) => "antigravity",
            Some(ProviderId::Dsh) => "dsh",
        }
    }

    pub(crate) fn current_agent_display_name(&self) -> &'static str {
        match self.provider.map(|p| p.id()) {
            Some(ProviderId::Codex) | None => "Codex",
            Some(ProviderId::Claude) => "Claude Code",
            Some(ProviderId::Antigravity) => "Antigravity",
            Some(ProviderId::Dsh) => "DSH",
        }
    }

    pub(crate) fn is_empty_launchpad_visible(&self) -> bool {
        self.launchpad.enabled
            && self.launchpad_action.is_some()
            && !self.strip_read_only
            && !self.strip_blocked
            && !self.history_open
            && !self.history_pending
            && !self.switch_in_progress
            && !self.replay.has_history_binding()
            && matches!(
                self.displayed_state(),
                None | Some(crate::card_status_strip::ConversationStateView::LoadingHistory)
            )
            && self.row_count() == 0
            && !self.composer.has_submitted()
            && !matches!(
                self.engine,
                matou_native_runtime::conversation::EngineState::Ready {
                    idle: false,
                    ..
                } | matou_native_runtime::conversation::EngineState::Ready {
                    root_running: true,
                    ..
                } | matou_native_runtime::conversation::EngineState::RecoveryFailed
            )
    }

    pub(crate) fn trigger_launchpad_agent(&mut self, target_kind: &str, cx: &mut Context<Self>) {
        self.launchpad.dir_menu_open = false;
        self.composer.close();
        if target_kind == self.current_agent_kind() {
            cx.notify();
            return;
        }
        let draft_text = self.input.draft.read(cx).text.clone();
        if let Some(callback) = self.launchpad_action.clone() {
            callback(
                LaunchpadAction::SelectAgent {
                    target_kind: target_kind.to_owned(),
                    draft_text,
                },
                cx,
            );
        }
    }

    pub(super) fn render_empty_launchpad(
        &self,
        style: ConversationStyle,
        viewport_width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dark = self.skin.settings_is_dark();
        let locale = self.strip_locale;
        let active_kind = self.current_agent_kind();
        let active_name = self.current_agent_display_name();
        let primary_kind = self.launchpad.primary_kind.as_str();
        let accent = if dark { 0x5b9de9ff } else { 0x458bd7ff };
        let accent_soft = if dark { 0x5b9de922 } else { 0x458bd716 };
        let amber = 0xf59e0bff;
        let menu_bg = if dark { 0x22252cff } else { style.input_bg };
        let menu_border = if dark { 0xffffff24 } else { style.border_l2 };

        let live_model_subtitle = self.composer.active_model_summary();

        let two_columns = viewport_width <= 0. || viewport_width >= 470.;
        let mac = cfg!(target_os = "macos");

        let build_agent_card = |opt: &'static AgentOption, cx: &mut Context<Self>| -> AnyElement {
            let selected = opt.kind == active_kind;
            let is_primary = opt.kind == primary_kind;
            let subtitle: SharedString = if selected
                && let Some(live) = live_model_subtitle.as_ref()
            {
                live.clone().into()
            } else {
                locale.text(opt.default_zh, opt.default_en).into()
            };
            let shortcut = if mac {
                opt.shortcut_mac
            } else {
                opt.shortcut_win
            };
            let target_for_select = opt.kind;
            let target_for_star = opt.kind;

            div()
                .id(SharedString::from(format!("launchpad-agent-{}", opt.kind)))
                .flex_1()
                .min_w_0()
                .px(px(12.))
                .py(px(10.))
                .rounded(px(12.))
                .border_1()
                .border_color(rgba(if selected { accent } else { style.border_l2 }))
                .bg(rgba(if selected {
                    accent_soft
                } else {
                    style.selector_bg
                }))
                .hover(move |s| {
                    if selected {
                        s
                    } else {
                        s.bg(rgba(style.selector_hover))
                    }
                })
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |view, _, window, cx| {
                    window.focus(&view.input.focus);
                    view.trigger_launchpad_agent(target_for_select, cx);
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .min_w_0()
                        .flex_1()
                        .child(opt.brand.mark(18., dark))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .line_height(px(16.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgba(style.text))
                                                .truncate()
                                                .child(opt.name),
                                        )
                                        .when(is_primary, |row| {
                                            row.child(
                                                div()
                                                    .text_size(px(11.))
                                                    .line_height(px(15.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgba(amber))
                                                    .flex_none()
                                                    .child(locale.text("★主力", "★Default")),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .line_height(px(15.))
                                        .text_color(rgba(style.caption))
                                        .truncate()
                                        .child(subtitle),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .flex_none()
                        .child(
                            div()
                                .id(SharedString::from(format!("launchpad-star-{}", opt.kind)))
                                .px(px(5.))
                                .py(px(2.))
                                .rounded(px(6.))
                                .text_size(px(12.5))
                                .line_height(px(16.))
                                .text_color(rgba(if is_primary { amber } else { style.caption }))
                                .hover(move |s| s.bg(rgba(style.hover)).text_color(rgba(amber)))
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    cx.stop_propagation();
                                    window.focus(&view.input.focus);
                                    if let Some(cb) = view.launchpad_action.clone() {
                                        cb(
                                            LaunchpadAction::SetPrimaryAgent(
                                                target_for_star.to_owned(),
                                            ),
                                            cx,
                                        );
                                    }
                                }))
                                .child(if is_primary { "★" } else { "☆" }),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .line_height(px(15.))
                                .text_color(rgba(style.caption))
                                .child(shortcut),
                        ),
                )
                .into_any_element()
        };

        let c0 = build_agent_card(&AGENT_OPTIONS[0], cx);
        let c1 = build_agent_card(&AGENT_OPTIONS[1], cx);
        let c2 = build_agent_card(&AGENT_OPTIONS[2], cx);
        let c3 = build_agent_card(&AGENT_OPTIONS[3], cx);

        let cards_grid = if two_columns {
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(div().flex().gap(px(8.)).child(c0).child(c1))
                .child(div().flex().gap(px(8.)).child(c2).child(c3))
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(c0)
                .child(c1)
                .child(c2)
                .child(c3)
        };

        let dir_badge = if self.launchpad.current_dir_badge.is_empty() {
            self.agent_directory
                .as_deref()
                .and_then(|p| Path::new(p).file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "main".into())
        } else {
            self.launchpad.current_dir_badge.clone()
        };
        let dir_label = if matches!(
            locale,
            matou_native_core::sessions::InterfaceLocale::English
        ) {
            format!("Folder: {dir_badge}")
        } else {
            format!("目录：{dir_badge}")
        };

        let current_cwd = self.launchpad.current_cwd.clone().or_else(|| {
            self.agent_directory.as_deref().map(PathBuf::from)
        });

        let dir_menu = self.launchpad.dir_menu_open.then(|| {
            let mut menu = div()
                .id("launchpad-dir-popover")
                .debug_selector(|| "launchpad-dir-popover".into())
                .absolute()
                .left_0()
                .bottom(px(36.))
                .w(px(280.))
                .max_h(px(240.))
                .overflow_y_scroll()
                .p(px(6.))
                .rounded(px(12.))
                .border_1()
                .border_color(rgba(menu_border))
                .bg(rgba(menu_bg))
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(2.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(super::stop_vertical_scroll)
                .child(
                    div()
                        .px(px(8.))
                        .py(px(4.))
                        .text_size(px(11.))
                        .line_height(px(15.))
                        .text_color(rgba(style.caption))
                        .child(locale.text(
                            "选择此卡启动目录 / Worktree",
                            "Choose folder / Worktree for this card",
                        )),
                );

            for (idx, entry) in self.launchpad.dir_entries.iter().enumerate() {
                let is_current = current_cwd.as_deref() == Some(entry.path.as_path());
                let target_path = entry.path.clone();
                let row_icon = if entry.is_worktree {
                    "icons/git-branch.svg"
                } else {
                    "icons/folder.svg"
                };
                menu = menu.child(
                    div()
                        .id(SharedString::from(format!("launchpad-dir-item-{idx}")))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(8.))
                        .bg(rgba(if is_current { accent_soft } else { 0x00000000 }))
                        .hover(move |s| {
                            if is_current {
                                s
                            } else {
                                s.bg(rgba(style.hover))
                            }
                        })
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.launchpad.dir_menu_open = false;
                            window.focus(&view.input.focus);
                            if view.launchpad.current_cwd.as_deref() == Some(target_path.as_path()) {
                                cx.notify();
                                return;
                            }
                            let draft_text = view.input.draft.read(cx).text.clone();
                            if let Some(cb) = view.launchpad_action.clone() {
                                cb(
                                    LaunchpadAction::SelectDirectory {
                                        target_cwd: target_path.clone(),
                                        draft_text,
                                    },
                                    cx,
                                );
                            }
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .min_w_0()
                                .flex_1()
                                .child(
                                    svg()
                                        .path(row_icon)
                                        .size(px(13.))
                                        .flex_none()
                                        .text_color(rgba(style.secondary)),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .line_height(px(16.))
                                        .text_color(rgba(style.text))
                                        .truncate()
                                        .child(entry.label.clone()),
                                ),
                        )
                        .when(is_current, |row| {
                            row.child(
                                svg()
                                    .path("icons/check.svg")
                                    .size(px(13.))
                                    .flex_none()
                                    .text_color(rgba(accent)),
                            )
                        }),
                );
            }

            menu = menu
                .child(
                    div()
                        .my(px(3.))
                        .h(px(1.))
                        .w_full()
                        .bg(rgba(style.border_l1)),
                )
                .child(
                    div()
                        .id("launchpad-dir-pick-custom")
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(8.))
                        .hover(move |s| s.bg(rgba(style.hover)))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.launchpad.dir_menu_open = false;
                            cx.notify();
                            let picker = cx.prompt_for_paths(PathPromptOptions {
                                files: false,
                                directories: true,
                                multiple: false,
                                prompt: None,
                            });
                            cx.spawn(async move |this, cx| {
                                let Ok(Ok(Some(mut paths))) = picker.await else {
                                    return;
                                };
                                let Some(chosen) = paths.pop() else {
                                    return;
                                };
                                let _ = this.update(cx, |view, cx| {
                                    let draft_text = view.input.draft.read(cx).text.clone();
                                    if let Some(cb) = view.launchpad_action.clone() {
                                        cb(
                                            LaunchpadAction::SelectDirectory {
                                                target_cwd: chosen,
                                                draft_text,
                                            },
                                            cx,
                                        );
                                    }
                                });
                            })
                            .detach();
                        }))
                        .child(
                            svg()
                                .path("icons/folder-input.svg")
                                .size(px(13.))
                                .flex_none()
                                .text_color(rgba(accent)),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(16.))
                                .text_color(rgba(accent))
                                .child(locale.text("选择其他目录…", "Choose another folder…")),
                        ),
                );
            deferred(menu.occlude()).with_priority(2)
        });

        let header_line = if matches!(
            locale,
            matou_native_core::sessions::InterfaceLocale::English
        ) {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(4.))
                .text_size(px(12.))
                .line_height(px(17.))
                .text_color(rgba(style.caption))
                .child("Type below to send with")
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgba(style.text))
                        .child(active_name),
                )
                .child("or pick another agent before your first message")
        } else {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(3.))
                .text_size(px(12.))
                .line_height(px(17.))
                .text_color(rgba(style.caption))
                .child("直接打字即用")
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgba(style.text))
                        .child(active_name),
                )
                .child("发送，发首条消息前可随时点选其他 Agent")
        };

        let _ = window;
        div()
            .id("conversation-empty-launchpad")
            .debug_selector(|| "conversation-empty-launchpad".into())
            .absolute()
            .inset_0()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .px(px(18.))
            .py(px(12.))
            .child(
                div()
                    .w_full()
                    .max_w(px(620.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(header_line)
                    .child(cards_grid)
                    .child(
                        div()
                            .relative()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .pt(px(2.))
                            .child(
                                div()
                                    .id("launchpad-dir-trigger")
                                    .px(px(10.))
                                    .py(px(5.))
                                    .rounded(px(8.))
                                    .border_1()
                                    .border_color(rgba(style.border_l2))
                                    .bg(rgba(style.selector_bg))
                                    .hover(move |s| s.bg(rgba(style.selector_hover)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .max_w(px(320.))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.launchpad.dir_menu_open =
                                            !view.launchpad.dir_menu_open;
                                        cx.notify();
                                    }))
                                    .child(
                                        svg()
                                            .path("icons/folder.svg")
                                            .size(px(13.))
                                            .flex_none()
                                            .text_color(rgba(style.secondary)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .line_height(px(16.))
                                            .text_color(rgba(style.secondary))
                                            .truncate()
                                            .child(dir_label),
                                    )
                                    .child(
                                        svg()
                                            .path("icons/chevron-down.svg")
                                            .size(px(12.))
                                            .flex_none()
                                            .text_color(rgba(style.caption)),
                                    ),
                            )
                            .child(
                                div()
                                    .id("launchpad-convert-shell")
                                    .px(px(8.))
                                    .py(px(5.))
                                    .rounded(px(8.))
                                    .text_color(rgba(style.caption))
                                    .hover(move |s| {
                                        s.bg(rgba(style.hover)).text_color(rgba(style.text))
                                    })
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.launchpad.dir_menu_open = false;
                                        if let Some(cb) = view.launchpad_action.clone() {
                                            cb(LaunchpadAction::ConvertToPlainShell, cx);
                                        }
                                    }))
                                    .child(
                                        svg()
                                            .path("icons/provider-shell.svg")
                                            .size(px(13.))
                                            .flex_none()
                                            .text_color(rgba(style.caption)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .line_height(px(16.))
                                            .child(locale.text(
                                                "此卡改开普通终端",
                                                "Switch card to local terminal",
                                            )),
                                    ),
                            )
                            .children(dir_menu),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn parses_agent_prefix_shortcuts_only_with_trailing_space() {
        assert_eq!(parse_agent_prefix_shortcut("@codex"), None);
        assert_eq!(parse_agent_prefix_shortcut("@unknown hello"), None);
        assert_eq!(
            parse_agent_prefix_shortcut("@claude 帮我看下"),
            Some((8, "claude-code"))
        );
        assert_eq!(
            parse_agent_prefix_shortcut("@cc fix it"),
            Some((4, "claude-code"))
        );
        assert_eq!(
            parse_agent_prefix_shortcut("@agy "),
            Some((5, "antigravity"))
        );
        assert_eq!(parse_agent_prefix_shortcut("/dsh test"), Some((5, "dsh")));
        assert_eq!(
            parse_agent_prefix_shortcut("@Codex   "),
            Some((7, "codex"))
        );
    }

    #[::core::prelude::v1::test]
    fn maps_alt_digit_shortcuts_on_mac_and_windows() {
        assert_eq!(agent_kind_for_alt_digit("1"), Some("codex"));
        assert_eq!(agent_kind_for_alt_digit("¡"), Some("codex"));
        assert_eq!(agent_kind_for_alt_digit("2"), Some("claude-code"));
        assert_eq!(agent_kind_for_alt_digit("3"), Some("antigravity"));
        assert_eq!(agent_kind_for_alt_digit("4"), Some("dsh"));
        assert_eq!(agent_kind_for_alt_digit("5"), None);
    }

    #[::core::prelude::v1::test]
    fn brand_new_dsh_binding_without_read_on_mount_keeps_launchpad_visible() {
        use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
        use matou_native_runtime::{
            conversation::{EngineState, history::ReplayBinding},
            protocol::ConversationUpdate,
        };
        let mut app = TestAppContext::single();
        let host = app.add_window(|_, cx| {
            let mut v = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 1), cx);
            v.launchpad.enabled = true;
            v.launchpad_action = Some(Rc::new(|_, _| {}));
            v.set_engine(
                EngineState::Ready {
                    idle: true,
                    waiting: false,
                    root_running: false,
                    background_tasks: 0,
                },
                cx,
            );
            v
        });
        host.update(&mut app, |v, _, cx| {
            v.handle_runtime_update(
                ConversationUpdate::HistoryBinding(ReplayBinding {
                    provider: ProviderId::Dsh,
                    session_id: "matou-fresh-dsh".into(),
                    snapshot: "snap-1".into(),
                    generation: 1,
                    read_on_mount: false,
                }),
                cx,
            );
            assert!(
                v.is_empty_launchpad_visible(),
                "fresh DSH card with read_on_mount=false must keep empty-card launchpad visible"
            );
            v.handle_runtime_update(
                ConversationUpdate::HistoryBinding(ReplayBinding {
                    provider: ProviderId::Dsh,
                    session_id: "matou-historical-dsh".into(),
                    snapshot: "snap-2".into(),
                    generation: 2,
                    read_on_mount: true,
                }),
                cx,
            );
            assert!(
                !v.is_empty_launchpad_visible(),
                "resumed historical card with read_on_mount=true must suppress empty-card launchpad"
            );
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn dir_popover_opens_upward_above_composer_without_occlusion() {
        use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
        use matou_native_runtime::conversation::EngineState;
        let mut app = TestAppContext::single();
        let host = app.add_window(|_, cx| {
            let mut v = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 1), cx);
            v.launchpad.enabled = true;
            v.launchpad.dir_menu_open = true;
            v.launchpad.current_cwd = Some(PathBuf::from("/tmp/project"));
            v.launchpad.dir_entries = vec![
                LaunchpadDirEntry {
                    label: "project (项目根目录)".into(),
                    badge: "project".into(),
                    path: PathBuf::from("/tmp/project"),
                    is_worktree: false,
                },
                LaunchpadDirEntry {
                    label: "人物".into(),
                    badge: "人物".into(),
                    path: PathBuf::from("/tmp/project/人物"),
                    is_worktree: false,
                },
            ];
            v.launchpad_action = Some(Rc::new(|_, _| {}));
            v.set_engine(
                EngineState::Ready {
                    idle: true,
                    waiting: false,
                    root_running: false,
                    background_tasks: 0,
                },
                cx,
            );
            v
        });
        let mut visual = VisualTestContext::from_window(host.into(), &app);
        visual.simulate_resize(size(px(460.), px(640.)));
        visual.update(|w, c| w.draw(c).clear());
        let popover = visual.debug_bounds("launchpad-dir-popover").unwrap();
        let composer = visual.debug_bounds("conversation-input").unwrap();
        assert!(
            popover.bottom() <= composer.top(),
            "directory popover must open upward above composer: popover={popover:?} composer={composer:?}"
        );
    }
}

