//! The native Claude model-assignment section, draft, and request handling.
//!
//! The view renders a projection of the current draft and emits UI actions.
//! The draft and saved baseline only adopt a write when the runtime confirms it.
//!
//! The dropdowns are real GPUI menus rather than a fake select: the panel is
//! rendered inside the settings scroll container, so the popup and its dismiss
//! backdrop are drawn through `deferred(anchored(...))` and cannot be clipped
//! by that container. Keyboard, mouse, Escape, Tab, and outside click all close
//! the menu.
//!
//! The manual model field reuses [`RenameInput`] so IME composition, selection,
//! clipboard, and native key handling match the provider editor. Its search
//! presentation is used because a model id is not capped at the editor's
//! 20-character label limit and the frozen manual field has no counter.
use crate::provider_settings::antigravity_model_groups::{
    ModelGroups, concrete_effort, is_antigravity,
};
use crate::provider_settings::configured_long_context_models;
use std::{cell::RefCell, collections::BTreeSet, rc::Rc};

use gpui::{prelude::*, *};
use matou_native_core::{
    claude_role_budget::{
        CLAUDE_ROLE_LABELS, CLAUDE_ROLES as ROLES, ClaudeBudgetTarget, MAXIMUM_CONTEXT,
        resolve_target_window,
    },
    model_windows::{
        catalog_model_metadata as model_metadata, known_context_window,
        without_context_suffix as strip_context_suffix,
    },
    provider_config::claude_effective_role,
    sessions::InterfaceLocale,
};

use super::{FocusRingStyle, ProviderLogo, focus_ring_with, icon, shadow};
use crate::rename_input::{RenameInput, RenameInputEvent};
use matou_native_desktop::provider_context_editor::{compact_tokens, provider_context_mode};
use matou_native_desktop::skin_decorations::paint_skin_fill;
use matou_native_desktop::skin_engine::{ResolvedSkin, SurfaceRole, resolve_builtin_skin};
use matou_native_desktop::theme_tokens::AppTheme;
use std::sync::Arc;

/// Model select value that switches the row to the manual model-id field.
pub(crate) const MANUAL_MODEL_SENTINEL: &str = "__manual__";

// Frozen copy. These values are shared with the renderer source and must not be
// paraphrased.
const VIEW_TITLE: &str = "模型分配";
const VIEW_SUBTITLE: &str =
    "在这里设置新卡片的默认推理强度。卡片里手动改过的强度会保留。";
const VIEW_HEAD_TIER: &str = "档位";
const VIEW_HEAD_PROVIDER: &str = "供应商 / 账号";
const VIEW_HEAD_MODEL: &str = "模型";
const VIEW_HEAD_EFFORT: &str = "推理强度";
const VIEW_LOADING: &str = "正在读取模型分配…";
const VIEW_DISCONNECTED: &str = "设置服务未连接。";
const VIEW_EMPTY: &str = "没有可用供应商，请先添加供应商。";
const VIEW_RETRY: &str = "重试";
const VIEW_RESTORE: &str = "放弃修改";
const VIEW_SAVE: &str = "保存分配";
const VIEW_SAVING: &str = "保存中…";
const VIEW_SAVED: &str = "模型分配已保存";
const VIEW_SAVE_ERROR: &str = "保存未确认，请重试。原选择已保留。";
const VIEW_PRIVACY: &str = "使用指定供应商时，请求所需的对话内容会发送给该供应商。";
const VIEW_SCOPE: &str =
    "更换模型或供应商后，使用码头网关的会话从下一轮请求起使用新分配。";
const VIEW_SEARCH_TIER: &str = "网页搜索";
const VIEW_SEARCH_UNASSIGNED: &str = "未指定";
const VIEW_SEARCH_FOLLOW_TIER: &str = "未指定：搜索请求使用当前档位供应商";
const VIEW_SEARCH_NOTE: &str = "搜索请求会连同当前对话内容发送给该供应商";

// Frozen status colors from `claude-role-assignments.css`; the shell currently
// has no success token, so these stay local to the assignment block.
const VIEW_SUCCESS_TEXT: u32 = 0x16794b;
const VIEW_SUCCESS_BG: u32 = 0x22965a1f; // rgba(34,150,90,.12)
// `.model-allocation__error { color: #b34d47 }`; the row role keeps the shell's
// darker DANGER_TEXT used by the frozen invalid-role rule.
const VIEW_ERROR: u32 = 0xb34d47;

// Existing settings-shell dropdown feedback (provider effort menu).
const VIEW_MENU_SELECTED_TEXT: u32 = 0x2679d8;
const VIEW_MENU_SELECTED_BG: u32 = 0xe4efff;
const VIEW_MENU_ACTIVE_BG: u32 = 0xeef5ff;

const VIEW_ROW_PADDING_Y: f32 = 12.;
const VIEW_FIELD_GAP: f32 = 5.;
const VIEW_GRID_GAP: f32 = 14.;
const VIEW_ROLE_WIDTH: f32 = 76.;
fn effort_width(locale: InterfaceLocale) -> f32 {
    match locale {
        InterfaceLocale::Chinese => 108.,
        InterfaceLocale::English => 136.,
    }
}
const VIEW_NARROW_BREAKPOINT: f32 = 640.;

/// Resolved colors for one assignment panel frame.
///
/// Light keeps the frozen CSS literals verbatim (including alpha). Dark maps
/// the same roles onto the active workspace/settings palette so the inline
/// card, selects, and dropdown menu no longer paint a light surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct AssignmentColors {
    panel: u32,
    panel_muted: u32,
    input: u32,
    menu: u32,
    focus_ring: u32,
    text: u32,
    muted: u32,
    line: u32,
    line_strong: u32,
    accent: u32,
    accent_hover: u32,
    primary_bg: u32,
    primary_text: u32,
    primary_hover: u32,
    link_hover: u32,
    role_error: u32,
    view_error: u32,
    danger_bg: u32,
    success_text: u32,
    success_bg: u32,
    menu_selected_text: u32,
    menu_selected_bg: u32,
    menu_active_bg: u32,
    secondary_hover_bg: u32,
}

/// Expands a frozen 24-bit CSS color to an opaque packed RGBA value, so every
/// resolved field can flow through `rgba(..)` without channel shifts.
const fn packed(hex: u32) -> u32 {
    (hex << 8) | 0xff
}

impl AssignmentColors {
    pub(super) fn new(skin: &ResolvedSkin) -> Self {
        let palette = &skin.palette;
        if skin.is_custom {
            let ext = skin.settings_ext;
            return Self {
                panel: ext.card_bg,
                panel_muted: ext.card_muted_bg,
                input: skin.opaque_settings_color(palette.settings.input_background),
                menu: skin.opaque_settings_color(palette.settings.dialog),
                focus_ring: palette.settings.input_focus_line,
                text: palette.workspace.text,
                muted: palette.workspace.muted,
                line: palette.workspace.line,
                line_strong: ext.input_border,
                accent: palette.workspace.accent,
                accent_hover: palette.settings.language_primary_hover,
                primary_bg: palette.settings.language_primary,
                primary_text: ext.primary_text,
                primary_hover: palette.settings.language_primary_hover,
                link_hover: ext.nav_active_text,
                role_error: palette.settings.language_error,
                view_error: palette.settings.language_error,
                danger_bg: skin.popover.danger_hover_bg,
                success_text: ext.badge_cool_text,
                success_bg: ext.badge_cool_bg,
                menu_selected_text: ext.nav_active_text,
                menu_selected_bg: ext.nav_active_bg,
                menu_active_bg: ext.secondary_btn_hover_bg,
                secondary_hover_bg: ext.secondary_btn_hover_bg,
            };
        }
        if skin.settings_is_dark() {
            Self {
                panel: palette.workspace.panel,
                panel_muted: palette.workspace.panel_muted,
                input: palette.workspace.panel,
                menu: palette.workspace.panel,
                focus_ring: palette.workspace.accent_line,
                text: palette.workspace.text,
                muted: palette.workspace.muted,
                line: palette.workspace.line,
                line_strong: palette.workspace.line_strong,
                accent: palette.workspace.accent,
                accent_hover: palette.settings.language_primary_hover,
                // The dark accent is a light blue; keep primary buttons on a
                // readable dark-blue base with white text.
                primary_bg: 0x2f79dfff,
                primary_text: 0xffffffff,
                primary_hover: 0x2274dfff,
                link_hover: palette.workspace.accent,
                role_error: palette.settings.language_error,
                view_error: palette.settings.language_error,
                danger_bg: palette.cards.remove_hover,
                success_text: 0x6fd39bff,
                success_bg: VIEW_SUCCESS_BG,
                menu_selected_text: palette.settings.language_menu_text,
                menu_selected_bg: palette.settings.language_menu_background,
                menu_active_bg: palette.settings.language_menu_active_background,
                secondary_hover_bg: palette.settings.language_button_hover,
            }
        } else {
            Self {
                panel: palette.workspace.panel,
                panel_muted: palette.workspace.panel_muted,
                input: palette.workspace.panel,
                menu: palette.workspace.panel,
                focus_ring: palette.workspace.accent_line,
                text: palette.workspace.text,
                muted: palette.workspace.muted,
                line: palette.workspace.line,
                line_strong: palette.workspace.line_strong,
                accent: palette.workspace.accent,
                accent_hover: packed(0x2f79df),
                primary_bg: palette.workspace.accent,
                primary_text: 0xffffffff,
                primary_hover: packed(0x2f79df),
                link_hover: packed(0x1f6dc4),
                role_error: 0xa13d39ff,
                view_error: packed(VIEW_ERROR),
                danger_bg: 0xfff2f1ff,
                success_text: packed(VIEW_SUCCESS_TEXT),
                success_bg: VIEW_SUCCESS_BG,
                menu_selected_text: packed(VIEW_MENU_SELECTED_TEXT),
                menu_selected_bg: packed(VIEW_MENU_SELECTED_BG),
                menu_active_bg: packed(VIEW_MENU_ACTIVE_BG),
                secondary_hover_bg: packed(0xf7faff),
            }
        }
    }
}

#[derive(Debug, PartialEq)]
struct TableHeaderStyle {
    text: u32,
    radius: f32,
}

fn table_header_style(
    skin: &ResolvedSkin,
    narrow: bool,
    collapsed: bool,
) -> Option<TableHeaderStyle> {
    let ext = skin.settings_ext;
    (!narrow && !collapsed).then_some(TableHeaderStyle {
        text: if skin.is_custom {
            ext.table_header_text
        } else {
            skin.palette.workspace.muted
        },
        radius: ext.table_header_radius,
    })
}

#[cfg(test)]
mod table_header_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn claude_role_assignments_header_consumes_settings_table_header_tokens_and_handles_narrow_layout()
     {
        let mut skin = resolve_builtin_skin(AppTheme::Light, 0);
        let custom = Arc::get_mut(&mut skin).unwrap();
        custom.is_custom = true;
        custom.settings_ext.table_header_text = 0xfff1dfff;
        custom.settings_ext.table_header_radius = 7.;
        assert_eq!(
            table_header_style(&skin, false, false),
            Some(TableHeaderStyle {
                text: 0xfff1dfff,
                radius: 7.,
            })
        );
        assert!(table_header_style(&skin, true, false).is_none());
        assert!(table_header_style(&skin, false, true).is_none());
    }
}

/// Read-only summary of the effective session context window computed from the
/// active tier assignments and optional independent compaction model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionWindowNote {
    pub(crate) text: String,
    pub(crate) is_error: bool,
}

/// One frame of the frozen assignment block, supplied by the settings logic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AssignmentPanel {
    locale: InterfaceLocale,
    pub(crate) rows: [AssignmentRow; ASSIGNMENT_ROWS],
    pub(crate) status: AssignmentStatus,
    pub(crate) can_save: bool,
    pub(crate) can_restore: bool,
    pub(crate) saving: bool,
    pub(crate) saved: bool,
    pub(crate) save_error: bool,
    single_provider: Option<Value>,
    all_providers: AssignmentSelect,
    pub(crate) session_window_note: Option<SessionWindowNote>,
    pub(crate) cross_family_tokenizer_note: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AssignmentStatus {
    Loading,
    Disconnected,
    Empty,
    Ready,
}

/// One tier row. The web search row follows the model tiers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AssignmentRow {
    provider_logo: Option<ProviderLogo>,
    model_summary: String,
    pub(crate) tier: &'static str,
    pub(crate) provider: AssignmentSelect,
    pub(crate) account: String,
    pub(crate) model: AssignmentSelect,
    pub(crate) effort: AssignmentSelect,
    pub(crate) manual_model: Option<String>,
    pub(crate) target: String,
    /// Row-local explanatory copy, rendered in the row's meta area.
    pub(crate) note: Option<String>,
    pub(crate) problem: Option<String>,
    pub(crate) retry_catalog: bool,
    /// Provider id whose subscription account needs a new sign-in.
    pub(crate) relogin: Option<String>,
}

/// A closed dropdown.
///
/// `label` is the text shown on the closed control. It is not a column heading:
/// the frozen block already has fixed table headings, and disabled selects show
/// values that are intentionally absent from `items` (for example the inherited
/// default model while a row is unassigned). `items` are the entries shown when
/// the menu opens; `selected` is the currently chosen value, or an empty string
/// for "follow / unassigned".
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AssignmentSelect {
    pub(crate) label: String,
    pub(crate) enabled: bool,
    pub(crate) items: Vec<AssignmentOption>,
    pub(crate) selected: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AssignmentOption {
    pub(crate) value: String,
    pub(crate) label: String,
    provider_logo: Option<ProviderLogo>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AssignmentAction {
    Provider(usize, String),
    Model(usize, String),
    Effort(usize, String),
    Manual(usize, String),
    Retry,
    RetryCatalog(usize),
    /// Re-open the OAuth flow for a subscription account that is signed out.
    Relogin(String),
    Restore,
    Save,
    ApplyAll(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AssignmentColumn {
    Provider,
    Model,
    Effort,
}

impl AssignmentColumn {
    fn index(self) -> usize {
        match self {
            AssignmentColumn::Provider => 0,
            AssignmentColumn::Model => 1,
            AssignmentColumn::Effort => 2,
        }
    }

    fn menu_min_width(self) -> f32 {
        match self {
            AssignmentColumn::Provider => 200.,
            AssignmentColumn::Model => 220.,
            AssignmentColumn::Effort => 132.,
        }
    }
}

/// The open dropdown and its keyboard cursor.
#[derive(Clone)]
struct OpenAssignmentMenu {
    row: usize,
    column: AssignmentColumn,
    active: usize,
    trigger_focus: FocusHandle,
    items: Vec<AssignmentOption>,
    selected: String,
}

impl EventEmitter<AssignmentAction> for AssignmentView {}

/// The assignment block view. The parent keeps one entity for the settings
/// lifetime and calls [`AssignmentView::render_panel`] with the current panel.
pub(crate) struct AssignmentView {
    locale: InterfaceLocale,
    /// Colors resolved from the palette passed to the current frame.
    colors: AssignmentColors,
    /// [row][provider / model / effort] trigger focus handles. The final row is web search.
    controls: [[FocusHandle; 3]; ASSIGNMENT_ROWS + 1],
    /// Slot 0 is the disconnect retry; the remaining slots are per-row catalog retries.
    retry_focus: [FocusHandle; ASSIGNMENT_ROWS + 1],
    relogin_focus: [FocusHandle; ASSIGNMENT_ROWS],
    restore_focus: FocusHandle,
    collapse_focus: FocusHandle,
    expand_focus: FocusHandle,
    expanded: bool,
    skin: Arc<ResolvedSkin>,
    save_focus: FocusHandle,
    manual_inputs: [Entity<RenameInput>; ASSIGNMENT_ROWS],
    _manual_subscriptions: Vec<Subscription>,
    manual_edit: [bool; ASSIGNMENT_ROWS],
    manual_sync_suppress: [bool; ASSIGNMENT_ROWS],
    open_menu: Option<OpenAssignmentMenu>,
    trigger_bounds: Rc<RefCell<[[Option<Bounds<Pixels>>; 3]; ASSIGNMENT_ROWS + 1]>>,
    menu_scroll: ScrollHandle,
    pending_focus: Option<FocusHandle>,
}

impl AssignmentView {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let controls: [[FocusHandle; 3]; ASSIGNMENT_ROWS + 1] =
            std::array::from_fn(|_| std::array::from_fn(|_| cx.focus_handle().tab_stop(true)));
        let retry_focus = std::array::from_fn(|_| cx.focus_handle().tab_stop(true));
        let relogin_focus = std::array::from_fn(|_| cx.focus_handle().tab_stop(true));
        let restore_focus = cx.focus_handle().tab_stop(true);
        let save_focus = cx.focus_handle().tab_stop(true);
        let manual_inputs: [Entity<RenameInput>; ASSIGNMENT_ROWS] = std::array::from_fn(|_| {
            cx.new(|cx| {
                let mut input = RenameInput::new(String::new(), cx);
                // Model ids are routinely longer than the editor's 20-unit
                // label cap; the frozen field is unbounded and shows no counter.
                input.search_style = true;
                input.placeholder.clear();
                input
            })
        });

        let mut subscriptions = Vec::with_capacity(ASSIGNMENT_ROWS);
        for (index, input) in manual_inputs.iter().enumerate() {
            let model_focus = controls[index][AssignmentColumn::Model.index()].clone();
            subscriptions.push(cx.subscribe(input, move |this, _, event, cx| match event {
                RenameInputEvent::Changed => {
                    if this.manual_sync_suppress[index] {
                        this.manual_sync_suppress[index] = false;
                        return;
                    }
                    let text = this.manual_inputs[index].read(cx).text.clone();
                    cx.emit(AssignmentAction::Manual(index, text));
                }
                RenameInputEvent::Confirm | RenameInputEvent::Cancel => {
                    // The frozen text field has no submit action. Return focus to
                    // the row's model trigger; Escape must not close settings
                    // while the user is editing this field.
                    this.pending_focus = Some(model_focus.clone());
                    cx.notify();
                }
            }));
        }

        let skin = resolve_builtin_skin(AppTheme::Light, 0);
        Self {
            locale: InterfaceLocale::default(),
            colors: AssignmentColors::new(&skin),
            controls,
            retry_focus,
            relogin_focus,
            restore_focus,
            collapse_focus: cx.focus_handle().tab_stop(true),
            expand_focus: cx.focus_handle().tab_stop(true),
            expanded: false,
            skin,
            save_focus,
            manual_inputs,
            _manual_subscriptions: subscriptions,
            manual_edit: [false; ASSIGNMENT_ROWS],
            manual_sync_suppress: [false; ASSIGNMENT_ROWS],
            open_menu: None,
            trigger_bounds: Rc::new(RefCell::new([[None; 3]; ASSIGNMENT_ROWS + 1])),
            menu_scroll: ScrollHandle::new(),
            pending_focus: None,
        }
    }

    /// Close the open menu and restore focus to its trigger.
    ///
    /// The settings shell calls this before its own Escape handling and before
    /// leaving the page. Returns whether a menu was actually open.
    pub(crate) fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.open_menu.take() else {
            return false;
        };
        window.focus(&menu.trigger_focus);
        // A local-state change must repaint even when the parent does not
        // observe this non-rendered entity.
        window.refresh();
        cx.notify();
        true
    }

    #[cfg(any(test, debug_assertions))]
    pub(super) fn focus_first_provider(&self, window: &mut Window) {
        window.focus(&self.controls[0][AssignmentColumn::Provider.index()]);
    }

    pub(super) fn collapse_tiers(&mut self) {
        self.expanded = false;
        self.manual_edit = [false; ASSIGNMENT_ROWS];
    }

    #[cfg(debug_assertions)]
    pub(super) fn probe_control_focus(&self, control: &str, window: &mut Window) {
        let focus = match control {
            "all" => &self.controls[APPLY_ALL_INDEX][0],
            "expand" => &self.expand_focus,
            "collapse" => &self.collapse_focus,
            "search" => &self.controls[SEARCH_INDEX][0],
            "opus-model" => &self.controls[0][AssignmentColumn::Model.index()],
            _ => panic!("Unknown allocation control"),
        };
        window.focus(focus);
    }

    /// Render one full assignment panel. The panel is supplied by the shell on
    /// every frame; menu, manual-field, and focus state live in this entity.
    pub(crate) fn render_panel(
        &mut self,
        panel: AssignmentPanel,
        keyboard_focus: bool,
        skin: Arc<ResolvedSkin>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.colors = AssignmentColors::new(&skin);
        self.skin = skin;
        let colors = self.colors;
        let palette = &self.skin.palette;
        let themed_input = self.skin.is_custom || self.skin.settings_is_dark();
        let manual_text = themed_input.then(|| rgba(palette.settings.input_text));
        let manual_placeholder = themed_input.then(|| rgba(palette.workspace.muted));
        for input in &self.manual_inputs {
            input.update(cx, |input, _| {
                input.text_color = manual_text;
                input.placeholder_color = manual_placeholder;
            });
        }
        if let Some(focus) = self.pending_focus.take() {
            window.focus(&focus);
        }

        let AssignmentPanel {
            locale,
            rows,
            status,
            can_save,
            can_restore,
            saving,
            saved,
            save_error,
            session_window_note,
            cross_family_tokenizer_note,
            single_provider,
            all_providers,
        } = panel;
        self.locale = locale;

        // A menu cannot survive a state transition that disables its controls.
        if self.open_menu.is_some() && (saving || status != AssignmentStatus::Ready) {
            self.close_menu(window, cx);
        }
        // Keep the trigger in the settings tab order while the menu is open.
        // Workspace handles Tab before the popup sees it.
        self.open_menu
            .take_if(|menu| !menu.trigger_focus.is_focused(window));

        let width = f32::from(window.viewport_size().width);
        let narrow =
            width <= VIEW_NARROW_BREAKPOINT || super::provider_container_width(width) < 540.;
        let may_collapse = single_provider.is_some()
            && !can_restore
            && !save_error
            && rows.iter().all(|row| row.problem.is_none())
            && session_window_note
                .as_ref()
                .is_none_or(|note| !note.is_error);
        let collapsed = may_collapse && !self.expanded;

        let header = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight(680.))
                    .text_color(rgba(colors.text))
                    .child(self.locale.text(VIEW_TITLE, "Model allocation")),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .line_height(relative(1.65))
                    .text_color(rgba(colors.muted))
                    .whitespace_normal()
                    .child(self.locale.text(VIEW_SUBTITLE, "Set the default effort for new cards here. Each card keeps your manual changes.")),
            );

        let mut section = div().flex().flex_col().gap(px(10.)).child(header);

        if let Some(status_block) = self.status_block(status, keyboard_focus, cx) {
            section = section.child(status_block);
        }

        let mut card = allocation_card(&self.skin);

        if status == AssignmentStatus::Ready {
            card = card.child(self.summary_bar(
                single_provider.as_ref(),
                &all_providers,
                may_collapse && !collapsed,
                saving,
                keyboard_focus,
                window,
                cx,
            ));
        }
        if collapsed && let Some(provider) = single_provider.as_ref() {
            card = card.child(super::mark_provider(
                self.collapsed_summary(provider, &rows, keyboard_focus, cx),
                "allocation-collapsed",
                "",
                true,
            ));
        }
        if let Some(header) = table_header_style(&self.skin, narrow, collapsed) {
            card = card.child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(VIEW_GRID_GAP))
                    .when(self.skin.is_custom, |bar| {
                        bar.mx(px(-7.))
                            .mt(px(2.))
                            .px(px(7.))
                            .py(px(7.))
                            .rounded(px(header.radius))
                            .relative()
                            .child(div().absolute().inset_0().child(paint_skin_fill(
                                &self.skin.fills.settings_table_header_bg,
                                header.radius,
                            )))
                    })
                    .when(!self.skin.is_custom, |bar| {
                        bar.pt(px(10.))
                            .pb(px(8.))
                            .border_b_1()
                            .border_color(rgba(colors.line))
                    })
                    .text_size(px(10.))
                    .font_weight(FontWeight(650.))
                    .text_color(rgba(header.text))
                    .child(
                        div()
                            .w(px(VIEW_ROLE_WIDTH))
                            .flex_none()
                            .child(self.locale.text(VIEW_HEAD_TIER, "Tier")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.locale.text(VIEW_HEAD_PROVIDER, "Provider / account")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.locale.text(VIEW_HEAD_MODEL, "Model")),
                    )
                    .child(
                        div()
                            .w(px(effort_width(self.locale)))
                            .flex_none()
                            .child(self.locale.text(VIEW_HEAD_EFFORT, "Reasoning effort")),
                    ),
            );
        }

        for (index, row) in rows.iter().enumerate() {
            if collapsed && index != SEARCH_INDEX {
                continue;
            }
            if let Some(desired) = row.manual_model.as_deref() {
                self.sync_manual_input(index, desired, window, cx);
            }
            let row_element =
                self.row_element(index, row, narrow, saving, keyboard_focus, window, cx);
            card = card.child(super::mark_provider(
                div().child(row_element),
                format!("allocation-tier-{index}"),
                row.tier,
                true,
            ));
        }

        section = section.child(card);
        section = section.child(
            div()
                .px(px(2.))
                .text_size(px(11.))
                .line_height(relative(1.65))
                .text_color(rgba(colors.muted))
                .whitespace_normal()
                .child(self.locale.text(
                    VIEW_PRIVACY,
                    "Conversation content needed for a request is sent to the assigned provider.",
                )),
        );

        let mut actions = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(10.))
            .pt(px(2.))
            .pb(px(14.));
        if !collapsed {
            actions = actions
                .child(assignment_action_button(
                    "claude-assignment-restore",
                    self.locale.text(VIEW_RESTORE, "Discard changes"),
                    false,
                    can_restore && !saving,
                    self.restore_focus.clone(),
                    keyboard_focus,
                    &colors,
                    &self.skin,
                    cx,
                    |this, _, cx| {
                        this.manual_edit = [false; ASSIGNMENT_ROWS];
                        this.manual_sync_suppress = [false; ASSIGNMENT_ROWS];
                        cx.emit(AssignmentAction::Restore);
                        cx.notify();
                    },
                ))
                .child(assignment_action_button(
                    "claude-assignment-save",
                    if saving {
                        self.locale.text(VIEW_SAVING, "Saving…")
                    } else {
                        self.locale.text(VIEW_SAVE, "Save assignments")
                    },
                    true,
                    can_save && !saving,
                    self.save_focus.clone(),
                    keyboard_focus,
                    &colors,
                    &self.skin,
                    cx,
                    |_, _, cx| {
                        cx.emit(AssignmentAction::Save);
                        cx.notify();
                    },
                ));
        }
        if saved {
            actions = actions.child(
                div()
                    .flex()
                    .items_center()
                    .px(px(9.))
                    .py(px(3.))
                    .rounded_full()
                    .bg(rgba(colors.success_bg))
                    .text_size(px(11.))
                    .font_weight(FontWeight(600.))
                    .line_height(relative(1.5))
                    .text_color(rgba(colors.success_text))
                    .child(self.locale.text(VIEW_SAVED, "Model assignments saved.")),
            );
        }

        let mut footer = div()
            .flex()
            .flex_col()
            .child(
                div()
                    .text_size(px(11.))
                    .line_height(relative(1.65))
                    .text_color(rgba(colors.muted))
                    .child(self.locale.text(
                        VIEW_SCOPE,
                        "Gateway sessions use reassigned models and providers on the next request.",
                    )),
            );
        if let Some(note) = session_window_note {
            footer = footer.child(
                div()
                    .text_size(px(11.))
                    .line_height(relative(1.65))
                    .text_color(rgba(if note.is_error {
                        colors.view_error
                    } else {
                        colors.muted
                    }))
                    .whitespace_normal()
                    .child(note.text),
            );
        }
        if let Some(note) = cross_family_tokenizer_note {
            footer = footer.child(
                div()
                    .text_size(px(11.))
                    .line_height(relative(1.65))
                    .text_color(rgba(colors.muted))
                    .whitespace_normal()
                    .child(note),
            );
        }
        if !collapsed || saved {
            footer = footer.child(actions);
        }
        if save_error {
            footer = footer.child(
                div()
                    .text_size(px(11.))
                    .line_height(relative(1.55))
                    .text_color(rgba(colors.view_error))
                    .child(self.locale.text(
                        VIEW_SAVE_ERROR,
                        "Save was not confirmed. Your selections were kept; please retry.",
                    )),
            );
        }
        section = section.child(footer);

        let mut outer = div()
            .mt(px(22.))
            .pt(px(20.))
            .border_t_1()
            .border_color(rgba(colors.line))
            .flex()
            .flex_col()
            .w_full()
            .child(section);

        if let Some(open) = self.open_menu.clone() {
            let bounds = (*self.trigger_bounds.borrow())[open.row][open.column.index()];
            if let Some(bounds) = bounds {
                outer = outer.child(self.render_menu_backdrop(window, cx));
                if let Some(menu) = self.render_menu(&open, bounds, window, cx) {
                    outer = outer.child(menu);
                }
            }
        }

        outer.into_any_element()
    }

    fn summary_bar(
        &mut self,
        provider: Option<&Value>,
        all: &AssignmentSelect,
        show_collapse: bool,
        saving: bool,
        keyboard_focus: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = self.colors;
        let name = provider
            .and_then(|row| row["name"].as_str())
            .unwrap_or_default();
        let (title, badge, foreground, background) = if provider.is_some() {
            (
                match self.locale {
                    InterfaceLocale::Chinese => format!("当前全部使用 {name}"),
                    InterfaceLocale::English => format!("All tiers use {name}"),
                },
                self.locale.text("单一通道", "Single provider"),
                colors.muted,
                colors.line,
            )
        } else {
            (
                self.locale
                    .text("当前为多通道混搭", "Mixed across providers")
                    .to_owned(),
                self.locale.text("4 档独立生效", "4 tiers assigned"),
                if self.skin.is_custom {
                    self.skin.settings_ext.badge_warm_text
                } else {
                    colors.menu_selected_text
                },
                if self.skin.is_custom {
                    self.skin.settings_ext.badge_warm_bg
                } else {
                    colors.menu_selected_bg
                },
            )
        };
        let controls = div()
            .flex()
            .ml_auto()
            .justify_end()
            .items_center()
            .flex_wrap()
            .gap(px(7.))
            .child(
                div()
                    .w(px(if self.locale == InterfaceLocale::English {
                        112.
                    } else {
                        94.
                    }))
                    .child(self.select_control(
                        APPLY_ALL_INDEX,
                        AssignmentColumn::Provider,
                        all,
                        false,
                        saving,
                        keyboard_focus,
                        window,
                        cx,
                    )),
            )
            .when(show_collapse, |controls| {
                controls.child(assignment_action_button(
                    "claude-assignment-collapse",
                    self.locale.text("收起 4 档", "Collapse tiers"),
                    false,
                    !saving,
                    self.collapse_focus.clone(),
                    keyboard_focus,
                    &colors,
                    &self.skin,
                    cx,
                    |this, window, cx| {
                        this.collapse_tiers();
                        window.focus(&this.expand_focus);
                        window.refresh();
                        cx.notify();
                    },
                ))
            });
        div()
            .flex()
            .justify_between()
            .items_center()
            .flex_wrap()
            .gap(px(8.))
            .py(px(10.))
            .border_b_1()
            .border_color(rgba(colors.line))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(7.))
                    .min_w_0()
                    .children(provider.map(|row| ProviderLogo::new(row).render(22., &self.skin)))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight(650.))
                            .text_color(rgba(colors.text))
                            .child(title),
                    )
                    .child(
                        div()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded_full()
                            .bg(rgba(background))
                            .text_color(rgba(foreground))
                            .text_size(px(10.))
                            .whitespace_nowrap()
                            .child(badge),
                    ),
            )
            .child(controls)
    }

    fn collapsed_summary(
        &self,
        provider: &Value,
        rows: &[AssignmentRow],
        keyboard_focus: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = self.colors;
        let name = provider["name"].as_str().unwrap_or_default();
        let tiers = "Opus / Fable / Sonnet / Haiku";
        let title = match self.locale {
            InterfaceLocale::Chinese => format!("{tiers} 均由 {name} 提供"),
            InterfaceLocale::English => format!("{tiers} are provided by {name}"),
        };
        let models = rows[..SEARCH_INDEX]
            .iter()
            .map(|row| format!("{}: {}", row.tier, row.model_summary))
            .collect::<Vec<_>>()
            .join(" · ");
        div()
            .flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(10.))
            .border_b_1()
            .border_color(rgba(colors.line))
            .py(px(13.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .min_w_0()
                    .child(super::provider_row_logo(provider, &self.skin))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .gap(px(3.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight(650.))
                                    .text_color(rgba(colors.text))
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(rgba(colors.muted))
                                    .whitespace_normal()
                                    .child(models),
                            ),
                    ),
            )
            .child(assignment_action_button(
                "claude-assignment-expand",
                self.locale.text("展开逐档分配", "Show tier assignments"),
                false,
                true,
                self.expand_focus.clone(),
                keyboard_focus,
                &colors,
                &self.skin,
                cx,
                |this, window, cx| {
                    this.expanded = true;
                    window.focus(&this.collapse_focus);
                    window.refresh();
                    cx.notify();
                },
            ))
    }

    fn status_block(
        &self,
        status: AssignmentStatus,
        keyboard_focus: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let colors = self.colors;
        match status {
            AssignmentStatus::Ready => None,
            AssignmentStatus::Loading => Some(
                div()
                    .text_size(px(11.))
                    .line_height(relative(1.65))
                    .text_color(rgba(colors.muted))
                    .child(self.locale.text(VIEW_LOADING, "Loading model assignments…"))
                    .into_any_element(),
            ),
            AssignmentStatus::Disconnected => Some(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.))
                    .text_size(px(11.))
                    .line_height(relative(1.65))
                    .text_color(rgba(colors.view_error))
                    .child(
                        self.locale
                            .text(VIEW_DISCONNECTED, "Settings service is disconnected."),
                    )
                    .child(self.retry_link(0, keyboard_focus, cx))
                    .into_any_element(),
            ),
            AssignmentStatus::Empty => Some(
                div()
                    .text_size(px(11.))
                    .line_height(relative(1.65))
                    .text_color(rgba(colors.muted))
                    .child(self.locale.text(
                        VIEW_EMPTY,
                        "No providers are available. Add a provider first.",
                    ))
                    .into_any_element(),
            ),
        }
    }

    fn row_element(
        &mut self,
        index: usize,
        row: &AssignmentRow,
        narrow: bool,
        saving: bool,
        keyboard_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = self.colors;
        let problem = row.problem.is_some();
        let provider = self.select_control(
            index,
            AssignmentColumn::Provider,
            &row.provider,
            problem,
            saving,
            keyboard_focus,
            window,
            cx,
        );
        let model = self.select_control(
            index,
            AssignmentColumn::Model,
            &row.model,
            problem,
            saving,
            keyboard_focus,
            window,
            cx,
        );
        let effort = self.select_control(
            index,
            AssignmentColumn::Effort,
            &row.effort,
            problem,
            saving,
            keyboard_focus,
            window,
            cx,
        );

        let manual_active = row.manual_model.is_some()
            || (self.manual_edit[index] && row.model.enabled)
            || row.model.selected == MANUAL_MODEL_SENTINEL;

        let mut provider_field = div()
            .flex()
            .flex_col()
            .gap(px(VIEW_FIELD_GAP))
            .min_w_0()
            .child(provider);
        if !row.account.is_empty() {
            provider_field = provider_field.child(
                div()
                    .text_size(px(10.))
                    .line_height(relative(1.5))
                    .text_color(rgba(colors.muted))
                    .whitespace_normal()
                    .child(row.account.clone()),
            );
        }
        if let Some(provider_id) = row.relogin.clone() {
            let label = self.locale.text("重新登录", "Sign in again");
            provider_field = provider_field.child(assignment_link_button(
                SharedString::from(format!("assignment-relogin-{index}")),
                label,
                self.relogin_focus[index].clone(),
                keyboard_focus,
                &colors,
                cx,
                move |_, _, cx| cx.emit(AssignmentAction::Relogin(provider_id.clone())),
            ));
        }

        let mut model_field = div()
            .flex()
            .flex_col()
            .gap(px(VIEW_FIELD_GAP))
            .min_w_0()
            .child(model);
        if manual_active {
            model_field = model_field.child(self.manual_field(index, row, saving, window, cx));
        }

        let effort_field = div()
            .flex()
            .flex_col()
            .gap(px(VIEW_FIELD_GAP))
            .min_w_0()
            .child(effort);

        let role_color = if problem {
            colors.role_error
        } else {
            colors.text
        };

        let tier = div()
            .flex()
            .items_center()
            .gap(px(5.))
            .text_size(px(12.))
            .font_weight(FontWeight(650.))
            .line_height(relative(1.4))
            .text_color(rgba(role_color))
            .children(
                row.provider_logo
                    .as_ref()
                    .map(|provider| provider.render(18., &self.skin)),
            )
            .child(row.tier);
        let top = if narrow {
            let wide_enough =
                super::provider_container_width(f32::from(window.viewport_size().width))
                    >= effort_width(self.locale) + 192.;
            let model = assignment_labeled_field(
                self.locale.text(VIEW_HEAD_MODEL, "Model"),
                model_field.into_any_element(),
                &colors,
            );
            let effort = assignment_labeled_field(
                self.locale.text(VIEW_HEAD_EFFORT, "Reasoning effort"),
                effort_field.into_any_element(),
                &colors,
            );
            div()
                .flex()
                .flex_col()
                .gap(px(9.))
                .child(tier)
                .child(assignment_labeled_field(
                    self.locale.text(VIEW_HEAD_PROVIDER, "Provider / account"),
                    provider_field.into_any_element(),
                    &colors,
                ))
                .child(
                    div()
                        .flex()
                        .gap(px(9.))
                        .when(!wide_enough, |fields| fields.flex_col())
                        .child(model.flex_1().min_w_0())
                        .child(effort.when(wide_enough, |field| {
                            field.w(px(effort_width(self.locale))).flex_none()
                        })),
                )
        } else {
            div()
                .flex()
                .items_start()
                .gap(px(VIEW_GRID_GAP))
                .child(tier.w(px(VIEW_ROLE_WIDTH)).flex_none().pt(px(8.)))
                .child(provider_field.flex_1().min_w_0())
                .child(model_field.flex_1().min_w_0())
                .child(
                    div()
                        .w(px(effort_width(self.locale)))
                        .flex_none()
                        .child(effort_field),
                )
        };

        let mut meta = div().flex().flex_col().gap(px(4.)).min_w_0();
        let mut has_meta = false;
        if !row.target.is_empty() {
            meta = meta.child(
                div()
                    .text_size(px(10.))
                    .line_height(relative(1.55))
                    .text_color(rgba(colors.muted))
                    .whitespace_normal()
                    .child(row.target.clone()),
            );
            has_meta = true;
        }
        if let Some(note) = row.note.as_deref() {
            meta = meta.child(
                div()
                    .text_size(px(10.))
                    .line_height(relative(1.55))
                    .text_color(rgba(colors.muted))
                    .whitespace_normal()
                    .child(note.to_owned()),
            );
            has_meta = true;
        }
        if let Some(problem) = row.problem.as_deref() {
            meta = meta.child(self.problem_line(
                index,
                problem,
                row.retry_catalog,
                keyboard_focus,
                cx,
            ));
            has_meta = true;
        }

        let mut container = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .py(px(VIEW_ROW_PADDING_Y));
        if index < SEARCH_INDEX {
            container = container.border_b_1().border_color(rgba(colors.line));
        }
        if problem {
            container = container.bg(with_alpha(colors.danger_bg, 0.48));
        }
        container = container.child(top);
        if has_meta {
            if !narrow {
                meta = meta.ml(px(VIEW_ROLE_WIDTH + VIEW_GRID_GAP));
            }
            container = container.child(meta);
        }
        container.into_any_element()
    }

    fn problem_line(
        &self,
        index: usize,
        problem: &str,
        retry_catalog: bool,
        keyboard_focus: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = self.colors;
        let mut line = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(6.))
            .text_size(px(11.))
            .line_height(relative(1.55))
            .text_color(rgba(colors.view_error))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .child(problem.to_owned()),
            );
        if retry_catalog {
            line = line.child(self.retry_link(index + 1, keyboard_focus, cx));
        }
        line.into_any_element()
    }

    fn select_control(
        &mut self,
        row: usize,
        column: AssignmentColumn,
        select: &AssignmentSelect,
        problem: bool,
        saving: bool,
        keyboard_focus: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = self.colors;
        let enabled = select.enabled && !saving;
        let focus = self.controls[row][column.index()].clone();
        let open_here = self
            .open_menu
            .as_ref()
            .is_some_and(|menu| menu.row == row && menu.column == column);
        let label = assignment_display_label(select);
        let border = field_border(problem, open_here || focus.is_focused(window), &colors);

        let mut trigger = allocation_trigger(
            format!("claude-assignment-{row}-{}", column.index()),
            label,
            border,
            &colors,
        );
        let bounds_cell = self.trigger_bounds.clone();
        trigger = trigger.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, _, _| {
                    bounds_cell.borrow_mut()[row][column.index()] = Some(bounds);
                },
            )
            .absolute()
            .inset_0()
            .size_full(),
        );

        if !enabled {
            return trigger.opacity(0.55).into_any_element();
        }

        let click_select = select.clone();
        let key_select = select.clone();
        trigger = trigger
            .track_focus(&focus)
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, {
                let focus = focus.clone();
                move |_, window, cx| {
                    window.focus(&focus);
                    cx.stop_propagation();
                }
            })
            .on_click(cx.listener(move |this, event, window, cx| {
                if matches!(event, ClickEvent::Keyboard(_)) {
                    return;
                }
                cx.stop_propagation();
                this.toggle_select_menu(row, column, &click_select, window, cx);
            }))
            .on_key_down(cx.listener(move |this, event, window, cx| {
                this.select_control_key(row, column, &key_select, event, window, cx);
            }))
            .child(focus_ring_with(
                focus,
                7.,
                keyboard_focus,
                FocusRingStyle::Themed(colors.focus_ring),
            ));
        trigger.into_any_element()
    }

    fn manual_field(
        &self,
        index: usize,
        row: &AssignmentRow,
        saving: bool,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let colors = self.colors;
        let input = self.manual_inputs[index].clone();
        let focus = input.read(cx).focus.clone();
        let invalid = row.problem.is_some();

        if saving {
            let text = row
                .manual_model
                .clone()
                .unwrap_or_else(|| input.read(cx).text.clone());
            return div()
                .flex()
                .items_center()
                .w_full()
                .h(px(34.))
                .px(px(9.))
                .rounded(px(7.))
                .border_1()
                .border_color(field_border(invalid, false, &colors))
                .bg(rgba(colors.input))
                .text_size(px(12.))
                .text_color(rgba(colors.text))
                .opacity(0.55)
                .child(text)
                .into_any_element();
        }

        let focused = focus.is_focused(window);
        let field = div()
            .flex()
            .items_center()
            .w_full()
            .h(px(34.))
            .px(px(9.))
            .rounded(px(7.))
            .border_1()
            .border_color(field_border(invalid, focused, &colors))
            .bg(rgba(colors.input))
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, {
                let focus = focus.clone();
                move |_, window, cx| {
                    window.focus(&focus);
                    cx.stop_propagation();
                }
            })
            .child(input);
        field.into_any_element()
    }

    /// Copy a panel-owned manual value into the editor without fighting the
    /// user's cursor. The editor exposes no selection setter, so the write is
    /// performed through its input handler after the current render and only
    /// while the field is unfocused.
    fn sync_manual_input(
        &self,
        index: usize,
        desired: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.manual_inputs[index].clone();
        let current = input.read(cx);
        if current.text == desired || current.focus.is_focused(window) {
            return;
        }

        let desired = desired.to_owned();
        let view = cx.entity();
        window.defer(cx, move |window, cx| {
            let current = input.read(cx);
            if current.focus.is_focused(window) || current.text == desired {
                return;
            }
            let len = current.text.encode_utf16().count();
            view.update(cx, |this, _| this.manual_sync_suppress[index] = true);
            input.update(cx, |input, cx| {
                input.replace_text_in_range(Some(0..len), &desired, window, cx);
            });
        });
    }

    fn seed_manual_input(
        &self,
        index: usize,
        seed: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.manual_inputs[index].clone();
        if input.read(cx).text == seed {
            return;
        }
        let len = input.read(cx).text.encode_utf16().count();
        input.update(cx, |input, cx| {
            input.replace_text_in_range(Some(0..len), seed, window, cx);
        });
    }

    fn toggle_select_menu(
        &mut self,
        row: usize,
        column: AssignmentColumn,
        select: &AssignmentSelect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .open_menu
            .as_ref()
            .is_some_and(|menu| menu.row == row && menu.column == column)
        {
            self.close_menu(window, cx);
        } else {
            self.open_select_menu(row, column, select, window, cx);
        }
    }

    fn select_control_key(
        &mut self,
        row: usize,
        column: AssignmentColumn,
        select: &AssignmentSelect,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open_here = self
            .open_menu
            .as_ref()
            .is_some_and(|menu| menu.row == row && menu.column == column);
        if open_here {
            self.menu_key(event, window, cx);
            return;
        }
        let key = event.keystroke.key.as_str();
        if matches!(key, "enter" | "space" | "down") && !event.keystroke.modifiers.modified() {
            self.open_select_menu(row, column, select, window, cx);
            cx.stop_propagation();
        }
    }

    fn open_select_menu(
        &mut self,
        row: usize,
        column: AssignmentColumn,
        select: &AssignmentSelect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !select.enabled || select.items.is_empty() {
            return;
        }
        let active = select
            .items
            .iter()
            .position(|item| item.value == select.selected)
            .unwrap_or(0);
        let trigger_focus = self.controls[row][column.index()].clone();
        window.focus(&trigger_focus);
        self.open_menu = Some(OpenAssignmentMenu {
            row,
            column,
            active,
            trigger_focus,
            items: select.items.clone(),
            selected: select.selected.clone(),
        });
        self.menu_scroll.scroll_to_item(active);
        window.refresh();
        cx.notify();
    }

    fn menu_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some((len, active, row, column)) = self
            .open_menu
            .as_ref()
            .map(|menu| (menu.items.len(), menu.active, menu.row, menu.column))
        else {
            return;
        };
        let key = event.keystroke.key.as_str();
        match key {
            "escape" => {
                self.close_menu(window, cx);
                cx.stop_propagation();
            }
            "tab" => {
                // Restore the trigger and let the window move focus. Do not
                // stop propagation: Tab is a focus order operation, not a menu
                // selection.
                self.close_menu(window, cx);
            }
            "down" => {
                let next = if len == 0 { 0 } else { (active + 1) % len };
                self.set_menu_active(next, window, cx);
                cx.stop_propagation();
            }
            "up" => {
                let next = if len == 0 {
                    0
                } else {
                    (active + len - 1) % len
                };
                self.set_menu_active(next, window, cx);
                cx.stop_propagation();
            }
            "home" => {
                self.set_menu_active(0, window, cx);
                cx.stop_propagation();
            }
            "end" => {
                self.set_menu_active(len.saturating_sub(1), window, cx);
                cx.stop_propagation();
            }
            "enter" | "space" => {
                let value = self
                    .open_menu
                    .as_ref()
                    .and_then(|menu| menu.items.get(menu.active))
                    .map(|item| item.value.clone());
                if let Some(value) = value {
                    self.select_option(row, column, value, window, cx);
                }
                cx.stop_propagation();
            }
            _ => {
                // A list popup is modal for plain keys; never let a stray
                // shortcut fire behind it while it is open.
                cx.stop_propagation();
            }
        }
    }

    fn set_menu_active(&mut self, active: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.open_menu.as_mut() else {
            return;
        };
        if menu.items.is_empty() {
            return;
        }
        menu.active = active.min(menu.items.len() - 1);
        let active = menu.active;
        self.menu_scroll.scroll_to_item(active);
        window.refresh();
        cx.notify();
    }

    fn select_option(
        &mut self,
        row: usize,
        column: AssignmentColumn,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let menu = self.open_menu.take();
        let selected_before = menu
            .as_ref()
            .map(|menu| menu.selected.clone())
            .unwrap_or_default();

        if row == APPLY_ALL_INDEX {
            if let Some(menu) = &menu {
                window.focus(&menu.trigger_focus);
            }
            cx.emit(AssignmentAction::ApplyAll(value));
            window.refresh();
            cx.notify();
            return;
        }

        match column {
            AssignmentColumn::Provider => {
                self.manual_edit[row] = false;
                self.manual_sync_suppress[row] = false;
                if let Some(menu) = &menu {
                    window.focus(&menu.trigger_focus);
                }
                cx.emit(AssignmentAction::Provider(row, value));
            }
            AssignmentColumn::Model => {
                let manual = value == MANUAL_MODEL_SENTINEL;
                cx.emit(AssignmentAction::Model(row, value));
                if manual {
                    self.manual_sync_suppress[row] = false;
                    let was_manual =
                        self.manual_edit[row] || selected_before == MANUAL_MODEL_SENTINEL;
                    self.manual_edit[row] = true;
                    if !was_manual {
                        // The frozen manual field starts from the model that was
                        // selected before the sentinel (or empty for an unset
                        // row). Clearing is important: a previous manual value
                        // must not leak into a fresh selection.
                        let seed = if selected_before.is_empty()
                            || selected_before == MANUAL_MODEL_SENTINEL
                        {
                            String::new()
                        } else {
                            selected_before
                        };
                        self.seed_manual_input(row, &seed, window, cx);
                    }
                    let focus = self.manual_inputs[row].read(cx).focus.clone();
                    window.focus(&focus);
                } else {
                    self.manual_edit[row] = false;
                    self.manual_sync_suppress[row] = false;
                    if let Some(menu) = &menu {
                        window.focus(&menu.trigger_focus);
                    }
                }
            }
            AssignmentColumn::Effort => {
                if let Some(menu) = &menu {
                    window.focus(&menu.trigger_focus);
                }
                cx.emit(AssignmentAction::Effort(row, value));
            }
        }
        window.refresh();
        cx.notify();
    }

    fn retry_link(&self, slot: usize, keyboard_focus: bool, cx: &mut Context<Self>) -> AnyElement {
        let focus = self.retry_focus[slot].clone();
        assignment_link_button(
            SharedString::from(format!("claude-assignment-retry-{slot}")),
            self.locale.text(VIEW_RETRY, "Retry"),
            focus,
            keyboard_focus,
            &self.colors,
            cx,
            move |_, _, cx| {
                cx.emit(if slot == 0 {
                    AssignmentAction::Retry
                } else {
                    AssignmentAction::RetryCatalog(slot - 1)
                });
                cx.notify();
            },
        )
    }

    fn render_menu_backdrop(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let viewport = window.viewport_size();
        deferred(
            anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("claude-assignment-menu-backdrop")
                    .w(viewport.width)
                    .h(viewport.height)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.close_menu(window, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .on_scroll_wheel(|_, _, cx| cx.stop_propagation()),
            ),
        )
        .with_priority(100)
        .into_any_element()
    }

    fn render_menu(
        &self,
        open: &OpenAssignmentMenu,
        bounds: Bounds<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let colors = self.colors;
        let popup = self
            .skin
            .has_extended_settings_popover_backdrop()
            .then(|| self.skin.surface(SurfaceRole::Overlay));
        let hover = popup.map_or(colors.menu_selected_bg, |palette| palette.hover_bg);
        let viewport = window.viewport_size();
        let width = f32::from(bounds.size.width)
            .max(open.column.menu_min_width())
            .min((f32::from(viewport.width) - 16.).max(120.));
        let max_height = (f32::from(viewport.height) - 16.).min(300.).max(96.);

        let mut menu = div()
            .id("claude-assignment-menu")
            .w(px(width))
            .max_h(px(max_height))
            .flex()
            .flex_col()
            .p(px(4.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgba(popup.map_or(colors.line, |palette| palette.border)))
            .bg(rgba(popup.map_or(colors.menu, |palette| palette.background)))
            .shadow(vec![shadow(0x1a304b, 0.16, 8., 24.)])
            .overflow_y_scroll()
            .track_scroll(&self.menu_scroll)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation());

        for (index, option) in open.items.iter().enumerate() {
            let selected = option.value == open.selected;
            let active = index == open.active;
            let background = if selected {
                popup.map_or(colors.menu_selected_bg, |palette| palette.selected_bg)
            } else if active {
                popup.map_or(colors.menu_active_bg, |palette| palette.hover_bg)
            } else {
                popup.map_or(colors.panel, |palette| palette.background)
            };
            let label = if option.label.is_empty() {
                option.value.clone()
            } else {
                option.label.clone()
            };
            let value = option.value.clone();
            let row = open.row;
            let column = open.column;
            let item = div()
                .id(SharedString::from(format!(
                    "claude-assignment-option-{row}-{}-{index}",
                    column.index()
                )))
                .flex_none()
                .h(px(30.))
                .flex()
                .items_center()
                .px(px(9.))
                .gap(px(7.))
                .rounded(px(5.))
                .text_size(px(12.))
                .text_color(rgba(if selected {
                    popup.map_or(colors.menu_selected_text, |palette| palette.selected_text)
                } else {
                    popup.map_or(colors.text, |palette| palette.text)
                }))
                .bg(rgba(background))
                .hover(move |style| style.bg(rgba(if selected { background } else { hover })))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, event, window, cx| {
                    if matches!(event, ClickEvent::Keyboard(_)) {
                        return;
                    }
                    cx.stop_propagation();
                    this.select_option(row, column, value.clone(), window, cx);
                }))
                .children(
                    option
                        .provider_logo
                        .as_ref()
                        .map(|row| row.render(18., &self.skin)),
                )
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(label),
                );
            menu = menu.child(item);
        }

        let left = if open.row == APPLY_ALL_INDEX && bounds.left() + px(width + 8.) > viewport.width
        {
            bounds.right() - px(width)
        } else {
            bounds.left()
        };
        Some(
            deferred(
                anchored()
                    .position(point(left, bounds.bottom() + px(4.)))
                    .snap_to_window_with_margin(px(8.))
                    .child(super::mark_provider(menu, "allocation-menu", "", true)),
            )
            .with_priority(101)
            .into_any_element(),
        )
    }
}

fn with_alpha(color: u32, alpha: f32) -> Rgba {
    let mut color = rgba(color);
    color.a = alpha;
    color
}

pub(super) fn allocation_card(skin: &ResolvedSkin) -> Div {
    let colors = AssignmentColors::new(skin);
    div()
        .flex()
        .flex_col()
        .pt(px(2.))
        .px(px(14.))
        .rounded(px(10.))
        .border_1()
        .border_color(rgba(colors.line))
        .relative()
        .when(!skin.is_custom, |card| card.bg(rgba(colors.panel_muted)))
        .when(skin.is_custom, |card| {
            card.child(div().absolute().inset_0().child(paint_skin_fill(
                &skin.fills.settings_allocation_card_bg,
                10.,
            )))
        })
}

pub(super) fn agent_trigger(
    key: String,
    label: impl IntoElement,
    focused: bool,
    skin: &ResolvedSkin,
) -> Stateful<Div> {
    let colors = AssignmentColors::new(skin);
    allocation_trigger(key, label, field_border(false, focused, &colors), &colors)
}

fn allocation_trigger(
    key: String,
    label: impl IntoElement,
    border: Rgba,
    colors: &AssignmentColors,
) -> Stateful<Div> {
    div()
        .debug_selector(|| key.clone())
        .id(SharedString::from(key))
        .w_full()
        .h(px(34.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .px(px(9.))
        .rounded(px(7.))
        .border_1()
        .border_color(border)
        .bg(rgba(colors.input))
        .text_size(px(12.))
        .text_color(rgba(colors.text))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(label),
        )
        .child(icon("chevron-down", 12., colors.muted >> 8))
}

fn field_border(problem: bool, focused: bool, colors: &AssignmentColors) -> Rgba {
    if problem {
        rgba(colors.view_error)
    } else if focused {
        rgba(colors.accent)
    } else {
        rgba(colors.line_strong)
    }
}

fn assignment_display_label(select: &AssignmentSelect) -> String {
    if !select.label.is_empty() {
        return select.label.clone();
    }
    if let Some(item) = select
        .items
        .iter()
        .find(|item| item.value == select.selected)
    {
        return item.label.clone();
    }
    select.selected.clone()
}

fn assignment_labeled_field(
    label: &'static str,
    field: AnyElement,
    colors: &AssignmentColors,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(5.))
        .child(
            div()
                .text_size(px(10.))
                .font_weight(FontWeight(650.))
                .text_color(rgba(colors.muted))
                .child(label),
        )
        .child(field)
}

pub(super) fn assignment_action_button<T: 'static, F>(
    id: impl Into<SharedString>,
    label: &'static str,
    primary: bool,
    enabled: bool,
    focus: FocusHandle,
    keyboard_focus: bool,
    colors: &AssignmentColors,
    skin: &ResolvedSkin,
    cx: &mut Context<T>,
    activate: F,
) -> AnyElement
where
    F: Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
{
    let id = id.into();
    let base = div()
        .debug_selector(|| id.to_string())
        .id(id)
        .relative()
        .h(px(32.))
        .flex()
        .items_center()
        .justify_center()
        .px(px(14.))
        .rounded(px(7.))
        .border_1()
        .text_size(px(11.))
        .font_weight(FontWeight(650.))
        .whitespace_nowrap();

    let button = if primary {
        base.border_color(rgba(colors.primary_bg))
            .text_color(rgba(colors.primary_text))
            .when(skin.is_custom, |button| {
                button.group("settings-primary").child(
                    crate::settings_shell::skin_settings::primary_surface(skin, 7.),
                )
            })
            .when(!skin.is_custom, |button| button.bg(rgba(colors.primary_bg)))
    } else {
        base.border_color(rgba(colors.line_strong))
            .text_color(rgba(colors.text))
            .bg(rgba(colors.panel))
    };

    let button = button.child(div().relative().child(label));
    if !enabled {
        return button
            .opacity(0.5)
            .cursor(CursorStyle::Arrow)
            .into_any_element();
    }

    let button = if primary && !skin.is_custom {
        button
            .hover(move |style| style.bg(rgba(colors.primary_hover)))
            .cursor_pointer()
    } else {
        button
            .hover(move |style| {
                style
                    .border_color(rgba(colors.accent))
                    .text_color(rgba(colors.accent))
                    .bg(rgba(colors.secondary_hover_bg))
            })
            .cursor_pointer()
    };

    let activate: Rc<dyn Fn(&mut T, &mut Window, &mut Context<T>)> = Rc::new(activate);
    let key_activate = activate.clone();
    let click_activate = activate;
    let mouse_focus = focus.clone();
    button
        .relative()
        .track_focus(&focus)
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            window.focus(&mouse_focus);
            cx.stop_propagation();
        })
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space")
                && !event.keystroke.modifiers.modified()
            {
                cx.stop_propagation();
                key_activate(this, window, cx);
            }
        }))
        .on_click(cx.listener(move |this, event, window, cx| {
            if matches!(event, ClickEvent::Keyboard(_)) {
                return;
            }
            cx.stop_propagation();
            click_activate(this, window, cx);
        }))
        .child(focus_ring_with(
            focus,
            7.,
            keyboard_focus,
            FocusRingStyle::Themed(colors.focus_ring),
        ))
        .into_any_element()
}

fn assignment_link_button<F>(
    id: SharedString,
    label: &'static str,
    focus: FocusHandle,
    keyboard_focus: bool,
    colors: &AssignmentColors,
    cx: &mut Context<AssignmentView>,
    activate: F,
) -> AnyElement
where
    F: Fn(&mut AssignmentView, &mut Window, &mut Context<AssignmentView>) + 'static,
{
    let activate: Rc<dyn Fn(&mut AssignmentView, &mut Window, &mut Context<AssignmentView>)> =
        Rc::new(activate);
    let key_activate = activate.clone();
    let click_activate = activate;
    let mouse_focus = focus.clone();
    div()
        .id(id)
        .h(px(18.))
        .flex()
        .items_center()
        .px(px(2.))
        .text_size(px(11.))
        .font_weight(FontWeight(600.))
        .text_color(rgba(colors.accent))
        .cursor_pointer()
        .hover(move |style| style.text_color(rgba(colors.link_hover)))
        .relative()
        .track_focus(&focus)
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            window.focus(&mouse_focus);
            cx.stop_propagation();
        })
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space")
                && !event.keystroke.modifiers.modified()
            {
                cx.stop_propagation();
                key_activate(this, window, cx);
            }
        }))
        .on_click(cx.listener(move |this, event, window, cx| {
            if matches!(event, ClickEvent::Keyboard(_)) {
                return;
            }
            cx.stop_propagation();
            click_activate(this, window, cx);
        }))
        .child(label)
        .child(focus_ring_with(
            focus,
            4.,
            keyboard_focus,
            FocusRingStyle::Themed(colors.focus_ring),
        ))
        .into_any_element()
}

// Assignment preferences and runtime replies.

use matou_native_core::provider_launch::{ClaudeRoleAssignment, ClaudeRoleAssignments, EFFORTS};
use matou_native_runtime::protocol::{
    ClaudeModelCatalogReply, ClaudeModelCatalogResult, ClaudeRoleAssignmentsReply,
};
use serde_json::Value;

use crate::provider_settings::effort_label as assignment_effort_name;
use super::subscription_settings::{
    account_line as subscription_account_line, subscription_ready, subscription_status,
};
use crate::{
    provider_settings::ProviderSettings,
    rename_input::trim_name,
    runtime_bridge::{Command, ConnectionPhase, RuntimeCommands},
};

const SEARCH_INDEX: usize = ROLES.len();
const ASSIGNMENT_ROWS: usize = SEARCH_INDEX + 1;
const APPLY_ALL_INDEX: usize = ASSIGNMENT_ROWS;
const CHOOSE_MODEL: &str = "请选择模型";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Problem {
    Provider,
    Key,
    Account,
    Empty,
    Model,
    Catalog,
    Invalid,
    Effort,
}

impl Problem {
    fn localized(self, locale: InterfaceLocale) -> &'static str {
        locale.text(self.text(), match self {
            Self::Provider => "Provider no longer exists. Your selection was kept; choose another provider.",
            Self::Key => "API key is missing. Edit the provider first.",
            Self::Account => "Account is unavailable. Sign in again or choose another provider.",
            Self::Empty => "Choose or enter a model.",
            Self::Model => "Model is unavailable. Your selection was kept; choose another model.",
            Self::Catalog => "Model directory is unavailable. Please retry.",
            Self::Invalid => "Invalid model ID. Please check your input.",
            Self::Effort => "The selected reasoning effort is not supported by this model. Its value was kept; choose another effort.",
        })
    }

    fn text(self) -> &'static str {
        match self {
            Self::Provider => "供应商已不存在；原选择已保留，请重新选择。",
            Self::Key => "API Key 未配置，请先编辑供应商。",
            Self::Account => "账号已失效，请重新登录或选择其他供应商。",
            Self::Empty => "请选择或输入模型。",
            Self::Model => "模型已不可用；原选择已保留，请重新选择。",
            Self::Catalog => "模型目录暂不可用，请重试。",
            Self::Invalid => "模型 ID 无效，请检查输入。",
            Self::Effort => "当前模型不支持所选推理强度；原选择已保留，请重新选择。",
        }
    }
}

fn subscription(provider: &Value) -> bool {
    provider["subscription"].is_object()
}

pub(super) fn is_official_endpoint(endpoint: &str) -> bool {
    endpoint.strip_suffix('/').unwrap_or(endpoint) == "https://api.anthropic.com"
}

pub(super) fn official(provider: &Value) -> bool {
    provider["builtIn"] == true
        && provider.get("modelMetadata").is_none()
        && provider["endpoint"]
            .as_str()
            .is_some_and(is_official_endpoint)
}

pub(crate) fn catalog<'a>(provider: &'a Value, native: &'a [Value]) -> Option<&'a [Value]> {
    if official(provider) {
        return Some(native);
    }
    let models = provider["subscription"]
        .get("modelMetadata")
        .or_else(|| provider.get("modelMetadata"))
        .and_then(Value::as_array)
        .map(Vec::as_slice);
    if is_antigravity(provider) {
        return Some(models.unwrap_or_default());
    }
    models
}

fn model_name<'a>(models: &'a [Value], id: &'a str) -> &'a str {
    model_metadata(models, id)
        .and_then(|model| model["displayName"].as_str())
        .unwrap_or(id)
}

fn antigravity_groups<'a>(provider: &'a Value, native: &'a [Value]) -> Option<ModelGroups<'a>> {
    is_antigravity(provider)
        .then(|| ModelGroups::new(catalog(provider, native).unwrap_or_default()))
}

fn model_display_name(provider: &Value, native: &[Value], id: &str) -> String {
    antigravity_groups(provider, native)
        .and_then(|groups| groups.for_model(id).map(|choice| choice.label.clone()))
        .unwrap_or_else(|| model_name(catalog(provider, native).unwrap_or_default(), id).to_owned())
}

fn resolved_effort<'a>(
    provider: &Value,
    model: &str,
    effort: &'a str,
    native: &[Value],
) -> &'a str {
    if is_antigravity(provider)
        && let Some(level) = concrete_effort(catalog(provider, native).unwrap_or_default(), model)
    {
        return level;
    }
    effort
}

fn choose_row_model(
    row: &mut ClaudeRoleAssignment,
    model: &str,
    provider: Option<&Value>,
    inherited: &str,
    native: &[Value],
) {
    if let Some(provider) = provider
        && let Some(groups) = antigravity_groups(provider, native)
        && let Some(choice) = groups.for_selection(model)
        && let Some(variant) = choice.resolve_variant(resolved_effort(
            provider,
            &row.model,
            row.effort.as_deref().unwrap_or(inherited),
            native,
        ))
    {
        row.model = variant.id.into();
        row.effort = Some(variant.effort.into());
    } else {
        row.model = model.to_owned();
    }
}

fn choose_row_variant(
    row: &mut ClaudeRoleAssignment,
    effort: &str,
    provider: Option<&Value>,
    native: &[Value],
) -> bool {
    let Some(groups) = provider.and_then(|provider| antigravity_groups(provider, native)) else {
        return false;
    };
    let Some(choice) = groups
        .for_model(&row.model)
        .filter(|choice| choice.is_series())
    else {
        return false;
    };
    if let Some(variant) = choice.variant(effort) {
        row.model = variant.id.into();
        row.effort = Some(variant.effort.into());
    }
    true
}

fn normalize_target(target: &mut ClaudeRoleAssignment, providers: &[Value], native: &[Value]) {
    let original = target.effort.as_deref().unwrap_or("follow");
    if let Some(provider) = assignment_provider(providers, &target.provider_id) {
        let effort = resolved_effort(provider, &target.model, original, native);
        if effort != original {
            target.effort = Some(effort.into());
        }
    }
}

fn inherited_effort<'a>(provider: &'a Value, role: &str) -> &'a str {
    provider["effortMapping"][role]
        .as_str()
        .or_else(|| provider["reasoningEffort"].as_str())
        .filter(|effort| EFFORTS.contains(effort))
        .unwrap_or("follow")
}

/// Web search has no role mapping: an omitted effort inherits the provider's
/// global effort, while an explicit `follow` stays on the row and blocks that
/// inheritance.
fn global_effort(provider: &Value) -> &str {
    provider["reasoningEffort"]
        .as_str()
        .filter(|effort| EFFORTS.contains(effort))
        .unwrap_or("follow")
}

fn dedicated_search(provider:&Value)->bool {
    !subscription(provider) && provider["builtIn"]!=true && provider["endpoint"].as_str()
        .and_then(matou_native_core::provider_config::SearchService::for_provider).is_some()
}

fn native_search(provider: &Value) -> bool {
    subscription(provider)
        || dedicated_search(provider)
        || (provider["viaChat"] != true
            && !provider["upstreamProtocol"].is_string()
            && matou_native_core::provider_config::chat_fallback(provider, "claude-code").is_none()
            && matou_native_core::provider_config::upstream_fallback(provider, "claude-code").is_none())
}

fn search_models(provider: &Value, native: &[Value]) -> Vec<AssignmentOption> {
    if !native_search(provider) {
        return Vec::new();
    }
    // Reuse the tier directory behavior: with no authoritative directory the
    // startup/tier models stay as suggestions and manual ids remain allowed.
    // An existing but empty directory yields no fallback suggestions.
    let mut choices = available_models(provider, native);
    if let Some(rows) = catalog(provider, native) {
        choices.retain(|choice| !model_metadata(rows, &choice.value).is_some_and(|m| m["webSearch"] == false));
    }
    choices
}

fn effort_choices(provider: &Value, model: &str, native: &[Value]) -> Vec<&'static str> {
    if let Some(groups) = antigravity_groups(provider, native)
        && let Some(choice) = groups.for_model(model).filter(|choice| choice.is_series())
    {
        return choice.efforts().collect();
    }
    let levels = assignment_levels(provider, model, native);
    std::iter::once("follow").chain(levels.unwrap_or_default()).collect()
}

fn assignment_levels(provider: &Value, model: &str, native: &[Value]) -> Option<Vec<&'static str>> {
    use matou_native_core::provider_config::effort_options;
    if official(provider) {
        let mut source=provider.clone();
        source["modelMetadata"] = serde_json::json!([model_metadata(native,model)]);
        effort_options(&source, "claude-code", model)
    } else {
        effort_options(provider, "claude-code", model)
    }
}

// An old explicit choice is not a declaration. Keep it readable without
// suggesting that other unverified levels can be sent to this provider.
fn retain_effort(provider: &Value, model: &str, effort: &str, native: &[Value]) -> bool {
    effort_choices(provider, model, native).contains(&effort)
        || (assignment_levels(provider, model, native).is_none()
            && matches!(effort,"low"|"medium"|"high"|"xhigh"|"max"))
}

fn row_problem(
    provider: Option<&Value>,
    model: &str,
    effort: &str,
    assigned: bool,
    native: &[Value],
) -> Option<Problem> {
    let Some(provider) = provider else {
        return Some(Problem::Provider);
    };
    if subscription(provider) {
        // Only an authenticated account can back a Claude Code target. A
        // signed-out row keeps its saved mapping visible and points at relogin.
        if !subscription_ready(provider) {
            return Some(Problem::Account);
        }
    } else if !official(provider) && provider["hasApiKey"] != true {
        return Some(Problem::Key);
    }

    let official = official(provider);
    if official && native.is_empty() && (assigned || model.is_empty()) {
        return Some(Problem::Catalog);
    }
    let id = trim_name(model);
    if id.is_empty() {
        return Some(if assigned {
            Problem::Empty
        } else {
            Problem::Catalog
        });
    }
    if model.encode_utf16().count() > 240 || model.chars().any(|ch| ch.is_ascii_control()) {
        return Some(Problem::Invalid);
    }
    if let Some(models) = catalog(provider, native)
        && !(official && models.is_empty())
        && model_metadata(models, id).is_none()
    {
        return Some(Problem::Model);
    }
    let effort = resolved_effort(provider, id, effort, native);
    (!retain_effort(provider, id, effort, native)).then_some(Problem::Effort)
}

/// A web-search row is stricter than a tier row: the target must be a
/// Claude Code API Key target, and a manual model id is checked after trimming.
fn search_problem(
    provider: Option<&Value>,
    model: &str,
    effort: &str,
    native: &[Value],
) -> Option<Problem> {
    let Some(provider) = provider else {
        // A stored target whose provider was deleted keeps its old value.
        return Some(Problem::Provider);
    };
    // Subscription targets are valid for search once the account is signed in;
    // a signed-out target keeps its value and exposes the relogin entry.
    if subscription(provider) {
        if !subscription_ready(provider) {
            return Some(Problem::Account);
        }
    } else if !native_search(provider) {
        return Some(Problem::Provider);
    } else if provider["hasApiKey"] != true {
        return Some(Problem::Key);
    }
    if dedicated_search(provider) && model=="web-search" {return None;}
    // An existing but empty authoritative/native directory is reported before
    // the empty-model prompt, so the user is not asked to pick a model that
    // cannot exist yet.
    let directory = catalog(provider, native);
    if directory.is_some_and(|models| models.is_empty()) {
        return Some(Problem::Catalog);
    }
    let id = trim_name(model);
    if id.is_empty() {
        return Some(Problem::Empty);
    }
    if model.encode_utf16().count() > 240 || model.chars().any(|ch| ch.is_ascii_control()) {
        return Some(Problem::Invalid);
    }
    // After trimming both ends the frozen search validator rejects any
    // whitespace, Unicode control (including U+0085 and DEL) and an interior
    // BOM in the remaining value.
    if id
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace() || ch == '\u{feff}')
    {
        return Some(Problem::Invalid);
    }
    if let Some(models) = directory
        && model_metadata(models, id).is_none_or(|m| m["webSearch"] == false)
    {
        return Some(Problem::Model);
    }
    let effort = resolved_effort(provider, id, effort, native);
    (!retain_effort(provider, id, effort, native)).then_some(Problem::Effort)
}

fn search_patch(search: Option<&ClaudeRoleAssignment>) -> Option<Value> {
    match search {
        Some(target) => serde_json::to_value(target).ok(),
        None => Some(Value::Null),
    }
}

/// A search-row effort selection is always explicit, including `follow`.
/// Storing it prevents a later provider-global change from re-enabling
/// inheritance on a row the user deliberately set to follow.
fn store_search_effort(search: &mut Option<ClaudeRoleAssignment>, effort: &str) {
    if let Some(target) = search {
        target.effort = Some(effort.to_owned());
    }
}

fn account_caption(provider: Option<&Value>, locale: InterfaceLocale) -> String {
    let Some(provider) = provider else {
        return String::new();
    };
    if subscription(provider) {
        return subscription_account_line(provider, locale);
    }
    let endpoint = provider["endpoint"].as_str().unwrap_or_default();
    endpoint
        .strip_prefix("https://")
        .or_else(|| endpoint.strip_prefix("http://"))
        .unwrap_or(endpoint)
        .to_owned()
}

fn option(value: impl Into<String>, label: impl Into<String>) -> AssignmentOption {
    AssignmentOption {
        value: value.into(),
        label: label.into(),
        provider_logo: None,
    }
}

fn provider_option(provider: &Value, rows: &[Value], locale: InterfaceLocale) -> Option<AssignmentOption> {
    let id = provider["id"].as_str()?;
    Some(AssignmentOption {
        value: id.into(),
        label: format!("{} · {}", super::agent_settings::channel_name(provider, rows), super::agent_settings::route_badge(provider, "claude-code", locale)),
        provider_logo: Some(ProviderLogo::new(provider)),
    })
}

fn available_models(provider: &Value, native: &[Value]) -> Vec<AssignmentOption> {
    if let Some(groups) = antigravity_groups(provider, native) {
        return groups
            .choices
            .into_iter()
            .map(|choice| option(choice.value, choice.label))
            .collect();
    }
    if let Some(models) = catalog(provider, native) {
        let mut options: Vec<_> = models
            .iter()
            .filter_map(|model| {
                let id = model["id"].as_str()?;
                Some(option(id, model["displayName"].as_str().unwrap_or(id)))
            })
            .collect();
        for id in configured_long_context_models(provider, models) {
            if !options.iter().any(|entry| entry.value == id) {
                options.push(option(id, id));
            }
        }
        return options;
    }
    let mut models = Vec::new();
    if !subscription(provider) {
        let ids = std::iter::once(provider["model"].as_str()).chain(
            ROLES
                .into_iter()
                .map(|role| provider["modelMapping"][role].as_str()),
        );
        for id in ids.flatten().filter(|id| !matches!(*id, "" | "CLI 默认")) {
            if !models
                .iter()
                .any(|model: &AssignmentOption| model.value == id)
            {
                models.push(option(id, id));
            }
        }
    }
    models
}

fn allows_manual(provider: &Value) -> bool {
    !subscription(provider) && provider["builtIn"] != true && catalog(provider, &[]).is_none()
}

/// The search row only trusts an explicit directory. A built-in provider whose
/// endpoint was changed to a custom API is no longer `official`, so it can use
/// a manually typed model when it has no `modelMetadata` field.
fn allows_manual_search(provider: &Value) -> bool {
    !subscription(provider) && !official(provider) && provider.get("modelMetadata").is_none()
}

fn configured_model(provider: &Value) -> Option<&str> {
    provider["model"]
        .as_str()
        .filter(|id| !matches!(id.trim(), "" | "CLI 默认" | "__cli_default__"))
}

fn default_model<'a>(provider: &'a Value, role: &str, native: &'a [Value]) -> Option<&'a str> {
    if let Some(mapped) = provider["modelMapping"][role]
        .as_str()
        .filter(|id| !id.is_empty())
    {
        return Some(mapped);
    }
    if !official(provider) {
        return if role == "fable" {
            default_model(provider, "opus", native)
        } else if !subscription(provider) && catalog(provider, native).is_some() {
            configured_model(provider)
        } else {
            None
        };
    }
    let prefix = format!("claude-{role}-");
    model_metadata(native, role)
        .or_else(|| {
            native
                .iter()
                .find(|row| row["id"].as_str().is_some_and(|id| id.starts_with(&prefix)))
        })
        .and_then(|row| row["id"].as_str())
        .or_else(|| {
            (role == "fable")
                .then(|| default_model(provider, "opus", native))
                .flatten()
        })
}

fn select(items: Vec<AssignmentOption>, selected: &str, enabled: bool) -> AssignmentSelect {
    let label = items
        .iter()
        .find(|item| item.value == selected)
        .map(|item| item.label.clone())
        .unwrap_or_default();
    AssignmentSelect {
        label,
        enabled,
        items,
        selected: selected.into(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AssignmentRequest {
    Load,
    Save,
}

struct PendingAssignment {
    id: u64,
    generation: u64,
    operation: AssignmentRequest,
    all_provider_id: Option<String>,
}

#[derive(Default)]
enum NativeCatalog {
    #[default]
    Unrequested,
    Pending {
        id: u64,
        generation: u64,
    },
    Loaded(Vec<Value>),
}

impl NativeCatalog {
    fn models(&self) -> &[Value] {
        match self {
            Self::Loaded(models) => models,
            _ => &[],
        }
    }
}

pub(crate) struct ClaudeAssignments {
    commands: RuntimeCommands,
    pending: Option<PendingAssignment>,
    baseline: Option<ClaudeRoleAssignments>,
    draft: ClaudeRoleAssignments,
    search_baseline: Option<ClaudeRoleAssignment>,
    search_draft: Option<ClaudeRoleAssignment>,
    manual: [bool; ASSIGNMENT_ROWS],
    load_error: bool,
    save_error: bool,
    saved: bool,
    native_catalog: NativeCatalog,
}

impl ClaudeAssignments {
    pub(crate) fn new(commands: RuntimeCommands) -> Self {
        Self {
            commands,
            pending: None,
            baseline: None,
            draft: ClaudeRoleAssignments::new(),
            search_baseline: None,
            search_draft: None,
            manual: [false; ASSIGNMENT_ROWS],
            load_error: false,
            save_error: false,
            saved: false,
            native_catalog: NativeCatalog::default(),
        }
    }

    pub(crate) fn reset(&mut self) {
        let native_catalog = std::mem::take(&mut self.native_catalog);
        *self = Self::new(self.commands.clone());
        self.native_catalog = native_catalog;
    }

    fn send(
        &mut self,
        operation: AssignmentRequest,
        command: impl FnOnce(u64) -> Command,
    ) -> Option<u64> {
        let (generation, phase) = self.commands.connection();
        if self.pending.is_some() || phase != ConnectionPhase::Ready {
            return None;
        }
        let id = crate::provider_settings::next_provider_settings_request();
        self.commands.send_at(generation, command(id)).ok()?;
        self.pending = Some(PendingAssignment {
            id,
            generation,
            operation,
            all_provider_id: None,
        });
        Some(id)
    }

    pub(crate) fn load(&mut self) -> Option<u64> {
        if self.pending.is_some() {
            return None;
        }
        let request = self.send(AssignmentRequest::Load, |request_id| {
            Command::GetClaudeRoleAssignments { request_id }
        });
        self.load_error = request.is_none();
        request
    }

    pub(crate) fn expire(&mut self, request_id: u64) -> bool {
        if matches!(self.native_catalog, NativeCatalog::Pending { id, .. } if id == request_id) {
            self.native_catalog = NativeCatalog::Loaded(Vec::new());
            return true;
        }
        let Some(pending) = self.pending.take_if(|pending| pending.id == request_id) else {
            return false;
        };
        self.fail(pending.operation);
        true
    }

    pub(crate) fn invalidate_account_catalog(&mut self) {
        // Also discard the previous account's pending reply by its request ID.
        self.native_catalog = NativeCatalog::Unrequested;
    }

    pub(crate) fn load_catalog(
        &mut self,
        providers: &ProviderSettings,
        retry: bool,
    ) -> Option<u64> {
        if matches!(self.native_catalog, NativeCatalog::Pending { .. })
            || (!retry && !matches!(self.native_catalog, NativeCatalog::Unrequested))
        {
            return None;
        }
        let needed = providers.providers().iter().any(official);
        let (generation, phase) = self.commands.connection();
        if !needed || phase != ConnectionPhase::Ready {
            return None;
        }
        let id = crate::provider_settings::next_provider_settings_request();
        self.commands
            .send_at(
                generation,
                Command::GetClaudeModelCatalog { request_id: id },
            )
            .ok()?;
        self.native_catalog = NativeCatalog::Pending { id, generation };
        Some(id)
    }

    pub(crate) fn receive_catalog(&mut self, reply: ClaudeModelCatalogReply) {
        let NativeCatalog::Pending { id, generation } = self.native_catalog else {
            return;
        };
        if id != reply.request_id
            || self.commands.connection() != (generation, ConnectionPhase::Ready)
        {
            return;
        }
        // The protocol already uses the persisted metadata field names.
        let models = match reply.result {
            ClaudeModelCatalogResult::Models(models) => models
                .into_iter()
                .filter_map(|model| serde_json::to_value(model).ok())
                .collect(),
            ClaudeModelCatalogResult::Error(_) => Vec::new(),
        };
        self.native_catalog = NativeCatalog::Loaded(models);
    }

    pub(crate) fn native_catalog_models(&self) -> &[Value] {
        self.native_catalog.models()
    }

    pub(crate) fn saving(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| pending.operation == AssignmentRequest::Save)
    }

    pub(super) fn dirty(&self) -> bool {
        self.baseline.as_ref().is_some_and(|baseline| {
            baseline != &self.draft || self.search_baseline != self.search_draft
        })
    }

    /// A successful save can update the local compatibility selection and collapse the tiers.
    pub(crate) fn receive(
        &mut self,
        reply: ClaudeRoleAssignmentsReply,
    ) -> Option<(Option<String>, bool)> {
        let pending = self.pending.as_ref()?;
        if pending.id != reply.request_id
            || self.commands.connection() != (pending.generation, ConnectionPhase::Ready)
        {
            return None;
        }
        let pending = self.pending.take().expect("matching assignment request");
        let saved = pending.operation == AssignmentRequest::Save;
        let all = pending.all_provider_id;
        if saved
            && all.is_none()
            && reply.web_search.is_none()
            && self.search_baseline != self.search_draft
        {
            self.fail(pending.operation);
            return None;
        }
        let search = match reply.web_search {
            Some(search) => Some(search),
            None if saved => None,
            None => Some(None),
        };
        let Some(assignments) = reply.assignments.filter(|_| reply.error.is_none()) else {
            self.fail(pending.operation);
            return None;
        };
        if saved || !self.dirty() {
            self.draft = assignments.clone();
            self.manual[..SEARCH_INDEX].fill(false);
            if all.is_none()
                && let Some(search) = &search
            {
                self.search_draft = search.clone();
                self.manual[SEARCH_INDEX] = false;
            }
        }
        if let Some(search) = search {
            self.search_baseline = search;
        }
        let active = all.clone().or_else(|| {
            (assignments.len() == ROLES.len()).then(|| assignments["opus"].provider_id.clone())
        });
        self.baseline = Some(assignments);
        self.load_error = false;
        if saved {
            self.saved = true;
            self.save_error = false;
        }
        saved.then_some((active, all.is_some()))
    }

    pub(crate) fn connection_changed(&mut self, visible: bool) -> Option<u64> {
        let (generation, phase) = self.commands.connection();
        if matches!(self.native_catalog, NativeCatalog::Pending { generation: pending, .. }
            if pending != generation || phase != ConnectionPhase::Ready)
        {
            self.native_catalog = NativeCatalog::Loaded(Vec::new());
        }
        if !visible {
            return None;
        }
        if self.pending.as_ref().is_some_and(|pending| {
            pending.generation != generation || phase != ConnectionPhase::Ready
        }) {
            let pending = self.pending.take().expect("interrupted assignment request");
            self.fail(pending.operation);
            self.load_error = true;
        }
        if phase != ConnectionPhase::Ready {
            self.load_error = true;
        } else if self.pending.is_none() && self.load_error {
            return self.load();
        }
        None
    }

    fn fail(&mut self, operation: AssignmentRequest) {
        match operation {
            AssignmentRequest::Load => self.load_error = true,
            AssignmentRequest::Save => self.save_error = true,
        }
    }

    fn status(&self, providers: &ProviderSettings) -> AssignmentStatus {
        if self.commands.connection().1 != ConnectionPhase::Ready
            || self.load_error
            || providers.load_error().is_some()
        {
            AssignmentStatus::Disconnected
        } else if self.baseline.is_none()
            || providers.loading()
            || self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.operation == AssignmentRequest::Load)
        {
            AssignmentStatus::Loading
        } else if providers.providers().is_empty() {
            AssignmentStatus::Empty
        } else {
            AssignmentStatus::Ready
        }
    }

    pub(crate) fn ready(&self, providers: &ProviderSettings) -> bool {
        self.status(providers) == AssignmentStatus::Ready && !self.saving()
    }

    #[cfg(debug_assertions)]
    pub(super) fn probe_uniform_provider(&self, providers: &ProviderSettings) -> Option<String> {
        self.panel(providers)
            .single_provider
            .and_then(|row| row["id"].as_str().map(str::to_owned))
    }

    pub(crate) fn panel(&self, providers: &ProviderSettings) -> AssignmentPanel {
        self.panel_localized(providers, InterfaceLocale::default())
    }

    pub(crate) fn panel_localized(
        &self,
        providers: &ProviderSettings,
        locale: InterfaceLocale,
    ) -> AssignmentPanel {
        let status = self.status(providers);
        let saving = self.saving();
        let enabled = matches!(status, AssignmentStatus::Ready) && !saving;
        let rows = std::array::from_fn(|index| self.row(index, providers, enabled, locale));
        let can_save = enabled && self.dirty() && rows.iter().all(|row| row.problem.is_none());
        let single_provider = uniform_provider(&rows).and_then(|id| {
            providers
                .providers()
                .iter()
                .find(|provider| provider["id"] == id)
                .cloned()
        });
        let all_items: Vec<_> = providers
            .providers()
            .iter()
            .filter(|provider| {
                if subscription(provider) {
                    subscription_ready(provider)
                } else {
                    official(provider) || provider["hasApiKey"] == true
                }
            })
            .filter_map(|row| provider_option(row, providers.providers(), locale))
            .collect();
        let all_enabled = enabled && !all_items.is_empty();
        let selected = single_provider
            .as_ref()
            .and_then(|provider| provider["id"].as_str())
            .unwrap_or_default();
        let mut all_providers = select(all_items, selected, all_enabled);
        all_providers.label = locale.text("一键全切", "Apply to all").into();
        let session_window_note = matches!(status, AssignmentStatus::Ready)
            .then(|| {
                effective_session_window_note(
                    &self.draft,
                    providers.providers(),
                    providers.active_id(),
                    providers.compaction(),
                    self.native_catalog.models(),
                    locale,
                )
            })
            .flatten();
        let cross_family_tokenizer_note = matches!(status, AssignmentStatus::Ready)
            .then(|| {
                effective_cross_family_tokenizer_note(
                    &self.draft,
                    providers.providers(),
                    providers.active_id(),
                    self.native_catalog.models(),
                    locale,
                )
            })
            .flatten();
        AssignmentPanel {
            locale,
            rows,
            status,
            can_save,
            can_restore: self.dirty(),
            single_provider,
            all_providers,
            saving,
            saved: self.saved,
            save_error: self.save_error,
            session_window_note,
            cross_family_tokenizer_note,
        }
    }

    fn active_provider<'a>(&self, providers: &'a ProviderSettings) -> Option<&'a Value> {
        providers
            .providers()
            .iter()
            .find(|row| row["id"].as_str() == providers.active_id())
    }

    fn effective_id<'a>(
        &self,
        role: &str,
        assignments: &'a ClaudeRoleAssignments,
        providers: &'a ProviderSettings,
    ) -> Option<&'a str> {
        let role = claude_effective_role(role, assignments, self.active_provider(providers));
        assignments
            .get(role)
            .map(|row| row.provider_id.as_str())
            .or(providers.active_id())
    }

    pub(crate) fn used_tiers(&self, id: &str, providers: &ProviderSettings) -> Vec<&'static str> {
        self.baseline.as_ref().map_or_else(Vec::new, |saved| {
            provider_tiers(
                saved,
                self.active_provider(providers),
                providers.active_id(),
                id,
            )
        })
    }

    pub(crate) fn provider_in_use(&self, id: &str, providers: &ProviderSettings) -> bool {
        self.baseline.is_none() || self.references_provider(id, providers)
    }

    // Loading blocks deletion but does not establish a reference.
    pub(super) fn references_provider(&self, id: &str, providers: &ProviderSettings) -> bool {
        !self.used_tiers(id, providers).is_empty()
            || self.draft.values().any(|target| target.provider_id == id)
            || self
                .search_draft
                .as_ref()
                .is_some_and(|target| target.provider_id == id)
            || self
                .search_baseline
                .as_ref()
                .is_some_and(|target| target.provider_id == id)
            || providers
                .compaction()
                .is_some_and(|row| row["mode"] == "custom" && row["providerId"] == id)
    }

    fn row_provider<'a>(&self, index: usize, providers: &'a ProviderSettings) -> Option<&'a Value> {
        let id = if index == SEARCH_INDEX {
            self.search_draft.as_ref()?.provider_id.as_str()
        } else {
            self.effective_id(ROLES[index], &self.draft, providers)?
        };
        providers
            .providers()
            .iter()
            .find(|provider| provider["id"] == id)
    }

    fn recommended_target(
        &self,
        provider: &Value,
        role: &str,
        allow_global_model: bool,
    ) -> ClaudeRoleAssignment {
        let native = self.native_catalog.models();
        let model = default_model(provider, role, native)
            .or_else(|| {
                (allow_global_model && !official(provider) && !subscription(provider))
                    .then(|| configured_model(provider))
                    .flatten()
            })
            .unwrap_or_default();
        let effort_role = if role == "fable"
            && provider["modelMapping"]["fable"]
                .as_str()
                .is_none_or(str::is_empty)
        {
            "opus"
        } else {
            role
        };
        let effort = resolved_effort(
            provider,
            model,
            inherited_effort(provider, effort_role),
            native,
        );
        ClaudeRoleAssignment {
            provider_id: provider["id"].as_str().unwrap_or_default().into(),
            model: model.into(),
            effort: Some(
                if retain_effort(provider, model, effort, native) {
                    effort
                } else {
                    "follow"
                }
                .into(),
            ),
        }
    }

    fn tier_target(
        &self,
        index: usize,
        providers: &ProviderSettings,
    ) -> Option<ClaudeRoleAssignment> {
        let role =
            claude_effective_role(ROLES[index], &self.draft, self.active_provider(providers));
        if let Some(target) = self.draft.get(role) {
            let mut target = target.clone();
            if role != ROLES[index] && target.effort.is_none() {
                let provider = self.row_provider(index, providers)?;
                target.effort = Some(inherited_effort(provider, role).into());
            }
            return Some(target);
        }
        let provider = self.row_provider(index, providers)?;
        Some(self.recommended_target(provider, role, true))
    }

    pub(crate) fn uses_native_catalog(&self, index: usize, providers: &ProviderSettings) -> bool {
        index <= SEARCH_INDEX && self.row_provider(index, providers).is_some_and(official)
    }

    fn row(
        &self,
        index: usize,
        providers: &ProviderSettings,
        enabled: bool,
        locale: InterfaceLocale,
    ) -> AssignmentRow {
        if index == SEARCH_INDEX {
            return self.search_row(providers, enabled, locale);
        }
        let role = ROLES[index];
        let tier = CLAUDE_ROLE_LABELS[index];
        let provider = self.row_provider(index, providers);
        let provider_value = provider.unwrap_or(&Value::Null);
        let native = self.native_catalog.models();
        let resolved = self.tier_target(index, providers);
        let provider_id = self
            .effective_id(role, &self.draft, providers)
            .unwrap_or_default();
        let model = resolved.as_ref().map_or("", |target| target.model.as_str());
        let effort = resolved
            .as_ref()
            .and_then(|target| target.effort.as_deref())
            .unwrap_or_else(|| inherited_effort(provider_value, role));
        let effort = resolved_effort(provider_value, model, effort, native);
        let groups = antigravity_groups(provider_value, native);
        let choice = groups.as_ref().and_then(|groups| groups.for_model(model));
        let model_selection = choice.map_or(model, |choice| choice.value.as_str());
        let assigned = self.draft.contains_key(role);
        let problem = row_problem(provider, model, effort, assigned, native)
            .filter(|problem| assigned || *problem != Problem::Catalog);
        let can_edit = enabled
            && provider
                .is_some_and(|provider| !subscription(provider) || subscription_ready(provider));
        let manual_allowed = provider.is_some_and(allows_manual);
        let mut models = available_models(provider_value, native);
        let unavailable_model =
            !model.is_empty() && !models.iter().any(|item| item.value == model_selection);
        let manual = manual_allowed && (self.manual[index] || unavailable_model);
        let model_summary = if model.is_empty() {
            if assigned {
                locale.text(CHOOSE_MODEL, "Choose a model").to_owned()
            } else {
                locale.text("CLI 默认", "CLI default").to_owned()
            }
        } else {
            choice.map_or_else(
                || {
                    model_name(catalog(provider_value, native).unwrap_or_default(), model)
                        .to_owned()
                },
                |choice| choice.label.clone(),
            )
        };
        if model.is_empty() || unavailable_model && !manual {
            models.insert(0, option(model, &model_summary));
        }
        if manual_allowed {
            models.push(option(
                MANUAL_MODEL_SENTINEL,
                locale.text("手动填写模型 ID…", "Enter a model ID…"),
            ));
        }
        let mut efforts: Vec<_> = effort_choices(provider_value, model, native)
            .into_iter()
            .map(|level| option(level, assignment_effort_name(level, locale)))
            .collect();
        if !efforts.iter().any(|item| item.value == effort) {
            efforts.push(option(
                effort,
                format!(
                    "{} {}",
                    assignment_effort_name(effort, locale),
                    if assignment_levels(provider_value,model,native).is_none(){locale.text("（未确认）","(unverified)")}else{locale.text("（不支持）", "(unsupported)")}
                ),
            ));
        }
        let mut options: Vec<_> = providers
            .providers()
            .iter()
            .filter_map(|row| provider_option(row, providers.providers(), locale))
            .collect();
        if provider.is_none() && !provider_id.is_empty() {
            options.push(option(
                provider_id,
                format!("{provider_id} · {}", locale.text("不可用", "Unavailable")),
            ));
        }
        AssignmentRow {
            tier,
            provider: select(options, provider_id, enabled),
            provider_logo: provider.map(ProviderLogo::new),
            model_summary,
            account: account_caption(provider, locale),
            model: select(
                models,
                if manual {
                    MANUAL_MODEL_SENTINEL
                } else {
                    model_selection
                },
                can_edit
                    && (manual_allowed
                        || !model.is_empty()
                        || catalog(provider_value, native)
                            .is_some_and(|models| !models.is_empty())),
            ),
            effort: if efforts.len()==1 && efforts[0].value=="follow" && !model.is_empty() {
                let label=if assignment_levels(provider_value,model,native).is_none() {locale.text("档位未确认", "Unverified")} else {locale.text("模型默认", "Model default")};
                select(vec![option("follow",label)],"follow",false)
            } else {select(efforts, effort, can_edit && !model.is_empty())},
            manual_model: manual.then(|| model.to_owned()),
            target: String::new(),
            note: None,
            problem: problem.map(|problem| problem.localized(locale).to_owned()),
            retry_catalog: problem == Some(Problem::Catalog),
            relogin: provider
                .filter(|provider| {
                    subscription(provider) && subscription_status(provider) == "needs-sign-in"
                })
                .and_then(|provider| provider["id"].as_str())
                .map(str::to_owned),
        }
    }

    /// The final row is an independent web-search target. It is unassigned by
    /// default and does not fall back to the active provider in the editor.
    fn search_row(
        &self,
        providers: &ProviderSettings,
        enabled: bool,
        locale: InterfaceLocale,
    ) -> AssignmentRow {
        let assigned = self.search_draft.as_ref();
        let provider_id = assigned.map(|row| row.provider_id.as_str());
        let provider = self.row_provider(SEARCH_INDEX, providers);
        let provider_value = provider.unwrap_or(&Value::Null);
        let provider_name = provider_value["name"]
            .as_str()
            .or(provider_id)
            .unwrap_or("—");
        let native = self.native_catalog.models();
        let choices = search_models(provider_value, native);
        let selected = assigned.map(|row| row.model.as_str()).unwrap_or_default();
        let effort = assigned
            .and_then(|row| row.effort.as_deref())
            .unwrap_or_else(|| global_effort(provider_value));
        let effort = resolved_effort(provider_value, selected, effort, native);
        let groups = antigravity_groups(provider_value, native);
        let choice = groups
            .as_ref()
            .and_then(|groups| groups.for_model(selected));
        let model_value = choice.map_or(selected, |choice| choice.value.as_str());
        // With no authoritative directory the startup/tier models stay as
        // suggestions and a manual id is allowed; validation only trusts an
        // existing authoritative or native directory.
        let manual_allowed = provider.is_some_and(allows_manual_search);
        let unavailable_model =
            !selected.is_empty() && !choices.iter().any(|model| model.value == model_value);
        let manual = manual_allowed && (self.manual[SEARCH_INDEX] || unavailable_model);
        let problem = assigned.and_then(|_| search_problem(provider, selected, effort, native));
        let selectable = enabled
            && assigned.is_some()
            && provider.is_some_and(|provider| {
                native_search(provider) && (!subscription(provider) || subscription_ready(provider))
            });
        // An old search assignment may refer to a chat-converted API provider.
        // Its identity stays visible for removal but cannot authorize a new search.
        let incompatible = provider.is_some_and(|row| !native_search(row));

        let mut provider_items = vec![option(
            "",
            locale.text(VIEW_SEARCH_UNASSIGNED, "Unassigned"),
        )];
        if let Some(id) = provider_id.filter(|_| provider.is_none()) {
            provider_items.push(option(
                id,
                format!("{id} · {}", locale.text("不可用", "Unavailable")),
            ));
        }
        provider_items.extend(providers.providers().iter().filter_map(|provider| {
            if !native_search(provider) { return None; }
            let id = provider["id"].as_str()?;
            Some(option(
                id,
                super::agent_settings::channel_name(provider, providers.providers()),
            ))
        }));

        let mut model_items = vec![option("", locale.text(CHOOSE_MODEL, "Choose a model"))];
        let model_selection = if assigned.is_none() {
            model_items[0].label = locale.text(VIEW_SEARCH_UNASSIGNED, "Unassigned").into();
            ""
        } else {
            if unavailable_model && !manual {
                model_items.push(option(
                    selected,
                    format!("{selected} · {}", locale.text("不可用", "Unavailable")),
                ));
            }
            model_items.extend(choices);
            if manual_allowed {
                model_items.push(option(
                    MANUAL_MODEL_SENTINEL,
                    locale.text("手动填写模型 ID…", "Enter a model ID…"),
                ));
            }
            if manual {
                MANUAL_MODEL_SENTINEL
            } else {
                model_value
            }
        };

        let mut efforts: Vec<_> = effort_choices(provider_value, selected, native)
            .into_iter()
            .map(|level| option(level, assignment_effort_name(level, locale)))
            .collect();
        if !efforts.iter().any(|item| item.value == effort) {
            efforts.push(option(
                effort,
                format!(
                    "{} {}",
                    assignment_effort_name(effort, locale),
                    locale.text("（不支持）", "(unsupported)")
                ),
            ));
        }
        let effort_selection = if assigned.is_none() {
            efforts = vec![option(
                "",
                locale.text(VIEW_SEARCH_UNASSIGNED, "Unassigned"),
            )];
            ""
        } else {
            effort
        };

        let target = if assigned.is_none() {
            locale
                .text(
                    VIEW_SEARCH_FOLLOW_TIER,
                    "Unassigned: search requests use the current tier provider",
                )
                .into()
        } else {
            let target_model = choice.map_or_else(
                || {
                    model_name(
                        catalog(provider_value, native).unwrap_or_default(),
                        selected,
                    )
                },
                |choice| choice.label.as_str(),
            );
            let mut target = format!(
                "{}{provider_name} · {target_model}",
                locale.text("当前目标：", "Current target: ")
            );
            if effort != "follow" {
                target.push_str(" · ");
                target.push_str(assignment_effort_name(effort, locale));
            }
            target
        };

        if dedicated_search(provider_value) && assigned.is_some() {
            return AssignmentRow {
                tier:locale.text(VIEW_SEARCH_TIER,"Web search"),provider_logo:None,model_summary:String::new(),
                provider:select(provider_items,provider_id.unwrap_or_default(),enabled),account:String::new(),
                model:select(vec![option("",locale.text("无需选择模型","No model required"))],"",false),
                effort:select(vec![option("",locale.text("不支持调整","Not adjustable"))],"",false),
                manual_model:None,target:format!("{provider_name} · {}",locale.text("独立搜索","Search API")),
                note:Some(locale.text("只发送搜索词，需开通搜索权限，可能产生费用。","Only the query is sent. Search access required; charges may apply.").into()),
                problem:problem.map(|p|p.localized(locale).to_owned()),retry_catalog:false,relogin:None,
            };
        }
        let mut search_provider = select(provider_items, provider_id.unwrap_or_default(), enabled);
        if incompatible {
            search_provider.label = format!("{provider_name} · {}", locale.text("不可用", "Unavailable"));
        }
        AssignmentRow {
            tier: locale.text(VIEW_SEARCH_TIER, "Web search"),
            provider_logo: None,
            model_summary: String::new(),
            provider: search_provider,
            account: if assigned.is_some() {
                account_caption(provider, locale)
            } else {
                String::new()
            },
            model: select(model_items, if incompatible { selected } else { model_selection }, selectable),
            effort: select(efforts, effort_selection, selectable),
            manual_model: manual.then(|| selected.to_owned()),
            target,
            note: Some(locale.text(VIEW_SEARCH_NOTE, "Search requests include the current conversation content and are sent to that provider.").into()),
            problem: if incompatible {
                Some(locale.text("请选择支持网页搜索的原生接口，或清除这项分配。", "Select a native search endpoint or clear this assignment.").into())
            } else {
                problem.map(|problem| problem.localized(locale).to_owned())
            },
            retry_catalog: problem == Some(Problem::Catalog),
            relogin: (problem == Some(Problem::Account))
                .then(|| {
                    provider
                        .and_then(|provider| provider["id"].as_str())
                        .map(str::to_owned)
                })
                .flatten(),
        }
    }

    pub(crate) fn change(&mut self, action: &AssignmentAction, providers: &ProviderSettings) {
        if self.saving() {
            return;
        }
        // Fable was implicit for older configurations. Pin its saved target
        // when changing Opus so a single-tier edit stays on that tier.
        let legacy_fable = if !self.draft.contains_key("fable")
            && matches!(
                action,
                AssignmentAction::Provider(0, _)
                    | AssignmentAction::Model(0, _)
                    | AssignmentAction::Manual(0, _)
                    | AssignmentAction::Effort(0, _)
            ) {
            self.tier_target(1, providers)
                .filter(|target| self.valid_target(target, providers))
        } else {
            None
        };
        if matches!(action, AssignmentAction::Restore) && self.baseline.is_some() {
            self.draft = self.baseline.clone().unwrap_or_default();
            self.search_draft = self.search_baseline.clone();
            self.manual = [false; ASSIGNMENT_ROWS];
        } else if !matches!(self.status(providers), AssignmentStatus::Ready) {
            return;
        } else {
            match action {
                AssignmentAction::ApplyAll(id) => {
                    let Some(provider) = providers
                        .providers()
                        .iter()
                        .find(|row| row["id"] == id.as_str())
                    else {
                        return;
                    };
                    if subscription(provider) && !subscription_ready(provider)
                        || !subscription(provider)
                            && !official(provider)
                            && provider["hasApiKey"] != true
                    {
                        return;
                    }
                    for role in ROLES {
                        let target = self.recommended_target(provider, role, false);
                        self.draft.insert(role.to_owned(), target);
                    }
                    self.manual[..SEARCH_INDEX].fill(false);
                }
                AssignmentAction::Provider(index, id) => {
                    let index = *index;
                    if index == SEARCH_INDEX {
                        if self
                            .search_draft
                            .as_ref()
                            .map_or("", |row| row.provider_id.as_str())
                            == id
                        {
                            return;
                        }
                        if !id.is_empty() && !assignment_provider(providers.providers(), id).is_some_and(native_search) {
                            return;
                        }
                        self.manual[SEARCH_INDEX] = false;
                        self.search_draft = if id.is_empty() {
                            None
                        } else {
                            let service=assignment_provider(providers.providers(),id).is_some_and(dedicated_search);
                            Some(ClaudeRoleAssignment {
                                provider_id: id.clone(),
                                model: if service {"web-search".into()} else {String::new()},
                                effort: service.then(||"follow".into()),
                            })
                        };
                    } else {
                        let Some(role) = ROLES.get(index).copied() else {
                            return;
                        };
                        if self.effective_id(role, &self.draft, providers) == Some(id.as_str()) {
                            return;
                        }
                        let Some(provider) = providers
                            .providers()
                            .iter()
                            .find(|row| row["id"] == id.as_str())
                        else {
                            return;
                        };
                        self.manual[index] = false;
                        let target = self.recommended_target(provider, role, true);
                        self.draft.insert(role.into(), target);
                    }
                }
                AssignmentAction::Model(index, model) => {
                    let index = *index;
                    if index == SEARCH_INDEX {
                        let manual = model == MANUAL_MODEL_SENTINEL
                            && self.search_draft.as_ref().is_some_and(|row| {
                                providers
                                    .providers()
                                    .iter()
                                    .find(|provider| provider["id"] == row.provider_id)
                                    .is_some_and(allows_manual_search)
                            });
                        let Some(row) = self.search_draft.as_mut() else {
                            return;
                        };
                        self.manual[SEARCH_INDEX] = manual;
                        if manual || row.model == *model {
                            return;
                        }
                        let provider = assignment_provider(providers.providers(), &row.provider_id);
                        choose_row_model(
                            row,
                            model,
                            provider,
                            provider.map_or("follow", global_effort),
                            self.native_catalog.models(),
                        );
                    } else {
                        let Some(role) = ROLES.get(index).copied() else {
                            return;
                        };
                        if !self.draft.contains_key(role)
                            && let Some(target) = self.tier_target(index, providers)
                        {
                            self.draft.insert(role.into(), target);
                        }
                        if let Some(row) = self.draft.get_mut(role) {
                            self.manual[index] = model == MANUAL_MODEL_SENTINEL
                                && providers
                                    .providers()
                                    .iter()
                                    .find(|provider| provider["id"] == row.provider_id)
                                    .is_some_and(allows_manual);
                            if self.manual[index] || row.model == *model {
                                return;
                            }
                            let provider =
                                assignment_provider(providers.providers(), &row.provider_id);
                            choose_row_model(
                                row,
                                model,
                                provider,
                                provider
                                    .map_or("follow", |provider| inherited_effort(provider, role)),
                                self.native_catalog.models(),
                            );
                        }
                    }
                }
                AssignmentAction::Manual(index, model) => {
                    let index = *index;
                    if index == SEARCH_INDEX {
                        let Some(row) = self.search_draft.as_mut() else {
                            return;
                        };
                        if row.model == *model {
                            return;
                        }
                        self.manual[SEARCH_INDEX] = true;
                        row.model.clone_from(model);
                    } else {
                        let Some(role) = ROLES.get(index).copied() else {
                            return;
                        };
                        if !self.draft.contains_key(role)
                            && let Some(target) = self.tier_target(index, providers)
                        {
                            self.draft.insert(role.into(), target);
                        }
                        if let Some(row) = self.draft.get_mut(role) {
                            if row.model == *model {
                                return;
                            }
                            self.manual[index] = true;
                            row.model.clone_from(model);
                        }
                    }
                }
                AssignmentAction::Effort(index, effort) => {
                    let index = *index;
                    if index == SEARCH_INDEX {
                        let Some(row) = &mut self.search_draft else {
                            return;
                        };
                        let provider = assignment_provider(providers.providers(), &row.provider_id);
                        if !choose_row_variant(row, effort, provider, self.native_catalog.models())
                        {
                            // Keep an explicit follow even when the provider's
                            // current global effort is also follow, so a later
                            // global change cannot make this row inherit again.
                            store_search_effort(&mut self.search_draft, effort);
                        }
                    } else {
                        let Some(role) = ROLES.get(index).copied() else {
                            return;
                        };
                        if !self.draft.contains_key(role)
                            && let Some(target) = self.tier_target(index, providers)
                        {
                            self.draft.insert(role.into(), target);
                        }
                        if let Some(row) = self.draft.get_mut(role) {
                            let provider =
                                assignment_provider(providers.providers(), &row.provider_id);
                            if !choose_row_variant(
                                row,
                                effort,
                                provider,
                                self.native_catalog.models(),
                            ) {
                                let inherited = provider
                                    .map_or("follow", |provider| inherited_effort(provider, role));
                                row.effort = if effort == "follow" && inherited == "follow" {
                                    None
                                } else {
                                    Some(effort.clone())
                                };
                            }
                        }
                    }
                }
                _ => return,
            }
        }
        if let Some(fable) = legacy_fable {
            self.draft.insert("fable".into(), fable);
        }
        self.saved = false;
        self.save_error = false;
    }

    pub(crate) fn save(&mut self, providers: &ProviderSettings) -> Option<u64> {
        if !self.panel(providers).can_save {
            return None;
        }
        let mut assignments = self.draft.clone();
        for (index, role) in ROLES.into_iter().enumerate() {
            if !assignments.contains_key(role)
                && let Some(target) = self.tier_target(index, providers)
                && self.valid_target(&target, providers)
            {
                assignments.insert(role.into(), target);
            }
        }
        let native = self.native_catalog.models();
        for target in assignments.values_mut() {
            normalize_target(target, providers.providers(), native);
        }
        let search = if self.search_draft != self.search_baseline {
            let mut target = self.search_draft.clone();
            if let Some(target) = &mut target {
                normalize_target(target, providers.providers(), native);
            }
            search_patch(target.as_ref())
        } else {
            None
        };
        self.save_allocation(assignments, search, None)
    }

    pub(crate) fn apply_all(&mut self, id: &str, providers: &ProviderSettings) -> Option<u64> {
        if self.status(providers) != AssignmentStatus::Ready || self.saving() {
            return None;
        }
        let provider = providers.providers().iter().find(|row| row["id"] == id)?;
        if (subscription(provider) && !subscription_ready(provider))
            || (!subscription(provider) && !official(provider) && provider["hasApiKey"] != true)
        {
            return None;
        }
        let assignments = self.recommended_all(provider);
        self.save_allocation(assignments, None, Some(id.to_owned()))
    }

    fn recommended_all(&self, provider: &Value) -> ClaudeRoleAssignments {
        ROLES
            .into_iter()
            .map(|role| {
                let target = self.recommended_target(provider, role, false);
                row_problem(
                    Some(provider),
                    &target.model,
                    target.effort.as_deref().unwrap_or("follow"),
                    true,
                    self.native_catalog.models(),
                )
                .is_none()
                .then_some((role.to_owned(), target))
            })
            .collect::<Option<_>>()
            .unwrap_or_default()
    }

    fn valid_target(&self, target: &ClaudeRoleAssignment, providers: &ProviderSettings) -> bool {
        let provider = providers
            .providers()
            .iter()
            .find(|row| row["id"] == target.provider_id);
        row_problem(
            provider,
            &target.model,
            target.effort.as_deref().unwrap_or("follow"),
            true,
            self.native_catalog.models(),
        )
        .is_none()
    }

    fn save_allocation(
        &mut self,
        assignments: ClaudeRoleAssignments,
        web_search: Option<Value>,
        all_provider_id: Option<String>,
    ) -> Option<u64> {
        self.saved = false;
        self.save_error = false;
        let request = serde_json::to_value(assignments)
            .ok()
            .and_then(|assignments| {
                self.send(AssignmentRequest::Save, |request_id| {
                    Command::SaveClaudeAllocation {
                        request_id,
                        assignments,
                        web_search,
                        all_provider_id: all_provider_id.clone(),
                    }
                })
            });
        if let Some(pending) = &mut self.pending
            && request.is_some()
        {
            pending.all_provider_id = all_provider_id;
        }
        self.save_error = request.is_none();
        request
    }

    #[cfg(any(test, debug_assertions))]
    pub(crate) fn diagnostics(&self) -> (bool, bool, bool, bool) {
        (self.dirty(), self.saving(), self.saved, self.save_error)
    }
}

fn provider_tiers(
    assignments: &ClaudeRoleAssignments,
    active: Option<&Value>,
    active_id: Option<&str>,
    id: &str,
) -> Vec<&'static str> {
    ROLES
        .into_iter()
        .zip(CLAUDE_ROLE_LABELS)
        .filter_map(|(role, label)| {
            let role = claude_effective_role(role, assignments, active);
            (assignments
                .get(role)
                .map(|row| row.provider_id.as_str())
                .or(active_id)
                == Some(id))
            .then_some(label)
        })
        .collect()
}

fn uniform_provider(rows: &[AssignmentRow; ASSIGNMENT_ROWS]) -> Option<&str> {
    let id = rows[0].provider.selected.as_str();
    (!id.is_empty()
        && rows[..SEARCH_INDEX]
            .iter()
            .all(|row| row.provider.selected == id))
    .then_some(id)
}

struct ResolvedWindowTarget {
    tier_label: &'static str,
    model_label: String,
    window: u64,
    dedup_with_opus: bool,
}

fn assignment_provider<'a>(providers: &'a [Value], id: &str) -> Option<&'a Value> {
    providers
        .iter()
        .find(|provider| provider["id"].as_str() == Some(id))
}

fn effective_assignment_model<'a>(
    role: &str,
    draft: &'a ClaudeRoleAssignments,
    providers: &'a [Value],
    active_provider: Option<&'a Value>,
    native: &'a [Value],
) -> Option<(&'a Value, &'a str, bool)> {
    let effective_role = claude_effective_role(role, draft, active_provider);
    let assigned = draft.get(effective_role);
    let provider = match assigned {
        Some(row) => assignment_provider(providers, &row.provider_id),
        None => active_provider,
    }?;
    let model = assigned
        .map(|row| row.model.as_str())
        .or_else(|| default_model(provider, effective_role, native))
        .unwrap_or_default();
    Some((provider, model, role != effective_role))
}

fn tokenizer_family<'a>(provider: &'a Value, effective_model: &str) -> Option<&'a str> {
    let provider_id = provider["id"].as_str()?;
    let normalized = strip_context_suffix(effective_model.trim()).to_ascii_lowercase();
    let mut model = normalized.as_str();
    while let Some((prefix, name)) = model.split_once('/')
        && matches!(
            prefix,
            "matou-antigravity" | "matou-chatgpt" | "matou-role" | "matou-api" | "anthropic"
        )
    {
        model = name;
    }

    if (model.is_empty() && provider_id == "anthropic-official")
        || model.contains("claude")
        || ["opus", "sonnet", "haiku", "fable", "mythos"]
            .iter()
            .any(|prefix| model.starts_with(prefix))
    {
        Some("claude")
    } else if model.contains("gemini") {
        Some("gemini")
    } else if model.contains("deepseek") {
        Some("deepseek")
    } else if model.contains("gpt")
        || model.contains("codex")
        || ["o1", "o3", "o4"].iter().any(|prefix| {
            model
                .strip_prefix(prefix)
                .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(['-', '.']))
        })
        || provider["subscription"]["provider"] == "codex"
    {
        Some("openai")
    } else if model.contains("qwen") {
        Some("qwen")
    } else if model.contains("glm") {
        Some("glm")
    } else if model.contains("kimi") || model.contains("moonshot") {
        Some("kimi")
    } else if model.contains("minimax") {
        Some("minimax")
    } else {
        (!model.is_empty()).then_some(provider_id)
    }
}

fn effective_cross_family_tokenizer_note(
    draft: &ClaudeRoleAssignments,
    providers: &[Value],
    active_id: Option<&str>,
    native: &[Value],
    locale: InterfaceLocale,
) -> Option<String> {
    let active_provider = active_id.and_then(|id| assignment_provider(providers, id));
    let families: BTreeSet<_> = ROLES
        .into_iter()
        .filter_map(|role| {
            let (provider, model, _) =
                effective_assignment_model(role, draft, providers, active_provider, native)?;
            tokenizer_family(provider, model)
        })
        .collect();
    if families.len() < 2 {
        return None;
    }
    let text = if families.contains("claude") {
        locale.text(
            "跨模型切换时，各模型分词口径不同，上下文占用比例可能明显跳变（切入 Claude 系通常更高）。",
            "Switching across model families uses different tokenizers, so context usage may jump (usually higher when switching into Claude).",
        )
    } else {
        locale.text(
            "跨模型切换时，各模型分词口径不同，上下文占用比例可能明显跳变。",
            "Switching across model families uses different tokenizers, so context usage may jump.",
        )
    };
    Some(text.into())
}

fn metadata_tokens(row: Option<&Value>, field: &str) -> Option<u64> {
    row.and_then(|row| row[field].as_u64())
        .filter(|tokens| *tokens > 0)
}

fn window_model_metadata<'a>(
    models: &'a [Value],
    model: &str,
    lookup_id: &str,
) -> Option<&'a Value> {
    let id = if known_context_window(model).is_some() {
        model
    } else {
        lookup_id
    };
    (!id.is_empty())
        .then(|| model_metadata(models, id))
        .flatten()
}

fn effective_session_window_note(
    draft: &ClaudeRoleAssignments,
    providers: &[Value],
    active_id: Option<&str>,
    compaction: Option<&Value>,
    native: &[Value],
    locale: InterfaceLocale,
) -> Option<SessionWindowNote> {
    let mut context_windows = serde_json::Map::new();
    for provider in providers {
        let Some(id) = provider["id"].as_str() else {
            continue;
        };
        if let Some(tokens) = provider["contextWindow"]
            .as_u64()
            .filter(|tokens| *tokens > 0)
        {
            context_windows.insert(id.to_owned(), serde_json::json!(tokens));
        } else {
            context_windows.insert(
                id.to_owned(),
                serde_json::json!(provider_context_mode(provider)),
            );
        }
    }

    let active_provider = active_id.and_then(|id| assignment_provider(providers, id));

    let mut resolved = Vec::new();
    for (index, role) in ROLES.into_iter().enumerate() {
        let Some((provider, effective_model, follows_opus)) =
            effective_assignment_model(role, draft, providers, active_provider, native)
        else {
            continue;
        };
        let Some(provider_id) = provider["id"].as_str() else {
            continue;
        };
        let provider_name = provider["name"].as_str().unwrap_or(provider_id);
        let models = catalog(provider, native).unwrap_or_default();
        let lookup_id = strip_context_suffix(effective_model.trim());
        let metadata = window_model_metadata(models, effective_model.trim(), lookup_id);
        let target = ClaudeBudgetTarget {
            provider_id,
            provider_name,
            context_window: metadata_tokens(metadata, "contextWindow")
                .or_else(|| known_context_window(effective_model)),
            max_context_window: metadata_tokens(metadata, "maxContextWindow"),
        };
        let label = CLAUDE_ROLE_LABELS[index];
        let display_model = if effective_model.trim().is_empty() {
            provider_name.to_owned()
        } else {
            model_display_name(
                provider,
                native,
                if is_antigravity(provider) {
                    lookup_id
                } else {
                    effective_model
                },
            )
        };
        match resolve_target_window(role, target, &context_windows) {
            Ok(Some(window)) => resolved.push(ResolvedWindowTarget {
                tier_label: label,
                model_label: display_model,
                window,
                dedup_with_opus: follows_opus,
            }),
            Ok(None) => {}
            Err(_) => {
                let text = match locale {
                    InterfaceLocale::Chinese => {
                        format!(
                            "当前会话生效窗口不可用：{label} · {display_model} 低于 100K，新会话无法启动"
                        )
                    }
                    InterfaceLocale::English => format!(
                        "Effective session window unavailable: {label} · {display_model} is under 100K; new sessions cannot start."
                    ),
                };
                return Some(SessionWindowNote {
                    text,
                    is_error: true,
                });
            }
        }
    }

    if let Some(compaction) = compaction.filter(|value| value["mode"] == "custom")
        && let Some(provider_id) = compaction["providerId"].as_str()
        && let Some(provider) = assignment_provider(providers, provider_id)
    {
        let provider_name = provider["name"].as_str().unwrap_or(provider_id);
        let models = catalog(provider, native).unwrap_or_default();
        let model = compaction["model"].as_str().unwrap_or_default();
        let lookup_id = strip_context_suffix(model.trim());
        let metadata = window_model_metadata(models, model.trim(), lookup_id);
        let target = ClaudeBudgetTarget {
            provider_id,
            provider_name,
            context_window: metadata_tokens(metadata, "contextWindow")
                .or_else(|| known_context_window(model)),
            max_context_window: metadata_tokens(metadata, "maxContextWindow"),
        };
        let label = locale.text("独立压缩", "Compaction");
        let display_model = if model.trim().is_empty() {
            provider_name.to_owned()
        } else {
            model_display_name(
                provider,
                native,
                if is_antigravity(provider) {
                    lookup_id
                } else {
                    model
                },
            )
        };
        match resolve_target_window("compaction", target, &context_windows) {
            Ok(Some(window)) => resolved.push(ResolvedWindowTarget {
                tier_label: label,
                model_label: display_model,
                window,
                dedup_with_opus: false,
            }),
            Ok(None) => {}
            Err(_) => {
                let text = match locale {
                    InterfaceLocale::Chinese => {
                        format!(
                            "当前会话生效窗口不可用：{label} · {display_model} 低于 100K，新会话无法启动"
                        )
                    }
                    InterfaceLocale::English => format!(
                        "Effective session window unavailable: {label} · {display_model} is under 100K; new sessions cannot start."
                    ),
                };
                return Some(SessionWindowNote {
                    text,
                    is_error: true,
                });
            }
        }
    }

    let min_window = resolved.iter().map(|item| item.window).min()?;
    let effective = min_window.min(MAXIMUM_CONTEXT);
    let formatted = compact_tokens(effective);

    if effective >= MAXIMUM_CONTEXT {
        let text = match locale {
            InterfaceLocale::Chinese => format!("当前会话生效窗口：{formatted}"),
            InterfaceLocale::English => format!("Effective session window: {formatted}"),
        };
        return Some(SessionWindowNote {
            text,
            is_error: false,
        });
    }

    let opus_is_limiter = resolved
        .iter()
        .any(|item| item.tier_label == "Opus" && item.window == effective);
    let limiters: Vec<_> = resolved
        .iter()
        .filter(|item| item.window == effective && !(item.dedup_with_opus && opus_is_limiter))
        .collect();
    let text = if let [single] = limiters.as_slice() {
        match locale {
            InterfaceLocale::Chinese => format!(
                "当前会话生效窗口：{formatted}（由 {} · {} 决定）",
                single.tier_label, single.model_label
            ),
            InterfaceLocale::English => format!(
                "Effective session window: {formatted} (set by {} · {})",
                single.tier_label, single.model_label
            ),
        }
    } else {
        let sep = match locale {
            InterfaceLocale::Chinese => "、",
            InterfaceLocale::English => ", ",
        };
        let names = limiters
            .iter()
            .map(|item| item.tier_label)
            .collect::<Vec<_>>()
            .join(sep);
        match locale {
            InterfaceLocale::Chinese => format!("当前会话生效窗口：{formatted}（由 {names} 决定）"),
            InterfaceLocale::English => {
                format!("Effective session window: {formatted} (set by {names})")
            }
        }
    };
    Some(SessionWindowNote {
        text,
        is_error: false,
    })
}

#[cfg(test)]
mod assignment_validation_tests {
    use super::{
        ClaudeAssignments, Problem, RuntimeCommands, SessionWindowNote, VIEW_PRIVACY,
        VIEW_SAVE_ERROR, VIEW_SEARCH_FOLLOW_TIER, VIEW_SEARCH_NOTE, VIEW_SEARCH_TIER,
        VIEW_SEARCH_UNASSIGNED, allows_manual, allows_manual_search, available_models,
        effective_cross_family_tokenizer_note, effective_session_window_note, effort_choices,
        global_effort, provider_tiers, row_problem, search_models, search_patch, search_problem,
        store_search_effort, tokenizer_family,
    };
    use matou_native_core::{
        provider_launch::{ClaudeRoleAssignment, ClaudeRoleAssignments},
        sessions::InterfaceLocale,
    };
    use serde_json::{Value, json};

    #[test]
    fn effort_catalog_distinguishes_off_unknown_and_unadjustable() {
        let mut p=json!({"id":"test","cli":"claude-code","name":"DeepSeek","endpoint":"https://api.deepseek.com/anthropic","modelMetadata":[{"id":"deepseek-flash","supportedEfforts":["low","high","max"]}]});
        assert_eq!(effort_choices(&p,"deepseek-flash",&[]),["follow","none","low","high","max"]);
        assert_eq!(super::assignment_effort_name("none",InterfaceLocale::Chinese),"none");
        p["endpoint"]=json!("https://custom.invalid/anthropic");
        p["modelMetadata"]=json!([{"id":"deepseek-flash"}]);
        assert_eq!(effort_choices(&p,"deepseek-flash",&[]),["follow"]);
        p["modelMetadata"][0]["supportedEfforts"]=json!([]);
        assert_eq!(effort_choices(&p,"deepseek-flash",&[]),["follow"]);
        p["modelMetadata"][0]["supportedEfforts"]=json!(["low","high"]);
        assert_eq!(effort_choices(&p,"deepseek-flash",&[]),["follow","low","high"]);
    }

    #[test]
    fn effort_catalog_fable_can_save_off_and_follow_separately() {
        use super::AssignmentAction;
        use crate::provider_settings::ProviderSettings;
        let provider = json!({"id":"api","name":"DeepSeek","cli":"claude-code","hasApiKey":true,
            "endpoint":"https://api.deepseek.com/anthropic","model":"deepseek-flash",
            "modelMapping":{"opus":"deepseek-flash","sonnet":"deepseek-flash","haiku":"deepseek-flash"},
            "effortMapping":{"opus":"high","fable":"high"},
            "modelMetadata":[{"id":"deepseek-flash","displayName":"DeepSeek-V4.1-Flash","contextWindow":1048576,"supportedEfforts":["low","high","max"]}]});
        let providers=ProviderSettings::with_test_providers(vec![provider],"api");
        let mut state=ClaudeAssignments::new(RuntimeCommands::for_test());
        state.baseline=Some(Default::default());
        let panel=state.panel_localized(&providers,InterfaceLocale::Chinese);
        let options=&panel.rows[1].effort.items;
        assert_eq!(options.iter().map(|o|o.label.as_str()).collect::<Vec<_>>(),["跟随会话","none","low","high","max"]);
        for value in ["none","follow","max"] {
            state.change(&AssignmentAction::Effort(1,value.into()),&providers);
            let panel=state.panel_localized(&providers,InterfaceLocale::Chinese);
            assert_eq!(panel.rows[1].effort.selected,value);
            assert_eq!(panel.rows[0].effort.selected,"high");
            assert!(panel.rows[1].problem.is_none() && panel.can_save);
            assert_eq!(state.draft["fable"].effort.as_deref(),Some(value));
        }
    }

    #[test]
    fn dedicated_search_selection_needs_no_model_or_effort() {
        use super::{AssignmentAction, SEARCH_INDEX};
        use crate::provider_settings::ProviderSettings;
        for base in ["https://api.moonshot.cn/anthropic","https://open.bigmodel.cn/api/anthropic","https://api.minimax.cn/anthropic"] {
            let providers=ProviderSettings::with_test_providers(vec![json!({"id":"api","cli":"claude-code","name":"test","endpoint":base,"hasApiKey":true,"model":"main","modelMetadata":[{"id":"main"}]})],"api");
            let mut state=ClaudeAssignments::new(RuntimeCommands::for_test());
            state.baseline=Some(Default::default());
            state.change(&AssignmentAction::Provider(SEARCH_INDEX,"api".into()),&providers);
            let row=state.search_row(&providers,true,InterfaceLocale::Chinese);
            assert!(row.problem.is_none(),"{:?}",row.problem);
            assert!(!row.model.enabled && !row.effort.enabled);
            assert_eq!(state.search_draft.unwrap().model,"web-search");
        }
    }

    #[test]
    fn antigravity_allocation_projects_legacy_tiers_and_search_and_edits_concrete_ids() {
        use super::{AssignmentAction, ROLES, SEARCH_INDEX, normalize_target};
        use crate::provider_settings::{
            ProviderSettings, antigravity_model_groups::antigravity_provider_fixture,
        };

        let provider = antigravity_provider_fixture();
        let providers =
            ProviderSettings::with_test_providers(vec![provider.clone()], "antigravity");
        let mut allocation = ClaudeAssignments::new(RuntimeCommands::for_test());
        let legacy: ClaudeRoleAssignments = ROLES
            .into_iter()
            .map(|role| {
                (
                    role.into(),
                    ClaudeRoleAssignment {
                        provider_id: "antigravity".into(),
                        model: provider["modelMapping"][role].as_str().unwrap().into(),
                        effort: provider["effortMapping"][role].as_str().map(str::to_owned),
                    },
                )
            })
            .collect();
        let search = legacy["sonnet"].clone();
        allocation.draft = legacy.clone();
        allocation.baseline = Some(legacy);
        allocation.search_draft = Some(search.clone());
        allocation.search_baseline = Some(search);

        for locale in [InterfaceLocale::Chinese, InterfaceLocale::English] {
            let panel = allocation.panel_localized(&providers, locale);
            assert!(!panel.can_save);
            assert!(!panel.can_restore);
            assert!(panel.rows.iter().all(|row| row.problem.is_none()));
            for (index, name, level) in [
                (0, "Claude Opus 5.5", "high"),
                (1, "Gemini 4 Neon", "xhigh"),
                (2, "Gemini 4 Hydrogen", "xhigh"),
                (3, "Gemini 3 Flash", "low"),
                (SEARCH_INDEX, "Gemini 4 Hydrogen", "xhigh"),
            ] {
                let row = &panel.rows[index];
                assert_eq!(row.model.label, name);
                assert_eq!(row.effort.selected, level);
                assert_eq!(
                    row.effort.items.iter().any(|item| item.value == "follow"),
                    index == 3
                );
            }
            let target = &panel.rows[SEARCH_INDEX].target;
            assert!(target.contains("Antigravity · Gemini 4 Hydrogen · "));
            assert!(target.ends_with("xhigh"));
            let note = panel.session_window_note.unwrap().text;
            assert!(note.contains("Sonnet · Gemini 4 Hydrogen"));
            assert!(!note.contains("(XHigh)"));
        }

        for index in 0..=SEARCH_INDEX {
            allocation.change(
                &AssignmentAction::Model(index, "gemini-4-hydrogen-tiered".into()),
                &providers,
            );
            let row = if index == SEARCH_INDEX {
                allocation.search_row(&providers, true, InterfaceLocale::English)
            } else {
                allocation.row(index, &providers, true, InterfaceLocale::English)
            };
            assert_eq!(row.model.label, "Gemini 4 Hydrogen (Tiered)");
            assert_eq!(
                row.effort.selected,
                if [1, 2, SEARCH_INDEX].contains(&index) {
                    "xhigh"
                } else {
                    "high"
                }
            );
            allocation.change(&AssignmentAction::Effort(index, "high".into()), &providers);
            allocation.change(
                &AssignmentAction::Model(index, "gemini-4-carbon".into()),
                &providers,
            );
            let target = if index == SEARCH_INDEX {
                allocation.search_draft.as_ref().unwrap()
            } else {
                &allocation.draft[ROLES[index]]
            };
            assert_eq!(target.model, "gemini-4-carbon-high");
            assert_eq!(target.effort.as_deref(), Some("high"));
        }
        assert!(allocation.panel(&providers).can_save);
        let mut untouched = allocation.baseline.as_ref().unwrap()["sonnet"].clone();
        normalize_target(&mut untouched, providers.providers(), &[]);
        assert_eq!(untouched.model, "gemini-4-hydrogen-xhigh");
        assert_eq!(untouched.effort.as_deref(), Some("xhigh"));
        let recommendations = allocation.recommended_all(&provider);
        assert_eq!(recommendations.len(), 4);
        assert_eq!(recommendations["opus"].effort.as_deref(), Some("high"));
        assert_eq!(recommendations["fable"].effort.as_deref(), Some("xhigh"));
        assert_eq!(recommendations["sonnet"].effort.as_deref(), Some("xhigh"));

        assert_eq!(
            row_problem(Some(&provider), "gemini-3.5-neon-high", "high", true, &[]),
            Some(Problem::Model)
        );
    }

    #[test]
    fn other_subscription_keeps_flat_catalog_and_independent_validation() {
        use crate::provider_settings::antigravity_model_groups::antigravity_provider_fixture;

        let mut provider = antigravity_provider_fixture();
        provider["subscription"]["provider"] = json!("codex");
        let choices = available_models(&provider, &[]);
        assert!(choices.iter().any(|choice| {
            choice.value == "gemini-4-hydrogen-xhigh" && choice.label == "Gemini 4 Hydrogen (XHigh)"
        }));
        assert_eq!(
            effort_choices(&provider, "gemini-4-hydrogen-xhigh", &[]),
            ["follow", "xhigh"]
        );
        assert_eq!(
            row_problem(
                Some(&provider),
                "gemini-4-hydrogen-xhigh",
                "medium",
                true,
                &[]
            ),
            Some(Problem::Effort)
        );
        assert_eq!(
            search_problem(Some(&provider), "gemini-4-hydrogen-xhigh", "medium", &[]),
            Some(Problem::Effort)
        );
    }

    #[test]
    fn manual_model_requires_a_concrete_id_and_keeps_frozen_validation_order() {
        let mut custom = json!({
            "id": "custom", "model": "CLI 默认", "hasApiKey": true,
            "modelMapping": {"opus": "custom-opus", "sonnet": "custom-opus"},
        });
        assert!(allows_manual(&custom));
        assert_eq!(
            available_models(&custom, &[])
                .iter()
                .map(|model| model.value.as_str())
                .collect::<Vec<_>>(),
            vec!["custom-opus"]
        );
        assert_eq!(
            row_problem(Some(&custom), "", "follow", true, &[]),
            Some(Problem::Empty)
        );
        assert_eq!(
            row_problem(Some(&custom), "", "follow", false, &[]),
            Some(Problem::Catalog)
        );
        assert_eq!(
            row_problem(Some(&custom), "actual-model-id", "follow", true, &[]),
            None
        );
        assert_eq!(
            row_problem(Some(&custom), "bad\tmodel", "follow", true, &[]),
            Some(Problem::Invalid)
        );
        assert_eq!(
            row_problem(Some(&custom), &"🙂".repeat(121), "follow", true, &[]),
            Some(Problem::Invalid)
        );
        custom["hasApiKey"] = json!(false);
        assert_eq!(
            row_problem(Some(&custom), "", "follow", true, &[]),
            Some(Problem::Key)
        );
    }

    #[test]
    fn authoritative_catalog_rejects_stale_models_and_efforts() {
        let provider = json!({
            "hasApiKey": true,
            "modelMetadata": [{"id": "known", "supportedEfforts": ["medium", "medium"]}],
        });
        assert!(!allows_manual(&provider));
        assert_eq!(
            effort_choices(&provider, "known", &[]),
            ["follow", "medium"]
        );
        assert_eq!(
            row_problem(Some(&provider), "missing", "medium", true, &[]),
            Some(Problem::Model)
        );
        assert_eq!(
            row_problem(Some(&provider), "known", "high", true, &[]),
            Some(Problem::Effort)
        );
        assert_eq!(
            row_problem(Some(&provider), "known", "medium", true, &[]),
            None
        );
        assert_eq!(
            row_problem(None, "known", "medium", true, &[]),
            Some(Problem::Provider)
        );
    }

    #[test]
    fn used_tiers_resolve_implicit_assignments_in_settings_order() {
        let active = json!({"id":"legacy"});
        let assignments = serde_json::from_value(json!({
            "opus":{"providerId":"antigravity","model":"opus"},
            "sonnet":{"providerId":"chat","model":"chat-model"},
        }))
        .unwrap();
        assert_eq!(
            provider_tiers(&assignments, Some(&active), Some("legacy"), "antigravity"),
            ["Opus", "Fable"]
        );
        assert_eq!(
            provider_tiers(&assignments, Some(&active), Some("legacy"), "chat"),
            ["Sonnet"]
        );
        assert_eq!(
            provider_tiers(&assignments, Some(&active), Some("legacy"), "legacy"),
            ["Haiku"]
        );
        assert!(
            provider_tiers(&assignments, Some(&active), Some("legacy"), "search-only").is_empty()
        );
        assert_eq!(
            provider_tiers(
                &ClaudeRoleAssignments::new(),
                Some(&active),
                Some("legacy"),
                "legacy"
            ),
            ["Opus", "Fable", "Sonnet", "Haiku"]
        );
    }

    #[test]
    fn apply_all_preserves_search_and_waits_for_explicit_save() {
        use super::{AssignmentAction, ProviderSettings};
        let (cmds, drain) = RuntimeCommands::recording_for_test();
        let mut state = ClaudeAssignments::new(cmds);
        state.baseline = Some(Default::default());
        state.search_draft =
            Some(serde_json::from_value(json!({"providerId":"search","model":"web"})).unwrap());
        let search = state.search_draft.clone();
        let providers = ProviderSettings::with_test_providers(
            vec![
                json!({"id":"api","name":"test","hasApiKey":true,"model":"base","modelMapping":{"opus":"a","sonnet":"b","haiku":"c"}}),
            ],
            "api",
        );
        state.change(&AssignmentAction::ApplyAll("api".into()), &providers);
        assert_eq!(state.draft.len(), 4);
        assert_eq!(state.search_draft, search);
        assert!(drain().is_empty());
        state.change(&AssignmentAction::Restore, &providers);
        assert!(state.draft.is_empty());
    }

    #[test]
    fn apply_all_uses_four_recommendations_or_the_legacy_fallback() {
        let model = ClaudeAssignments::new(RuntimeCommands::for_test());
        let mut provider = json!({"id":"api","hasApiKey":true,"model":"base"});
        assert!(model.recommended_all(&provider).is_empty());
        provider["modelMapping"] =
            json!({"opus":"opus-model","sonnet":"sonnet-model","haiku":"haiku-model"});
        provider["effortMapping"] = json!({"opus":"high"});
        let all = model.recommended_all(&provider);
        assert_eq!(all.len(), 4);
        assert_eq!(all["fable"], all["opus"]);
        assert_eq!(all["opus"].effort.as_deref(), Some("high"));
        let official = json!({"id":"anthropic-official","builtIn":true,"endpoint":"https://api.anthropic.com"});
        assert!(model.recommended_all(&official).is_empty());
    }

    #[test]
    fn official_without_installed_model_directory_reports_catalog_unavailable() {
        let provider = json!({"builtIn": true, "endpoint": "https://api.anthropic.com/"});
        assert!(!allows_manual(&provider));
        assert!(available_models(&provider, &[]).is_empty());
        assert_eq!(
            row_problem(Some(&provider), "", "follow", true, &[]),
            Some(Problem::Catalog)
        );
    }

    #[test]
    fn web_search_requires_an_api_key_target_and_rejects_blank_or_control_ids() {
        let api = json!({"id": "api", "hasApiKey": true});
        assert_eq!(
            search_problem(None, "a", "follow", &[]),
            Some(Problem::Provider)
        );
        assert_eq!(
            search_problem(
                Some(&json!({"id": "sub", "subscription": {"provider": "codex"}})),
                "a",
                "follow",
                &[],
            ),
            Some(Problem::Account)
        );
        let ready = json!({"id": "sub", "subscription": {
            "provider": "codex",
            "account": {"status": "ready"},
            "modelMetadata": [{"id": "a", "supportedEfforts": ["low"]}]
        }});
        assert_eq!(search_problem(Some(&ready), "a", "low", &[]), None);
        assert_eq!(
            search_problem(Some(&ready), "a", "high", &[]),
            Some(Problem::Effort)
        );
        assert_eq!(
            search_problem(
                Some(&json!({"id": "relay", "hasApiKey": true, "viaChat": true})),
                "a",
                "follow",
                &[],
            ),
            Some(Problem::Provider)
        );
        assert_eq!(
            search_problem(
                Some(&json!({"id": "api", "hasApiKey": false})),
                "a",
                "follow",
                &[]
            ),
            Some(Problem::Key)
        );
        assert_eq!(
            search_problem(Some(&api), "", "follow", &[]),
            Some(Problem::Empty)
        );
        assert_eq!(
            search_problem(Some(&api), "  \t ", "follow", &[]),
            Some(Problem::Empty)
        );
        assert_eq!(
            search_problem(Some(&api), "a\tb", "follow", &[]),
            Some(Problem::Invalid)
        );
        assert_eq!(
            search_problem(Some(&api), "a\u{7f}b", "follow", &[]),
            Some(Problem::Invalid)
        );
        assert_eq!(
            search_problem(Some(&api), "a b", "follow", &[]),
            Some(Problem::Invalid)
        );
        assert_eq!(
            search_problem(Some(&api), "a\u{85}b", "follow", &[]),
            Some(Problem::Invalid)
        );
        assert_eq!(
            search_problem(Some(&api), "a\u{9f}b", "follow", &[]),
            Some(Problem::Invalid)
        );
        assert_eq!(
            search_problem(Some(&api), "a\u{feff}b", "follow", &[]),
            Some(Problem::Invalid)
        );
        assert_eq!(
            search_problem(Some(&api), "\ta", "follow", &[]),
            Some(Problem::Invalid)
        );
        assert_eq!(search_problem(Some(&api), " a ", "follow", &[]), None);
        assert_eq!(
            search_problem(Some(&api), "\u{feff}vendor/model\u{feff}", "follow", &[]),
            None
        );
        assert_eq!(
            search_problem(Some(&api), &"🙂".repeat(121), "follow", &[]),
            Some(Problem::Invalid)
        );
        assert_eq!(
            search_problem(Some(&api), "vendor/model", "follow", &[]),
            None
        );
    }

    #[test]
    fn web_search_inherits_only_the_provider_global_effort() {
        let provider = json!({
            "id": "api", "hasApiKey": true,
            "reasoningEffort": "low",
            "effortMapping": {"opus": "max", "sonnet": "high"},
        });
        assert_eq!(global_effort(&provider), "low");
        assert_eq!(
            global_effort(&json!({"reasoningEffort": "bogus"})),
            "follow"
        );
        assert_eq!(
            search_problem(Some(&provider), "vendor/model", "low", &[]),
            None
        );
        assert_eq!(
            search_problem(Some(&provider), "vendor/model", "follow", &[]),
            None
        );
        let no_catalog_model = json!([{"id": "vendor/model"}]);
        assert_eq!(
            search_problem(
                Some(&provider),
                "vendor/model",
                "low",
                no_catalog_model.as_array().unwrap()
            ),
            None
        );
    }

    #[test]
    fn web_search_uses_the_authoritative_or_native_directory_when_present() {
        let official = json!({
            "id": "official", "builtIn": true, "hasApiKey": true,
            "endpoint": "https://api.anthropic.com/",
        });
        assert_eq!(
            search_problem(Some(&official), "opus", "follow", &[]),
            Some(Problem::Catalog)
        );
        let native = json!([{"id": "opus", "supportedEfforts": ["low"]}]);
        let native = native.as_array().unwrap();
        assert_eq!(
            search_problem(Some(&official), "sonnet", "follow", native),
            Some(Problem::Model)
        );
        assert_eq!(
            search_problem(Some(&official), "opus", "high", native),
            Some(Problem::Effort)
        );
        assert_eq!(search_problem(Some(&official), "opus", "low", native), None);
        let empty = json!({"id": "api", "hasApiKey": true, "modelMetadata": []});
        assert!(search_models(&empty, &[]).is_empty());
        assert_eq!(
            search_problem(Some(&empty), "", "follow", &[]),
            Some(Problem::Catalog)
        );
        assert_eq!(
            search_problem(Some(&empty), "startup", "follow", &[]),
            Some(Problem::Catalog)
        );
        let legacy = json!({
            "id": "api", "hasApiKey": true,
            "model": "startup",
            "modelMapping": {"opus": "tier-opus", "sonnet": "tier-sonnet"},
        });
        assert!(allows_manual(&legacy));
        assert!(allows_manual_search(&legacy));
        assert_eq!(
            search_models(&legacy, &[])
                .into_iter()
                .map(|model| model.value)
                .collect::<Vec<_>>(),
            ["startup", "tier-opus", "tier-sonnet"]
        );
        assert_eq!(
            search_problem(Some(&legacy), "startup", "follow", &[]),
            None
        );
        // A built-in provider pointed at a custom endpoint is no longer
        // official. The search row may use a manual id without a directory,
        // while the tier rows keep their original manual rule.
        let built_in_custom = json!({
            "id": "builtin", "builtIn": true,
            "endpoint": "https://api.example.com", "hasApiKey": true,
        });
        assert!(!allows_manual(&built_in_custom));
        assert!(allows_manual_search(&built_in_custom));
        assert_eq!(
            search_problem(Some(&built_in_custom), "vendor/model", "follow", &[]),
            None
        );
        assert!(!allows_manual_search(&official));
        let known = json!({
            "id": "api", "hasApiKey": true,
            "modelMetadata": [{"id": "a", "supportedEfforts": ["low"]}],
        });
        assert_eq!(
            search_problem(Some(&known), "b", "follow", &[]),
            Some(Problem::Model)
        );
        assert_eq!(search_problem(Some(&known), " a ", "follow", &[]), None);
        assert_eq!(
            search_problem(Some(&known), "a", "high", &[]),
            Some(Problem::Effort)
        );
        assert_eq!(
            search_models(&known, &[])
                .into_iter()
                .map(|model| model.value)
                .collect::<Vec<_>>(),
            ["a"]
        );
    }

    #[test]
    fn web_search_patch_distinguishes_preserve_clear_and_set() {
        assert_eq!(search_patch(None), Some(Value::Null));
        assert_eq!(
            search_patch(Some(&ClaudeRoleAssignment {
                provider_id: "api".into(),
                model: "vendor/model".into(),
                effort: Some("low".into()),
            })),
            Some(json!({
                "providerId": "api",
                "model": "vendor/model",
                "effort": "low",
            }))
        );
        // An explicit follow is a stored value, not an omitted effort.
        assert_eq!(
            search_patch(Some(&ClaudeRoleAssignment {
                provider_id: "api".into(),
                model: "vendor/model".into(),
                effort: Some("follow".into()),
            })),
            Some(json!({
                "providerId": "api",
                "model": "vendor/model",
                "effort": "follow",
            }))
        );
    }

    #[test]
    fn web_search_keeps_an_explicit_follow_even_when_it_is_currently_inherited() {
        let mut target = Some(ClaudeRoleAssignment {
            provider_id: "api".into(),
            model: "vendor/model".into(),
            effort: None,
        });
        store_search_effort(&mut target, "follow");
        assert_eq!(target.unwrap().effort.as_deref(), Some("follow"));
        store_search_effort(&mut None, "follow");
    }

    #[test]
    fn web_search_copy_matches_the_frozen_strings() {
        assert_eq!(VIEW_SEARCH_TIER, "网页搜索");
        assert_eq!(VIEW_SEARCH_UNASSIGNED, "未指定");
        assert_eq!(
            VIEW_SEARCH_FOLLOW_TIER,
            "未指定：搜索请求使用当前档位供应商"
        );
        assert_eq!(
            VIEW_PRIVACY,
            "使用指定供应商时，请求所需的对话内容会发送给该供应商。"
        );
        assert_eq!(VIEW_SEARCH_NOTE, "搜索请求会连同当前对话内容发送给该供应商");
        assert_eq!(VIEW_SAVE_ERROR, "保存未确认，请重试。原选择已保留。");
        assert_eq!(
            Problem::Provider.text(),
            "供应商已不存在；原选择已保留，请重新选择。"
        );
        assert_eq!(Problem::Key.text(), "API Key 未配置，请先编辑供应商。");
        assert_eq!(
            Problem::Model.text(),
            "模型已不可用；原选择已保留，请重新选择。"
        );
        assert_eq!(Problem::Catalog.text(), "模型目录暂不可用，请重试。");
        assert_eq!(
            Problem::Effort.text(),
            "当前模型不支持所选推理强度；原选择已保留，请重新选择。"
        );
        assert_eq!(Problem::Empty.text(), "请选择或输入模型。");
        assert_eq!(Problem::Invalid.text(), "模型 ID 无效，请检查输入。");
    }

    #[test]
    fn tokenizer_note_stays_hidden_for_all_claude_tiers() {
        let providers = [json!({"id":"anthropic-official"}), json!({"id":"relay"})];
        let draft = serde_json::from_value(json!({
            "opus":{"providerId":"relay","model":"matou-api/Anthropic/Opus-5-5[1M]"},
            "sonnet":{"providerId":"relay","model":"claude-sonnet-5-5"},
        }))
        .unwrap();
        assert_eq!(
            effective_cross_family_tokenizer_note(
                &draft,
                &providers,
                Some("anthropic-official"),
                &[],
                InterfaceLocale::Chinese,
            ),
            None
        );
    }

    #[test]
    fn tokenizer_note_localizes_mixed_families_with_claude() {
        let providers = [
            json!({"id":"anthropic-official"}),
            json!({"id":"deepseek","modelMapping":{"sonnet":"deepseek-flash","haiku":"deepseek-flash"}}),
        ];
        let draft = serde_json::from_value(json!({
            "opus":{"providerId":"anthropic-official","model":""},
        }))
        .unwrap();
        for (locale, expected) in [
            (
                InterfaceLocale::Chinese,
                "跨模型切换时，各模型分词口径不同，上下文占用比例可能明显跳变（切入 Claude 系通常更高）。",
            ),
            (
                InterfaceLocale::English,
                "Switching across model families uses different tokenizers, so context usage may jump (usually higher when switching into Claude).",
            ),
        ] {
            assert_eq!(
                effective_cross_family_tokenizer_note(
                    &draft,
                    &providers,
                    Some("deepseek"),
                    &[],
                    locale
                )
                .as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn tokenizer_note_localizes_mixed_families_without_claude() {
        let providers = [json!({"id":"relay"}), json!({"id":"chat"})];
        let draft = serde_json::from_value(json!({
            "opus":{"providerId":"relay","model":"deepseek-flash"},
            "sonnet":{"providerId":"chat","model":"matou-chatgpt/gpt-6.2-sol"},
        }))
        .unwrap();
        for (locale, expected) in [
            (
                InterfaceLocale::Chinese,
                "跨模型切换时，各模型分词口径不同，上下文占用比例可能明显跳变。",
            ),
            (
                InterfaceLocale::English,
                "Switching across model families uses different tokenizers, so context usage may jump.",
            ),
        ] {
            assert_eq!(
                effective_cross_family_tokenizer_note(&draft, &providers, None, &[], locale)
                    .as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn tokenizer_note_detects_claude_and_gemini_in_one_antigravity_account() {
        let providers = [json!({
            "id":"antigravity", "kind":"subscription",
            "subscription":{"provider":"antigravity"},
        })];
        let draft = serde_json::from_value(json!({
            "opus":{"providerId":"antigravity","model":"matou-antigravity/claude-opus-5-5-high"},
            "fable":{"providerId":"antigravity","model":"matou-antigravity/gemini-4-neon-high"},
        }))
        .unwrap();
        assert_eq!(
            effective_cross_family_tokenizer_note(
                &draft,
                &providers,
                None,
                &[],
                InterfaceLocale::Chinese
            )
            .as_deref(),
            Some(
                "跨模型切换时，各模型分词口径不同，上下文占用比例可能明显跳变（切入 Claude 系通常更高）。"
            )
        );
    }

    #[test]
    fn tokenizer_note_ignores_missing_providers_and_unconfigured_models() {
        let providers = [json!({"id":"relay"}), json!({"id":"unconfigured"})];
        let draft = serde_json::from_value(json!({
            "opus":{"providerId":"relay","model":"deepseek-flash"},
            "sonnet":{"providerId":"removed","model":"claude-sonnet-5-5"},
            "haiku":{"providerId":"unconfigured","model":"  "},
        }))
        .unwrap();
        assert_eq!(
            effective_cross_family_tokenizer_note(
                &draft,
                &providers,
                Some("unconfigured"),
                &[],
                InterfaceLocale::Chinese
            ),
            None
        );
    }

    #[test]
    fn tokenizer_family_handles_routed_ids_aliases_and_unknown_providers() {
        let provider = json!({"id":"relay"});
        for (model, expected) in [
            ("matou-role/mythos", "claude"),
            ("Haiku", "claude"),
            ("fable-5", "claude"),
            ("o1", "openai"),
            ("matou-chatgpt/O3-mini", "openai"),
            ("o4.preview", "openai"),
            ("o13", "relay"),
            ("matou-chatgpt/unknown", "relay"),
            ("qwen-max", "qwen"),
            ("glm-5", "glm"),
            ("moonshot-v1", "kimi"),
            ("kimi-k2", "kimi"),
            ("minimax-m3", "minimax"),
        ] {
            assert_eq!(
                tokenizer_family(&provider, model),
                Some(expected),
                "{model}"
            );
        }
        let subscription = json!({"id":"subscription","subscription":{"provider":"codex"}});
        assert_eq!(
            tokenizer_family(&subscription, "opaque-model"),
            Some("openai")
        );
        let other_provider = json!({"id":"other-relay"});
        assert_eq!(
            tokenizer_family(&other_provider, "o13"),
            Some("other-relay")
        );
    }

    #[test]
    fn minimax_role_and_search_accept_a_catalog_id_without_the_context_suffix() {
        let provider = json!({
            "id": "minimax",
            "hasApiKey": true,
            "modelMetadata": [{"id": "MiniMax-M3", "supportedEfforts": ["high"]}]
        });
        let model = "MiniMax-M3[1M]";
        assert_eq!(row_problem(Some(&provider), model, "high", true, &[]), None);
        assert_eq!(search_problem(Some(&provider), model, "high", &[]), None);
        assert_eq!(
            search_problem(Some(&provider), "MiniMax-M4[1M]", "follow", &[]),
            Some(Problem::Model)
        );
    }

    #[test]
    fn minimax_session_note_shows_known_tier_and_compaction_windows() {
        let providers = [json!({
            "id": "minimax",
            "model": "MiniMax-M4[1M]",
            "modelMapping": {
                "opus": "MiniMax-M3[1M]", "sonnet": "MiniMax-M3[1m]", "haiku": "MiniMax-M3.1-Flash"
            }
        })];
        let draft = ClaudeRoleAssignments::new();
        let note = |compaction: Option<&Value>, locale| {
            effective_session_window_note(
                &draft,
                &providers,
                Some("minimax"),
                compaction,
                &[],
                locale,
            )
        };
        assert_eq!(
            note(None, InterfaceLocale::Chinese),
            Some(SessionWindowNote {
                text: "当前会话生效窗口：1M".into(),
                is_error: false
            })
        );
        let compaction = json!({
            "mode": "custom", "providerId": "minimax", "model": "MiniMax-M2.7[1m]"
        });
        assert_eq!(
            note(Some(&compaction), InterfaceLocale::English),
            Some(SessionWindowNote {
                text: "Effective session window: 200K (set by Compaction · MiniMax-M2.7[1m])"
                    .into(),
                is_error: false,
            })
        );
    }

    #[test]
    fn kimi_and_glm_long_context_options_survive_discovery_and_drive_the_session_window() {
        let providers = [
            json!({
                "id": "kimi", "apiKey": "fixture-key", "hasApiKey": true, "model": "kimi-k3[1m]",
                "modelMetadata": [{"id": "kimi-k3"}]
            }),
            json!({
                "id": "glm", "apiKey": "fixture-key", "hasApiKey": true, "model": "glm-5.4[1M]",
                "modelMetadata": [{"id": "glm-5.4"}]
            }),
        ];
        for provider in &providers {
            let model = provider["model"].as_str().unwrap();
            let base = provider["modelMetadata"][0]["id"].as_str().unwrap();
            let choices = available_models(provider, &[]);
            assert_eq!(
                choices.iter().map(|option| option.value.as_str()).collect::<Vec<_>>(),
                [base, model],
            );
            assert_eq!(search_problem(Some(provider), model, "follow", &[]), None);
            let options = super::super::compaction_settings::model_options(provider);
            assert_eq!(
                options.iter().map(|option| option.value.as_str()).collect::<Vec<_>>(),
                [model, base],
            );
        }

        let compaction = json!({"mode": "custom", "providerId": "glm", "model": "glm-5.4[1M]"});
        let note = effective_session_window_note(
            &ClaudeRoleAssignments::new(), &providers, Some("kimi"),
            Some(&compaction), &[], InterfaceLocale::Chinese,
        );
        assert_eq!(
            note,
            Some(SessionWindowNote { text: "当前会话生效窗口：1M".into(), is_error: false }),
        );
    }

    #[test]
    fn effective_session_window_note_identifies_limiting_tier_or_compaction() {
        let providers = vec![
            json!({
                "id": "main",
                "name": "Main Provider",
                "contextWindowMode": "maximum",
                "modelMapping": {
                    "opus": "claude-opus-5-5",
                    "fable": "claude-fable-5",
                    "sonnet": "claude-sonnet-5-5",
                    "haiku": "claude-haiku-5-5"
                },
                "modelMetadata": [
                    {"id": "claude-opus-5-5", "contextWindow": 1_000_000},
                    {"id": "claude-fable-5", "contextWindow": 1_000_000},
                    {"id": "claude-sonnet-5-5", "contextWindow": 1_000_000},
                    {"id": "claude-haiku-5-5", "contextWindow": 1_000_000}
                ]
            }),
            json!({
                "id": "codex",
                "name": "ChatGPT",
                "kind": "subscription",
                "contextWindowMode": "maximum",
                "subscription": {
                    "provider": "codex",
                    "modelMetadata": [
                        {"id": "gpt-6.2-sol", "contextWindow": 272_000, "maxContextWindow": 872_000}
                    ]
                }
            }),
            json!({
                "id": "small-compact",
                "name": "Small Compact",
                "modelMetadata": [
                    {"id": "summary-256k", "contextWindow": 256_000},
                    {"id": "tiny-80k", "contextWindow": 80_000}
                ]
            }),
        ];

        assert_eq!(
            effective_session_window_note(
                &ClaudeRoleAssignments::new(),
                &providers,
                Some("main"),
                None,
                &[],
                InterfaceLocale::Chinese,
            ),
            Some(SessionWindowNote {
                text: "当前会话生效窗口：1M".into(),
                is_error: false,
            })
        );

        let mut draft = ClaudeRoleAssignments::new();
        draft.insert(
            "sonnet".into(),
            ClaudeRoleAssignment {
                provider_id: "codex".into(),
                model: "gpt-6.2-sol".into(),
                effort: None,
            },
        );
        assert_eq!(
            effective_session_window_note(
                &draft,
                &providers,
                Some("main"),
                None,
                &[],
                InterfaceLocale::Chinese,
            ),
            Some(SessionWindowNote {
                text: "当前会话生效窗口：872K（由 Sonnet · gpt-6.2-sol 决定）".into(),
                is_error: false,
            })
        );
        assert_eq!(
            effective_session_window_note(
                &draft,
                &providers,
                Some("main"),
                None,
                &[],
                InterfaceLocale::English,
            ),
            Some(SessionWindowNote {
                text: "Effective session window: 872K (set by Sonnet · gpt-6.2-sol)".into(),
                is_error: false,
            })
        );

        let custom_compaction = json!({
            "mode": "custom",
            "providerId": "small-compact",
            "model": "summary-256k"
        });
        assert_eq!(
            effective_session_window_note(
                &draft,
                &providers,
                Some("main"),
                Some(&custom_compaction),
                &[],
                InterfaceLocale::Chinese,
            ),
            Some(SessionWindowNote {
                text: "当前会话生效窗口：256K（由 独立压缩 · summary-256k 决定）".into(),
                is_error: false,
            })
        );

        let tiny_compaction = json!({
            "mode": "custom",
            "providerId": "small-compact",
            "model": "tiny-80k"
        });
        let error_note = effective_session_window_note(
            &draft,
            &providers,
            Some("main"),
            Some(&tiny_compaction),
            &[],
            InterfaceLocale::Chinese,
        )
        .unwrap();
        assert!(error_note.is_error);
        assert!(error_note.text.contains("独立压缩 · tiny-80k"));

        let mut all_1m = ClaudeRoleAssignments::new();
        all_1m.insert(
            "opus".into(),
            ClaudeRoleAssignment {
                provider_id: "main".into(),
                model: "claude-opus-5-5".into(),
                effort: None,
            },
        );
        assert_eq!(
            effective_session_window_note(
                &all_1m,
                &providers,
                Some("main"),
                None,
                &[],
                InterfaceLocale::Chinese,
            ),
            Some(SessionWindowNote {
                text: "当前会话生效窗口：1M".into(),
                is_error: false,
            })
        );
    }
}
