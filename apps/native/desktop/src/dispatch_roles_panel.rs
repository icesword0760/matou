//! Unified Matou-local dispatch settings (multi-role roster) and live prompt previews.

mod guides;
mod handbook;

use guides::Topic;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Agents,
    Document(DispatchDocument),
    Guide(Topic),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewMode {
    Lead,
    Worker,
}

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gpui::{prelude::*, *};
use matou_native_core::{
    dispatch_model_catalog::{
        DispatchModelCatalog, foreman::ForemanModelResolution, probe_local_cli_models,
    },
    dispatch_roles::{
        BUILTIN_AGENTS, DispatchDocument, DispatchRole, DispatchRoleMode, DispatchRolesConfig,
        DispatchRolesSnapshot, DispatchRolesStore, ROLE_MAX_CHARS, ROLE_NAME_MAX_CHARS,
        STARTER_ROLE_TEMPLATES, agent_display_name, agy_effort_suffix, default_agent_params,
        effort_is_fixed, format_roles_markdown, format_worker_role_preview, speed_options,
        valid_role_name,
    },
    sessions::InterfaceLocale,
};

use crate::{
    rename_input::{RenameInput, RenameInputEvent},
    settings_shell::{FocusRingStyle, focus_ring_with, icon, shadow},
    skin_engine::ResolvedSkin,
    theme_tokens::WorkspacePalette,
    workspace::CardTooltip,
};

const NUMBER_LIMITS: [(f64, f64); 4] = [(1., 60.), (5., 180.), (1., 60.), (0., 5.)];

#[cfg(debug_assertions)]
#[derive(Default)]
pub struct DispatchLayoutProbe {
    pub panel: Bounds<Pixels>,
    pub policy: Bounds<Pixels>,
    pub policy_content_bottom: Pixels,
    pub description: Bounds<Pixels>,
    pub number_labels: [Bounds<Pixels>; 4],
    pub footer: Bounds<Pixels>,
    pub file_text: String,
}

#[cfg(debug_assertions)]
thread_local! {
    static DISPATCH_LAYOUT_PROBE: RefCell<Option<DispatchLayoutProbe>> = const { RefCell::new(None) };
}

#[cfg(debug_assertions)]
pub fn probe_dispatch_layout(draw: impl FnOnce()) -> DispatchLayoutProbe {
    DISPATCH_LAYOUT_PROBE.replace(Some(DispatchLayoutProbe::default()));
    draw();
    DISPATCH_LAYOUT_PROBE.take().unwrap()
}

#[cfg(debug_assertions)]
fn observe_layout(
    element: Div,
    observe: impl Fn(&mut DispatchLayoutProbe, &[Bounds<Pixels>]) + 'static,
) -> Div {
    if !DISPATCH_LAYOUT_PROBE.with_borrow(Option::is_some) {
        return element;
    }
    element.on_children_prepainted(move |children, _, _| {
        DISPATCH_LAYOUT_PROBE.with_borrow_mut(|probe| {
            if let Some(probe) = probe {
                observe(probe, &children);
            }
        });
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Choice {
    Default,
    PreviewWorker,
    Agent(usize),
    Mode(usize),
    Model(usize),
    Effort(usize),
    Speed(usize),
}

impl Choice {
    fn slot(self) -> usize {
        match self {
            Self::Default => 0,
            Self::PreviewWorker => 1,
            Self::Agent(index) => 2 + 5 * index,
            Self::Mode(index) => 3 + 5 * index,
            Self::Model(index) => 4 + 5 * index,
            Self::Effort(index) => 5 + 5 * index,
            Self::Speed(index) => 6 + 5 * index,
        }
    }
}

struct ChoiceItem {
    value: String,
    label: String,
    group: String,
    disabled: bool,
}

impl ChoiceItem {
    fn new(value: &str, label: &str) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            group: String::new(),
            disabled: false,
        }
    }

    fn disabled(value: &str, label: &str) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            group: String::new(),
            disabled: true,
        }
    }
}

struct Menu {
    choice: Choice,
    active: usize,
}

struct RoleWidgets {
    id: String,
    name_input: Entity<RenameInput>,
    role_input: Entity<RenameInput>,
    enabled_focus: FocusHandle,
    agent_focus: FocusHandle,
    mode_focus: FocusHandle,
    model_focus: FocusHandle,
    effort_focus: FocusHandle,
    speed_focus: FocusHandle,
    up_focus: FocusHandle,
    down_focus: FocusHandle,
    delete_focus: FocusHandle,
    reset_focus: FocusHandle,
    starter_focus: [FocusHandle; 3],
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone, Copy)]
struct Colors {
    palette: WorkspacePalette,
    card: u32,
    control: u32,
    popup: u32,
    primary_text: u32,
    checkbox_text: u32,
    checkbox_fill: u32,
    input_text: u32,
    error: u32,
    success: u32,
}

impl Colors {
    fn new(skin: &ResolvedSkin) -> Self {
        let palette = skin.palette.workspace;
        if skin.is_custom {
            return Self {
                palette,
                card: skin.settings_ext.card_bg,
                control: skin.palette.settings.input_background,
                popup: skin.palette.settings.dialog,
                primary_text: skin.settings_ext.primary_text,
                checkbox_text: if skin.has_authored_accent() {
                    skin.settings_ext.primary_text
                } else {
                    u32::MAX
                },
                checkbox_fill: if skin.has_authored_accent() {
                    skin.palette.settings.language_primary
                } else {
                    palette.accent
                },
                input_text: skin.palette.settings.input_text,
                error: skin.palette.settings.language_error,
                success: skin.settings_ext.badge_cool_text,
            };
        }
        if skin.settings_is_dark() {
            Self {
                palette,
                primary_text: skin.settings_ext.primary_text,
                checkbox_text: u32::MAX,
                checkbox_fill: palette.accent,
                input_text: palette.text,
                card: 0x171b22ff,
                control: 0x232936ff,
                popup: 0x171b22ff,
                error: 0xff9b94ff,
                success: 0x72bd83ff,
            }
        } else {
            Self {
                palette,
                primary_text: skin.settings_ext.primary_text,
                checkbox_text: u32::MAX,
                checkbox_fill: palette.accent,
                input_text: palette.text,
                card: 0xffffffff,
                control: 0xffffffff,
                popup: 0xffffffff,
                error: 0xb34d47ff,
                success: 0x16794bff,
            }
        }
    }

    fn card(self) -> Div {
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(px(7.))
            .px(px(12.))
            .py(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgba(self.palette.line))
            .bg(rgba(self.card))
    }

    fn field(self) -> Div {
        div()
            .relative()
            .h(px(34.))
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(9.))
            .min_w_0()
            .rounded(px(6.))
            .border_1()
            .border_color(rgba(self.palette.line_strong))
            .bg(rgba(self.control))
            .text_size(px(12.))
    }

    fn agent_dot(self, agent: &str) -> u32 {
        match agent {
            "codex" => 0x10a37fff,
            "dsh" => 0x7c5cffff,
            "agy" => 0x3362e6ff,
            _ => self.palette.muted,
        }
    }
}

pub struct DispatchRolesPanel {
    documents: [handbook::Editor; 5],
    page: Page,
    reader: Option<Entity<RenameInput>>,
    guides: guides::Controls,
    last_template: DispatchDocument,
    last_rule: DispatchDocument,
    document_tabs: [FocusHandle; 12],
    attachments_focus: FocusHandle,
    show_attachments: bool,
    store: Rc<DispatchRolesStore>,
    data_root: PathBuf,
    saved: DispatchRolesConfig,
    draft: DispatchRolesConfig,
    catalog: DispatchModelCatalog,
    last_resolution: Option<ForemanModelResolution>,
    numbers: [Entity<RenameInput>; 4],
    role_widgets: Vec<RoleWidgets>,
    search: Entity<RenameInput>,
    locale: InterfaceLocale,
    skin: Arc<ResolvedSkin>,
    default_role_focus: FocusHandle,
    preview_worker_focus: FocusHandle,
    preview_tab_focus: [FocusHandle; 2],
    anchor_bounds: Rc<RefCell<HashMap<Choice, Bounds<Pixels>>>>,
    menu: Option<Menu>,
    menu_scroll: ScrollHandle,
    agent_scroll: ScrollHandle,
    pane_width: Rc<Cell<Pixels>>,
    add_role_focus: FocusHandle,
    refresh_focus: FocusHandle,
    preview_focus: FocusHandle,
    restore_focus: FocusHandle,
    save_focus: FocusHandle,
    preview: bool,
    preview_mode: PreviewMode,
    preview_worker_id: String,
    refreshing: bool,
    refresh_status: Option<&'static str>,
    refresh_generation: u64,
    save_status: Option<Result<(), String>>,
    _subscriptions: Vec<Subscription>,
}

impl DispatchRolesPanel {
    pub fn new(
        store: Rc<DispatchRolesStore>,
        snapshot: DispatchRolesSnapshot,
        documents: [(DispatchDocument, String); 5],
        locale: InterfaceLocale,
        skin: Arc<ResolvedSkin>,
        cx: &mut Context<Self>,
    ) -> Self {
        let data_root = snapshot
            .path
            .parent()
            .expect("dispatch roles data root")
            .to_path_buf();
        let catalog = DispatchModelCatalog::load(&data_root);
        let saved = snapshot.config;
        let mut subscriptions = Vec::new();
        let numbers = std::array::from_fn(|index| {
            let input = cx.new(|cx| Self::compact_input(Self::number_text(&saved, index), cx));
            subscriptions.push(cx.subscribe(&input, move |this, input, event, cx| {
                if matches!(event, RenameInputEvent::Changed) && !input.read(cx).composing() {
                    this.number_edited(index, cx);
                }
            }));
            input
        });
        let role_widgets = saved
            .roles
            .iter()
            .map(|role| Self::make_role_widgets(role, cx))
            .collect();
        let preview_worker_id = saved
            .roles
            .iter()
            .find(|r| r.id == "review")
            .or_else(|| saved.roles.first())
            .map(|r| r.id.clone())
            .unwrap_or_default();
        let search = cx.new(|cx| Self::compact_input(String::new(), cx));
        subscriptions.push(cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, RenameInputEvent::Changed)
                && let Some(menu) = &mut this.menu
            {
                menu.active = 0;
                this.menu_scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }
        }));
        let documents = documents.map(|(kind, text)| {
            let editor = handbook::Editor::new(kind, text, cx);
            subscriptions.push(cx.subscribe(&editor.editor, move |this, _, event, cx| {
                if matches!(event, RenameInputEvent::Changed) {
                    this.documents[kind as usize].changed(cx);
                    cx.notify();
                }
            }));
            editor
        });
        let mut panel = Self {
            documents,
            page: Page::Agents,
            reader: None,
            guides: guides::Controls::new(cx),
            last_template: DispatchDocument::Brief,
            last_rule: DispatchDocument::Handbook,
            attachments_focus: cx.focus_handle().tab_stop(true),
            show_attachments: false,
            document_tabs: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            store,
            last_resolution: ForemanModelResolution::load(&data_root),
            data_root,
            draft: saved.clone(),
            saved,
            catalog,
            numbers,
            role_widgets,
            search,
            locale,
            skin: skin.clone(),
            default_role_focus: cx.focus_handle().tab_stop(true),
            preview_worker_focus: cx.focus_handle().tab_stop(true),
            preview_tab_focus: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            anchor_bounds: Rc::default(),
            menu: None,
            menu_scroll: ScrollHandle::new(),
            agent_scroll: ScrollHandle::new(),
            pane_width: Rc::default(),
            add_role_focus: cx.focus_handle().tab_stop(true),
            refresh_focus: cx.focus_handle().tab_stop(true),
            preview_focus: cx.focus_handle().tab_stop(true),
            restore_focus: cx.focus_handle().tab_stop(true),
            save_focus: cx.focus_handle().tab_stop(true),
            preview: false,
            preview_mode: PreviewMode::Lead,
            preview_worker_id,
            refreshing: false,
            refresh_status: None,
            refresh_generation: 0,
            save_status: None,
            _subscriptions: subscriptions,
        };
        panel.configure(locale, skin, cx);
        // Filesystem and login-shell discovery must not delay the first frame.
        let snapshot = panel.catalog.clone();
        let roles = panel.draft.clone();
        let stale = cx
            .background_executor()
            .spawn(async move { snapshot.is_stale(&roles) });
        cx.spawn(async move |this, cx| {
            if stale.await {
                let _ = this.update(cx, |panel, cx| {
                    if panel.refresh_generation == 0 {
                        panel.refresh(false, cx);
                    }
                });
            }
        })
        .detach();
        panel
    }

    fn make_role_widgets(role: &DispatchRole, cx: &mut Context<Self>) -> RoleWidgets {
        let id = role.id.clone();
        let mut subscriptions = Vec::new();
        let name_input = cx.new(|cx| Self::compact_input(role.name.clone(), cx));
        let name_role_id = id.clone();
        subscriptions.push(cx.subscribe(&name_input, move |this, input, event, cx| {
            if matches!(event, RenameInputEvent::Changed)
                && !input.read(cx).composing()
                && let Some(item) = this.draft.roles.iter_mut().find(|r| r.id == name_role_id)
                && item.name != input.read(cx).text
            {
                item.name.clone_from(&input.read(cx).text);
                this.changed(cx);
            }
        }));
        let role_focus = cx.focus_handle().tab_stop(true);
        let role_input = cx.new(|cx| {
            let mut input = RenameInput::instructions(role.role.clone(), role_focus, cx);
            input.set_inline_document_layout(px(8.));
            input
        });
        let text_role_id = id.clone();
        subscriptions.push(cx.subscribe(&role_input, move |this, input, event, cx| {
            if matches!(event, RenameInputEvent::Changed)
                && !input.read(cx).composing()
                && let Some(item) = this.draft.roles.iter_mut().find(|r| r.id == text_role_id)
                && item.role != input.read(cx).text
            {
                item.role.clone_from(&input.read(cx).text);
                this.changed(cx);
            }
        }));
        let focus = || cx.focus_handle().tab_stop(true);
        RoleWidgets {
            id,
            name_input,
            role_input,
            enabled_focus: focus(),
            agent_focus: focus(),
            mode_focus: focus(),
            model_focus: focus(),
            effort_focus: focus(),
            speed_focus: focus(),
            up_focus: focus(),
            down_focus: focus(),
            delete_focus: focus(),
            reset_focus: focus(),
            starter_focus: std::array::from_fn(|_| focus()),
            _subscriptions: subscriptions,
        }
    }

    fn style_input(
        input: &Entity<RenameInput>,
        text_color: Rgba,
        placeholder_color: Rgba,
        placeholder: &str,
        cx: &mut App,
    ) {
        let current = input.read(cx);
        if current.text_color != Some(text_color)
            || current.placeholder_color != Some(placeholder_color)
            || current.placeholder != placeholder
        {
            input.update(cx, |input, cx| {
                input.text_color = Some(text_color);
                input.placeholder_color = Some(placeholder_color);
                input.placeholder = placeholder.into();
                cx.notify();
            });
        }
    }

    fn style_role_widget(&self, widget: &RoleWidgets, cx: &mut App) {
        let colors = Colors::new(&self.skin);
        let input_text = rgba(colors.input_text);
        let muted = rgba(colors.palette.muted);
        Self::style_input(
            &widget.name_input,
            input_text,
            muted,
            self.text("输入岗位名称…", "Role name…"),
            cx,
        );
        Self::style_input(
            &widget.role_input,
            input_text,
            muted,
            self.text(
                "用 2～4 句写清：何时派给该岗位、站在什么视角负责什么、不能做什么…",
                "2–4 sentences: when to route here, perspective, and boundaries…",
            ),
            cx,
        );
    }

    pub fn configure(
        &mut self,
        locale: InterfaceLocale,
        skin: Arc<ResolvedSkin>,
        cx: &mut Context<Self>,
    ) {
        let changed = self.locale != locale || !Arc::ptr_eq(&self.skin, &skin);
        self.locale = locale;
        self.skin = skin;
        let colors = Colors::new(&self.skin);
        let input_text = rgba(colors.input_text);
        let muted = rgba(colors.palette.muted);
        for input in self
            .numbers
            .iter()
            .chain([&self.search])
            .chain(&self.reader)
            .chain(
                self.documents
                    .iter()
                    .flat_map(|doc| [&doc.editor, &doc.original]),
            )
        {
            let placeholder = if *input == self.search {
                self.text("搜索模型…", "Search models…")
            } else {
                ""
            };
            Self::style_input(input, input_text, muted, placeholder, cx);
        }
        for widget in &self.role_widgets {
            self.style_role_widget(widget, cx);
        }
        if changed {
            cx.notify();
        }
    }

    fn compact_input(text: String, cx: &mut Context<RenameInput>) -> RenameInput {
        let mut input = RenameInput::new(text, cx);
        input.search_style = true;
        input.placeholder.clear();
        input
    }

    fn text(&self, zh: &'static str, en: &'static str) -> &'static str {
        self.locale.text(zh, en)
    }

    fn agent_label(&self, id: &str) -> String {
        if id == "agy" {
            self.text("Antigravity（反重力）", "Antigravity").to_owned()
        } else {
            agent_display_name(id).to_owned()
        }
    }

    fn number_text(config: &DispatchRolesConfig, index: usize) -> String {
        match index {
            0 => config.idle_min.to_string(),
            1 => config.max_min.to_string(),
            2 => config.ask_wait_min.to_string(),
            _ => config.retries.to_string(),
        }
    }

    fn parsed_number(&self, index: usize, cx: &App) -> Option<f64> {
        let input = self.numbers[index].read(cx);
        let raw = input.text.trim();
        if index == 3 {
            return raw
                .parse::<u8>()
                .ok()
                .filter(|value| *value <= 5)
                .map(f64::from);
        }
        let (min, max) = NUMBER_LIMITS[index];
        raw.parse::<f64>()
            .ok()
            .filter(|value| (min..=max).contains(value))
    }

    fn number_edited(&mut self, index: usize, cx: &mut Context<Self>) {
        let canonical_text = Self::number_text(&self.draft, index);
        if let Some(value) = self.parsed_number(index, cx) {
            match index {
                0 => self.draft.idle_min = value,
                1 => self.draft.max_min = value,
                2 => self.draft.ask_wait_min = value,
                _ => self.draft.retries = value as u8,
            }
        }
        if self.numbers[index].read(cx).text == canonical_text {
            cx.notify();
        } else {
            self.changed(cx);
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.save_status = None;
        cx.notify();
    }

    fn enabled_role_exists(&self) -> bool {
        self.draft.roles.iter().any(|role| role.enabled)
    }

    fn duplicate_names(&self, cx: &App) -> HashSet<String> {
        let mut seen = HashSet::new();
        let mut duplicates = HashSet::new();
        for widget in &self.role_widgets {
            let key = widget.name_input.read(cx).text.trim().to_lowercase();
            if !key.is_empty() && !seen.insert(key.clone()) {
                duplicates.insert(key);
            }
        }
        duplicates
    }

    fn validation_error(&self, cx: &App) -> Option<String> {
        if !self.enabled_role_exists() {
            return Some(
                self.text("至少保留一个启用的岗位", "Enable at least one role")
                    .to_owned(),
            );
        }
        let mut seen = HashSet::new();
        for (role, widget) in self.draft.roles.iter().zip(&self.role_widgets) {
            let name_raw = &widget.name_input.read(cx).text;
            let trimmed = name_raw.trim();
            if trimmed.is_empty() {
                return Some(self.text("岗位名称不能为空", "Role name is required").to_owned());
            }
            if !valid_role_name(trimmed) {
                return Some(if self.locale == InterfaceLocale::Chinese {
                    format!(
                        "岗位名「{trimmed}」不能含空格、引号或斜杠，且不超过 {ROLE_NAME_MAX_CHARS} 字"
                    )
                } else {
                    format!(
                        "Role “{trimmed}” cannot contain spaces, quotes or slashes (max {ROLE_NAME_MAX_CHARS} chars)"
                    )
                });
            }
            let lower = trimmed.to_lowercase();
            if !seen.insert(lower) {
                return Some(if self.locale == InterfaceLocale::Chinese {
                    format!("岗位名称「{trimmed}」重复，请区分命名")
                } else {
                    format!("Duplicate role name “{trimmed}”")
                });
            }
            let len = widget
                .role_input
                .read(cx)
                .text
                .replace("\r\n", "\n")
                .chars()
                .count();
            if len > ROLE_MAX_CHARS {
                return Some(if self.locale == InterfaceLocale::Chinese {
                    format!("「{}」的职责文案超出 {ROLE_MAX_CHARS} 字上限", role.name.trim())
                } else {
                    format!(
                        "“{}” exceeds the {ROLE_MAX_CHARS}-character limit",
                        role.name.trim()
                    )
                });
            }
        }
        if !(0..4).all(|index| self.parsed_number(index, cx).is_some()) {
            return Some(
                self.text("请修正标红的监督参数", "Fix the highlighted supervision values")
                    .to_owned(),
            );
        }
        None
    }

    fn can_save(&self, cx: &App) -> bool {
        self.draft != self.saved && self.validation_error(cx).is_none() && !self.composing(cx)
    }

    fn replace_input(input: &Entity<RenameInput>, text: &str, window: &mut Window, cx: &mut App) {
        let current = input.read(cx);
        if current.text == text {
            return;
        }
        let length = current.text.encode_utf16().count();
        input.update(cx, |editor, cx| {
            editor.replace_text_in_range(Some(0..length), text, window, cx)
        });
    }

    fn sync_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (index, input) in self.numbers.iter().enumerate() {
            Self::replace_input(input, &Self::number_text(&self.draft, index), window, cx);
        }
        let mut existing: HashMap<String, RoleWidgets> = self
            .role_widgets
            .drain(..)
            .map(|widget| (widget.id.clone(), widget))
            .collect();
        let mut next = Vec::with_capacity(self.draft.roles.len());
        for role in &self.draft.roles {
            if let Some(widget) = existing.remove(&role.id) {
                Self::replace_input(&widget.name_input, &role.name, window, cx);
                Self::replace_input(&widget.role_input, &role.role, window, cx);
                next.push(widget);
            } else {
                let widget = Self::make_role_widgets(role, cx);
                self.style_role_widget(&widget, cx);
                next.push(widget);
            }
        }
        self.role_widgets = next;
        if !self.draft.roles.iter().any(|r| r.id == self.preview_worker_id) {
            self.preview_worker_id = self
                .draft
                .roles
                .iter()
                .find(|r| r.id == "review")
                .or_else(|| self.draft.roles.first())
                .map(|r| r.id.clone())
                .unwrap_or_default();
        }
    }

    fn add_role(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.anchor_bounds.borrow_mut().clear();
        let role = DispatchRole::new_custom("codex");
        let id = role.id.clone();
        let widget = Self::make_role_widgets(&role, cx);
        self.style_role_widget(&widget, cx);
        let name_focus = widget.name_input.read(cx).focus.clone();
        self.draft.roles.insert(0, role);
        self.role_widgets.insert(0, widget);
        self.preview_worker_id = id;
        self.agent_scroll.set_offset(point(px(0.), px(0.)));
        window.focus(&name_focus);
        self.changed(cx);
    }

    fn move_role(&mut self, index: usize, delta: isize, cx: &mut Context<Self>) {
        let Some(target) = index.checked_add_signed(delta) else {
            return;
        };
        if index >= self.draft.roles.len() || target >= self.draft.roles.len() {
            return;
        }
        self.menu = None;
        self.anchor_bounds.borrow_mut().clear();
        self.draft.roles.swap(index, target);
        self.role_widgets.swap(index, target);
        self.changed(cx);
    }

    fn delete_role(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.draft.roles.len() <= 1 || index >= self.draft.roles.len() {
            return;
        }
        self.menu = None;
        self.anchor_bounds.borrow_mut().clear();
        let removed = self.draft.roles.remove(index);
        self.role_widgets.remove(index);
        if self.preview_worker_id == removed.id {
            self.preview_worker_id = self
                .draft
                .roles
                .first()
                .map(|r| r.id.clone())
                .unwrap_or_default();
        }
        self.draft.normalize_default_role();
        self.changed(cx);
    }

    fn apply_starter(
        &mut self,
        index: usize,
        starter_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tpl) = STARTER_ROLE_TEMPLATES.get(starter_idx) else {
            return;
        };
        let base_name = self.text(tpl.name_zh, tpl.name_en);
        let mut candidate = base_name.to_owned();
        let mut suffix = 2usize;
        while self.draft.roles.iter().enumerate().any(|(i, r)| {
            i != index && r.name.trim().eq_ignore_ascii_case(candidate.trim())
        }) {
            candidate = format!("{base_name}-{suffix}");
            suffix += 1;
        }
        let (_, _, default_speed) = default_agent_params(tpl.agent);
        if let Some(role) = self.draft.roles.get_mut(index) {
            role.name = candidate.clone();
            role.agent = tpl.agent.into();
            role.model = tpl.model.into();
            role.effort = tpl.effort.into();
            role.speed = default_speed.map(str::to_owned);
            role.mode = tpl.mode;
            role.role = tpl.role.into();
        }
        if let Some(widget) = self.role_widgets.get(index) {
            Self::replace_input(&widget.name_input, &candidate, window, cx);
            Self::replace_input(&widget.role_input, tpl.role, window, cx);
        }
        self.draft.normalize_default_role();
        self.changed(cx);
    }

    fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.anchor_bounds.borrow_mut().clear();
        self.draft = DispatchRolesConfig::default();
        self.sync_inputs(window, cx);
        self.changed(cx);
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_save(cx) {
            return;
        }
        self.menu = None;
        self.anchor_bounds.borrow_mut().clear();
        match self.store.save(self.draft.clone()) {
            Ok(snapshot) => {
                self.saved = snapshot.config.clone();
                self.draft = snapshot.config;
                self.sync_inputs(window, cx);
                self.save_status = Some(Ok(()));
            }
            Err(error) => self.save_status = Some(Err(error.to_string())),
        }
        cx.notify();
    }

    fn refresh(&mut self, show_feedback: bool, cx: &mut Context<Self>) {
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        self.refresh_status = None;
        self.refresh_generation += 1;
        let generation = self.refresh_generation;
        let root = self.data_root.clone();
        let roles = self.draft.clone();
        let requested = BUILTIN_AGENTS.iter().filter(|id| roles.enabled(id)).count();
        let probe = cx
            .background_executor()
            .spawn(async move { probe_local_cli_models(&root, &roles) });
        cx.spawn(async move |this, cx| {
            let result = probe.await;
            if this
                .update(cx, |this, cx| {
                    this.catalog = result.catalog;
                    this.last_resolution = ForemanModelResolution::load(&this.data_root);
                    this.refreshing = false;
                    this.refresh_status = show_feedback.then_some(
                        match [result.codex_updated, result.agy_updated, result.dsh_updated]
                            .into_iter()
                            .filter(|updated| *updated)
                            .count()
                        {
                            0 if requested == 0 => "disabled",
                            0 => "failed",
                            _ if result.cache_error.is_some() => "cache",
                            count if count == requested => "ok",
                            _ => "partial",
                        },
                    );
                    if let Some(menu) = &mut this.menu {
                        menu.active = 0;
                        this.menu_scroll.set_offset(point(px(0.), px(0.)));
                    }
                    cx.notify();
                })
                .is_err()
                || !show_feedback
            {
                return;
            }
            cx.background_executor().timer(Duration::from_secs(4)).await;
            let _ = this.update(cx, |this, cx| {
                if this.refresh_generation == generation {
                    this.refresh_status = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn mode_label(&self, mode: DispatchRoleMode) -> &'static str {
        match mode {
            DispatchRoleMode::Auto => self.text("按职责自动派", "Auto by role"),
            DispatchRoleMode::Explicit => self.text("仅点名时派", "Only when named"),
        }
    }

    fn effort_label(&self, effort: &str) -> String {
        crate::provider_settings::effort_label(effort,self.locale).into()
    }

    fn efforts(&self, role: &DispatchRole) -> Vec<String> {
        if effort_is_fixed(&role.agent, &role.model) {
            return Vec::new();
        }
        if role.agent == "agy"
            && let Some(effort) = agy_effort_suffix(&role.model)
        {
            return vec![effort.into()];
        }
        if let Some(model) = self
            .catalog
            .models(&role.agent)
            .iter()
            .find(|model| model.value == role.model)
        {
            return model.efforts.clone();
        }
        Vec::new()
    }

    fn choice_focus(&self, choice: Choice) -> Option<&FocusHandle> {
        match choice {
            Choice::Default => Some(&self.default_role_focus),
            Choice::PreviewWorker => Some(&self.preview_worker_focus),
            Choice::Agent(i) => self.role_widgets.get(i).map(|w| &w.agent_focus),
            Choice::Mode(i) => self.role_widgets.get(i).map(|w| &w.mode_focus),
            Choice::Model(i) => self.role_widgets.get(i).map(|w| &w.model_focus),
            Choice::Effort(i) => self.role_widgets.get(i).map(|w| &w.effort_focus),
            Choice::Speed(i) => self.role_widgets.get(i).map(|w| &w.speed_focus),
        }
    }

    fn all_choices(&self) -> Vec<Choice> {
        let mut out = vec![Choice::Default, Choice::PreviewWorker];
        for i in 0..self.draft.roles.len() {
            out.push(Choice::Agent(i));
            out.push(Choice::Mode(i));
            out.push(Choice::Model(i));
            out.push(Choice::Effort(i));
            out.push(Choice::Speed(i));
        }
        out
    }

    fn selected(&self, choice: Choice) -> &str {
        match choice {
            Choice::Default => &self.draft.default_role,
            Choice::PreviewWorker => &self.preview_worker_id,
            Choice::Agent(index) => self
                .draft
                .roles
                .get(index)
                .map_or("", |role| role.agent.as_str()),
            Choice::Mode(index) => self
                .draft
                .roles
                .get(index)
                .map_or("auto", |role| role.mode.as_str()),
            Choice::Model(index) => self
                .draft
                .roles
                .get(index)
                .map_or("", |role| role.model.as_str()),
            Choice::Effort(index) => self.draft.roles.get(index).map_or("", |role| {
                if role.agent == "agy" {
                    agy_effort_suffix(&role.model).unwrap_or(&role.effort)
                } else {
                    &role.effort
                }
            }),
            Choice::Speed(index) => self
                .draft
                .roles
                .get(index)
                .and_then(|role| role.speed.as_deref())
                .unwrap_or("default"),
        }
    }

    fn model_label(&self, value: &str, label: &str) -> String {
        if self.locale == InterfaceLocale::Chinese {
            return label.into();
        }
        if let Some((_, suffix)) = label.split_once("（当前 ") {
            return format!(
                "{value} · Latest (currently {})",
                suffix.trim_end_matches('）')
            );
        }
        label
            .replace("主力系列最新", "Latest main series")
            .replace("跨系列最高", "Best series")
            .replace("前沿系列最新", "Latest frontier series")
            .replace("均衡系列最新", "Latest balanced series")
            .replace("快速系列最新", "Latest fast series")
            .replace("系列最新", "Latest series")
            .replace("默认", "Default")
            .replace('（', " (")
            .replace('）', ")")
    }

    fn group_label(&self, group: &str) -> String {
        if self.locale == InterfaceLocale::Chinese || group.is_empty() {
            return group.into();
        }
        if group.starts_with("系列") {
            "Dynamic series"
        } else if group.starts_with("本机") {
            "Installed models"
        } else if group.starts_with("Orchestrator") {
            "Orchestrators · No separate reasoning level"
        } else if group.starts_with("Gemini") {
            "Gemini series by reasoning level"
        } else {
            "Cross-ecosystem and fixed models"
        }
        .into()
    }

    fn choices(&self, choice: Choice) -> Vec<ChoiceItem> {
        match choice {
            Choice::Default => self
                .draft
                .roles
                .iter()
                .filter(|role| role.enabled)
                .map(|role| {
                    let name = if role.name.trim().is_empty() {
                        self.text("未命名岗位", "Untitled role")
                    } else {
                        role.name.trim()
                    };
                    ChoiceItem::new(
                        &role.id,
                        &format!(
                            "{name}（{} · {}）",
                            self.agent_label(&role.agent),
                            role.model
                        ),
                    )
                })
                .collect(),
            Choice::PreviewWorker => self
                .draft
                .roles
                .iter()
                .map(|role| {
                    let name = if role.name.trim().is_empty() {
                        self.text("未命名岗位", "Untitled role")
                    } else {
                        role.name.trim()
                    };
                    ChoiceItem::new(&role.id, name)
                })
                .collect(),
            Choice::Agent(_) => vec![
                ChoiceItem::new("codex", &self.agent_label("codex")),
                ChoiceItem::new("dsh", &self.agent_label("dsh")),
                ChoiceItem::new("agy", &self.agent_label("agy")),
                ChoiceItem::disabled(
                    "claude",
                    self.text(
                        "Claude Code（二期接入执行器）",
                        "Claude Code (Phase 2 executor)",
                    ),
                ),
            ],
            Choice::Mode(_) => [DispatchRoleMode::Auto, DispatchRoleMode::Explicit]
                .into_iter()
                .map(|mode| ChoiceItem::new(mode.as_str(), self.mode_label(mode)))
                .collect(),
            Choice::Model(index) => {
                let Some(role) = self.draft.roles.get(index) else {
                    return Vec::new();
                };
                let entries = self.catalog.models(&role.agent);
                let mut options = Vec::with_capacity(entries.len() + 1);
                if !entries.iter().any(|entry| entry.value == role.model) {
                    options.push(ChoiceItem::new(
                        &role.model,
                        &format!(
                            "{}{}",
                            role.model,
                            self.text("（当前已保存）", " (Current selection)")
                        ),
                    ));
                }
                options.extend(entries.iter().map(|entry| ChoiceItem {
                    value: entry.value.clone(),
                    label: self.model_label(&entry.value, &entry.label_for_effort(&role.effort)),
                    group: if role.agent == "dsh" {
                        entry.group.clone()
                    } else {
                        self.group_label(&entry.group)
                    },
                    disabled: false,
                }));
                options
            }
            Choice::Effort(index) => self
                .draft
                .roles
                .get(index)
                .map(|role| {
                    self.efforts(role)
                        .into_iter()
                        .map(|effort| ChoiceItem::new(&effort, &self.effort_label(&effort)))
                        .collect()
                })
                .unwrap_or_default(),
            Choice::Speed(_) => speed_options("codex")
                .iter()
                .zip(["Standard", "Fast", "Ultra fast"])
                .map(|((value, zh), en)| ChoiceItem::new(value, self.text(zh, en)))
                .collect(),
        }
    }

    fn choice_disabled(&self, choice: Choice, options: &[ChoiceItem]) -> bool {
        match choice {
            Choice::Mode(index) => self
                .draft
                .roles
                .get(index)
                .is_none_or(|role| !role.enabled || self.draft.default_role == role.id),
            Choice::Effort(_) => options.len() <= 1,
            _ => options.is_empty(),
        }
    }

    fn filtered_choices(&self, choice: Choice, cx: &App) -> Vec<ChoiceItem> {
        let options = self.choices(choice);
        if !matches!(choice, Choice::Model(_)) {
            return options;
        }
        let query = self.search.read(cx).text.trim().to_lowercase();
        options
            .into_iter()
            .filter(|option| {
                option.value.to_lowercase().contains(&query)
                    || option.label.to_lowercase().contains(&query)
                    || option.group.to_lowercase().contains(&query)
            })
            .collect()
    }

    fn open_menu(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let options = self.choices(choice);
        if self.choice_disabled(choice, &options) {
            return;
        }
        if self.menu.as_ref().is_some_and(|menu| menu.choice == choice) {
            self.close_menu(window, cx);
            return;
        }
        self.menu = None;
        self.search
            .update(cx, |input, cx| input.clear_sensitive(cx));
        let active = options
            .iter()
            .position(|item| !item.disabled && item.value == self.selected(choice))
            .or_else(|| options.iter().position(|item| !item.disabled))
            .unwrap_or(0);
        self.menu = Some(Menu { choice, active });
        self.menu_scroll.set_offset(point(px(0.), px(0.)));
        if active > 0 {
            self.menu_scroll.scroll_to_item(active);
        }
        if matches!(choice, Choice::Model(_)) {
            window.focus(&self.search.read(cx).focus);
        } else if let Some(focus) = self.choice_focus(choice) {
            window.focus(focus);
        }
        cx.notify();
    }

    pub fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if std::mem::take(&mut self.guides.menu_open) {
            window.focus(&self.guides.trigger);
            cx.notify();
            return true;
        }
        let Some(menu) = self.menu.take() else {
            return false;
        };
        if let Some(focus) = self.choice_focus(menu.choice) {
            window.focus(focus);
        }
        cx.notify();
        true
    }

    pub fn composing(&self, cx: &App) -> bool {
        self.numbers.iter().any(|input| input.read(cx).composing())
            || self.role_widgets.iter().any(|widget| {
                widget.name_input.read(cx).composing() || widget.role_input.read(cx).composing()
            })
            || (self.menu.is_some() && self.search.read(cx).composing())
    }

    fn apply_choice(
        &mut self,
        choice: Choice,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_menu(window, cx);
        match choice {
            Choice::Default => {
                self.draft.default_role = value;
                self.draft.normalize_default_role();
            }
            Choice::PreviewWorker => {
                self.preview_worker_id = value;
                cx.notify();
                return;
            }
            Choice::Agent(index) => {
                if !BUILTIN_AGENTS.contains(&value.as_str()) {
                    return;
                }
                if let Some(role) = self.draft.roles.get_mut(index) {
                    if role.agent == value {
                        return;
                    }
                    let (model, effort, speed) = default_agent_params(&value);
                    role.agent = value;
                    role.model = model.into();
                    role.effort = effort.into();
                    role.speed = speed.map(str::to_owned);
                    self.draft.normalize_default_role();
                }
            }
            Choice::Mode(index) => {
                if let Some(role) = self.draft.roles.get_mut(index) {
                    role.mode = if value == "auto" {
                        DispatchRoleMode::Auto
                    } else {
                        DispatchRoleMode::Explicit
                    };
                }
            }
            Choice::Model(index) => {
                let Some(role) = self.draft.roles.get_mut(index) else {
                    return;
                };
                if role.model == value {
                    return;
                }
                role.model = value;
                let efforts = self.efforts(&self.draft.roles[index]);
                let role = &mut self.draft.roles[index];
                if !efforts.contains(&role.effort) {
                    if let Some(effort) = efforts
                        .iter()
                        .find(|effort| *effort == "high")
                        .or_else(|| efforts.last())
                    {
                        role.effort.clone_from(effort);
                    }
                }
            }
            Choice::Effort(index) => {
                if let Some(role) = self.draft.roles.get_mut(index) {
                    role.effort = value;
                }
            }
            Choice::Speed(index) => {
                if let Some(role) = self.draft.roles.get_mut(index) {
                    role.speed = Some(value);
                }
            }
        }
        self.changed(cx);
    }

    fn menu_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.guides.menu_open {
            self.guide_menu_key(event, window, cx);
            return;
        }
        let Some(menu) = self.menu.as_ref() else {
            return;
        };
        let choice = menu.choice;
        let search = matches!(choice, Choice::Model(_));
        if search && self.search.read(cx).composing() {
            return;
        }
        let key = event.keystroke.key.as_str();
        if event.keystroke.modifiers.modified() && key != "tab" {
            return;
        }
        let options = self.filtered_choices(choice, cx);
        let len = options.len();
        let active = menu.active.min(len.saturating_sub(1));
        match key {
            "escape" => {
                self.close_menu(window, cx);
            }
            "tab" => {
                self.close_menu(window, cx);
                if event.keystroke.modifiers.shift {
                    window.focus_prev();
                } else {
                    window.focus_next();
                }
            }
            "enter" | "space" if key == "enter" || !search => {
                if let Some(option) = options.into_iter().nth(active)
                    && !option.disabled
                {
                    self.apply_choice(choice, option.value, window, cx);
                }
            }
            "up" | "down" | "home" | "end"
                if len > 0 && (!search || matches!(key, "up" | "down")) =>
            {
                let next = match key {
                    "home" => options.iter().position(|item| !item.disabled).unwrap_or(0),
                    "end" => options
                        .iter()
                        .rposition(|item| !item.disabled)
                        .unwrap_or(len - 1),
                    "up" => (1..=len)
                        .map(|step| (active + len - step) % len)
                        .find(|&idx| !options[idx].disabled)
                        .unwrap_or(active),
                    _ => (1..=len)
                        .map(|step| (active + step) % len)
                        .find(|&idx| !options[idx].disabled)
                        .unwrap_or(active),
                };
                self.menu.as_mut().unwrap().active = next;
                if next == 0 {
                    self.menu_scroll.set_offset(point(px(0.), px(0.)));
                } else {
                    self.menu_scroll.scroll_to_item(next);
                }
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn button(
        id: impl Into<ElementId>,
        base: Div,
        focus: &FocusHandle,
        enabled: bool,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let button = base.id(id).relative();
        if !enabled {
            return button.opacity(0.45);
        }
        let action = Rc::new(action);
        let key_action = action.clone();
        let mouse_focus = focus.clone();
        button
            .track_focus(focus)
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                window.focus(&mouse_focus);
                cx.stop_propagation();
            })
            .on_click(cx.listener(move |this, event, window, cx| {
                if !matches!(event, ClickEvent::Keyboard(_)) {
                    action(this, window, cx);
                }
                cx.stop_propagation();
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space")
                    && !event.keystroke.modifiers.modified()
                {
                    key_action(this, window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(focus_ring_with(
                focus.clone(),
                6.,
                true,
                FocusRingStyle::Shell,
            ))
    }

    fn checkbox(checked: bool, colors: Colors) -> Div {
        div()
            .flex_none()
            .size(px(15.))
            .rounded(px(3.))
            .border_1()
            .flex()
            .items_center()
            .justify_center()
            .border_color(rgba(if checked {
                colors.checkbox_fill
            } else {
                colors.palette.line_strong
            }))
            .bg(rgba(if checked {
                colors.checkbox_fill
            } else {
                colors.control
            }))
            .text_color(rgba(colors.checkbox_text))
            .text_size(px(11.))
            .line_height(relative(1.))
            .when(checked, |el| el.child("✓"))
    }

    fn action(&self, colors: Colors, label: &'static str, primary: bool) -> Div {
        div()
            .relative()
            .h(px(28.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .px(px(11.))
            .rounded(px(6.))
            .border_1()
            .font_weight(FontWeight(600.))
            .text_size(px(11.))
            .border_color(rgba(if primary {
                colors.palette.accent
            } else {
                colors.palette.line_strong
            }))
            .text_color(rgba(if primary {
                colors.primary_text
            } else {
                colors.palette.text
            }))
            .bg(rgba(if primary {
                colors.palette.accent
            } else {
                colors.control
            }))
            .when(primary && self.skin.is_custom, |button| {
                button.group("settings-primary").child(
                    crate::settings_shell::skin_settings::primary_surface(&self.skin, 6.),
                )
            })
            .child(div().relative().child(label))
    }

    fn accent_outline_action(&self, colors: Colors, label: &'static str) -> Div {
        div()
            .relative()
            .h(px(28.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .px(px(11.))
            .rounded(px(6.))
            .border_1()
            .font_weight(FontWeight(600.))
            .text_size(px(11.))
            .border_color(rgba(colors.palette.accent))
            .text_color(rgba(colors.palette.accent))
            .bg(rgba(colors.palette.accent_soft))
            .child(div().relative().child(label))
    }

    fn icon_button(&self, colors: Colors, glyph: &'static str, danger: bool) -> Div {
        div()
            .relative()
            .size(px(26.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .border_1()
            .border_color(rgba(colors.palette.line_strong))
            .bg(rgba(colors.control))
            .text_size(px(11.))
            .text_color(rgba(colors.palette.muted))
            .hover(move |style| {
                if danger {
                    style
                        .border_color(rgba(colors.error))
                        .text_color(rgba(colors.error))
                } else {
                    style
                        .border_color(rgba(colors.palette.accent))
                        .text_color(rgba(colors.palette.text))
                }
            })
            .child(glyph)
    }

    fn label(colors: Colors, label: impl Into<SharedString>) -> Div {
        Self::label_style(colors).child(label.into())
    }

    fn label_style(colors: Colors) -> Div {
        div()
            .text_size(px(11.))
            .line_height(px(15.))
            .text_color(rgba(colors.palette.muted))
    }

    fn trigger(
        &self,
        choice: Choice,
        options: &[ChoiceItem],
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let selected = self.selected(choice);
        let disabled = self.choice_disabled(choice, options);
        let open = self.menu.as_ref().is_some_and(|menu| menu.choice == choice);
        let label = if let Choice::Effort(index) = choice {
            if let Some(role) = self.draft.roles.get(index)
                && effort_is_fixed(&role.agent, &role.model)
            {
                self.text("固定（无独立档位）", "Fixed (no separate level)")
                    .to_owned()
            } else if options.is_empty() {
                self.text("档位未确认", "Unverified levels").to_owned()
            } else {
                self.effort_label(selected)
            }
        } else {
            options
                .iter()
                .find(|option| option.value == selected)
                .map(|option| option.label.clone())
                .unwrap_or_else(|| self.text("无可用岗位", "No enabled role").to_owned())
        };
        let bounds = self.anchor_bounds.clone();
        let compact_height = matches!(choice, Choice::PreviewWorker | Choice::Mode(_));
        let base = colors
            .field()
            .when(compact_height, |el| el.h(px(28.)))
            .w_full()
            .when(open, |el| el.border_color(rgba(colors.palette.accent)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(label),
            )
            .child(icon("chevron-down", 12., colors.palette.muted >> 8))
            .when(!disabled, |el| {
                el.child(
                    canvas(
                        |_, _, _| (),
                        move |rect, _, window, _| {
                            let previous = bounds.borrow_mut().insert(choice, rect);
                            if open && previous != Some(rect) {
                                window.request_animation_frame();
                            }
                        },
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
            });
        let focus = self
            .choice_focus(choice)
            .unwrap_or(&self.default_role_focus);
        Self::button(
            ("dispatch-choice", choice.slot()),
            base,
            focus,
            !disabled,
            move |this, window, cx| this.open_menu(choice, window, cx),
            cx,
        )
        .when(!disabled, |el| {
            el.hover(move |style| style.border_color(rgba(colors.palette.accent)))
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "down" && !event.keystroke.modifiers.modified() {
                        this.open_menu(choice, window, cx);
                        cx.stop_propagation();
                    }
                }))
        })
    }

    fn render_menu(
        &self,
        viewport: Size<Pixels>,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.menu.as_ref()?;
        let choice = menu.choice;
        let anchor = self.anchor_bounds.borrow().get(&choice).copied()?;
        let options = self.filtered_choices(choice, cx);
        let empty = options.is_empty();
        let selected = self.selected(choice);
        let search = matches!(choice, Choice::Model(_));
        let margin = px(8.);
        let gap = px(4.);
        let width = anchor
            .size
            .width
            .max(px(if search {
                380.
            } else if matches!(choice, Choice::Agent(_)) {
                248.
            } else {
                180.
            }))
            .min(viewport.width - margin * 2.);
        let preferred_height = px(if search { 438. } else { 240. });
        let below = viewport.height - anchor.bottom() - margin - gap;
        let above = anchor.top() - margin - gap;
        let open_above = below < preferred_height && above > below;
        let height = preferred_height.min(if open_above { above } else { below });
        let x = anchor
            .left()
            .clamp(margin, (viewport.width - margin - width).max(margin));
        let (corner, y) = if open_above {
            (Corner::BottomLeft, anchor.top() - gap)
        } else {
            (Corner::TopLeft, anchor.bottom() + gap)
        };
        let mut list = div()
            .id("dispatch-menu-list")
            .min_h_0()
            .max_h((height - px(if search { 47. } else { 10. })).max(px(0.)))
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.menu_scroll)
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation());
        let mut group = String::new();
        for (index, option) in options.into_iter().enumerate() {
            let heading = if !option.group.is_empty() && group != option.group {
                group.clone_from(&option.group);
                Some(Self::label(colors, group.clone()).px(px(7.)).pt(px(4.)))
            } else {
                None
            };
            let is_selected = !option.disabled && option.value == selected;
            let active = !option.disabled && index == menu.active;
            let accent = colors.palette.accent_soft;
            let mut row = div()
                .id(("dispatch-menu-item", index))
                .h(px(28.))
                .px(px(7.))
                .rounded(px(5.))
                .flex()
                .items_center()
                .gap(px(6.))
                .text_size(px(12.))
                .when(option.disabled, |el| {
                    el.opacity(0.5).text_color(rgba(colors.palette.muted))
                })
                .when(!option.disabled, |el| {
                    el.cursor_pointer()
                        .when(is_selected || active, |el| el.bg(rgba(accent)))
                        .when(is_selected, |el| el.text_color(rgba(colors.palette.accent)))
                        .hover(move |el| el.bg(rgba(accent)))
                })
                .child(
                    div()
                        .w(px(13.))
                        .flex_none()
                        .child(if is_selected { "✓" } else { "" }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(option.label),
                );
            if !option.disabled {
                let value = option.value.clone();
                row = row.on_click(cx.listener(move |this, _, window, cx| {
                    this.apply_choice(choice, value.clone(), window, cx);
                    cx.stop_propagation();
                }));
            }
            list = list.child(div().flex_none().children(heading).child(row));
        }
        if empty {
            list = list.child(
                Self::label(colors, self.text("没有匹配的模型", "No matching models")).p(px(8.)),
            );
        }

        let popup = div()
            .id("dispatch-menu")
            .w(width)
            .max_h(height)
            .flex()
            .flex_col()
            .gap(px(3.))
            .p(px(4.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgba(colors.palette.line_strong))
            .bg(rgba(colors.popup))
            .text_color(rgba(colors.palette.text))
            .shadow(vec![if self.skin.is_custom {
                let color = self.skin.popover.shadow;
                shadow(color >> 8, f32::from(color as u8) / 255., 8., 24.)
            } else {
                shadow(0x0e1627, 0.25, 8., 24.)
            }])
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(search, |el| {
                el.child(colors.field().flex_none().child(self.search.clone()))
            })
            .child(list);
        Some(
            deferred(
                anchored()
                    .position(point(x, y))
                    .anchor(corner)
                    .snap_to_window_with_margin(margin)
                    .child(popup),
            )
            .with_priority(101)
            .into_any_element(),
        )
    }

    fn backdrop(&self, viewport: Size<Pixels>, cx: &mut Context<Self>) -> AnyElement {
        deferred(
            anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("dispatch-menu-backdrop")
                    .w(viewport.width)
                    .h(viewport.height)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            if this.guides.menu_open {
                                this.close_menu(window, cx);
                                cx.stop_propagation();
                                return;
                            }
                            let target = this.all_choices().into_iter().find(|choice| {
                                this.anchor_bounds
                                    .borrow()
                                    .get(choice)
                                    .is_some_and(|bounds| bounds.contains(&event.position))
                                    && !this.choice_disabled(*choice, &this.choices(*choice))
                            });
                            if let Some(choice) = target {
                                this.open_menu(choice, window, cx);
                            } else {
                                this.close_menu(window, cx);
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .on_scroll_wheel(|_, _, cx| cx.stop_propagation()),
            ),
        )
        .with_priority(100)
        .into_any_element()
    }

    fn header(&self, colors: Colors, compact: bool, cx: &mut Context<Self>) -> Div {
        let label = if self.refreshing {
            self.text("正在刷新…", "Refreshing…")
        } else {
            self.text("↻ 刷新本机模型", "↻ Refresh local models")
        };
        let feedback = match self.refresh_status {
            Some("failed") => self.text(
                "刷新失败，沿用已有目录",
                "Refresh failed. Kept the existing catalog.",
            ),
            Some("cache") => self.text(
                "已更新可用结果，缓存写入失败",
                "Updated available results. Could not write the cache.",
            ),
            Some("ok") => self.text("已刷新本机模型", "Local models refreshed"),
            Some("disabled") => self.text("未启用岗位", "No roles enabled"),
            Some("partial") => self.text(
                "部分刷新成功，未能读取的目录保持不变",
                "Partial refresh. Unavailable catalogs were kept.",
            ),
            _ => "",
        };
        let add_role = Self::button(
            "dispatch-add-role",
            self.accent_outline_action(colors, self.text("＋ 新增岗位", "+ Add role")),
            &self.add_role_focus,
            true,
            Self::add_role,
            cx,
        );
        let refresh = Self::button(
            "dispatch-refresh",
            self.action(colors, label, false),
            &self.refresh_focus,
            !self.refreshing,
            |this, _, cx| this.refresh(true, cx),
            cx,
        );
        let intro = match self.page {
            Page::Guide(topic) => self.guide_intro(topic),
            Page::Document(DispatchDocument::Handbook) => self.text(
                "主会话和协作者每轮共同遵循的原则。",
                "Shared each round. Edit briefs and reports in Templates.",
            ),
            Page::Document(DispatchDocument::Kickoff) => self.text(
                "双方按这份约定对齐目标、处理分歧和等待答复。",
                "How both parties align, handle disagreements and wait for answers.",
            ),
            Page::Document(DispatchDocument::Review) => self.text(
                "主会话按这份约定检查成果、补验和安排返工。",
                "How the lead verifies the work and requests changes.",
            ),
            Page::Document(DispatchDocument::Brief) => self.text(
                "派活前，主会话按这份模板写交代书。每栏必填，没有就写「无」。",
                "The lead fills every brief field before dispatch. Write “None” if not applicable.",
            ),
            Page::Document(DispatchDocument::Report) => self.text(
                "交活时，协作者按这份模板向主会话汇报。每栏必填，没有就写「无」。",
                "The collaborator reports to the lead. Fill every field or write “None”.",
            ),
            Page::Agents => self.text(
                "按团队岗位配置工具、模型和职责（同一段职责由主会话选人与协作者接活共用）。保存后对新派活生效。",
                "Configure roles, tools, models and shared responsibilities. Changes apply to new tasks.",
            ),
        };
        let stack_tabs = compact || self.pane_width.get() < px(520.);
        let lookup = self.lookup_button(colors, cx);
        div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .flex_none()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .pr(px(36.))
                    .child(
                        div()
                            .text_size(px(19.))
                            .line_height(px(23.))
                            .font_weight(FontWeight(680.))
                            .child(self.text("派活", "Dispatch")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .when(!stack_tabs, |el| {
                                el.child(self.tabs(colors, cx)).child(
                                    div()
                                        .w(px(1.))
                                        .h(px(18.))
                                        .bg(rgba(colors.palette.line_strong)),
                                )
                            })
                            .child(lookup),
                    ),
            )
            .when(stack_tabs, |el| el.child(self.tabs(colors, cx)))
            .child(
                div()
                    .flex()
                    .gap(px(6.))
                    .items_center()
                    .justify_between()
                    .when(compact, |el| el.flex_col().items_start())
                    .child(
                        Self::label(colors, intro)
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal(),
                    )
                    .when(self.page == Page::Agents, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(7.))
                                .child(add_role)
                                .child(refresh),
                        )
                    }),
            )
            .when(self.page == Page::Agents && !feedback.is_empty(), |el| {
                el.child(Self::label(colors, feedback))
            })
    }

    fn number_field(&self, index: usize, colors: Colors, cx: &mut Context<Self>) -> Div {
        let (zh, en) = [
            ("没动静判卡", "Idle timeout"),
            ("单轮最长", "Round limit"),
            ("等回答", "Answer wait"),
            ("重试次数", "Retries"),
        ][index];
        let input = self.numbers[index].clone();
        let focus = input.read(cx).focus.clone();
        let invalid = self.parsed_number(index, cx).is_none();
        let (min, max) = NUMBER_LIMITS[index];
        let label = div()
            .text_size(px(11.))
            .font_weight(FontWeight(600.))
            .child(self.text(zh, en));
        #[cfg(debug_assertions)]
        let label = observe_layout(label, move |probe, children| {
            probe.number_labels[index] = children[0];
        });
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(label)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(
                        colors
                            .field()
                            .id(("dispatch-number", index))
                            .w(px(54.))
                            .flex_none()
                            .h(px(30.))
                            .when(invalid, |el| el.border_color(rgba(colors.error)))
                            .child(input)
                            .child(focus_ring_with(focus, 6., true, FocusRingStyle::Shell)),
                    )
                    .child(Self::label(
                        colors,
                        if index == 3 {
                            self.text("次", "tries")
                        } else {
                            self.text("分钟", "min")
                        },
                    )),
            )
            .when(invalid, |el| {
                el.child(
                    Self::label(
                        colors,
                        if index == 3 {
                            format!("{} {min}–{max}", self.text("请输入整数", "Whole number"))
                        } else {
                            format!("{} {min}–{max}", self.text("范围", "Range"))
                        },
                    )
                    .text_color(rgba(colors.error)),
                )
            })
    }

    fn preview_box(
        &self,
        viewport: Size<Pixels>,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> Div {
        let preview_text = match self.preview_mode {
            PreviewMode::Lead => format_roles_markdown(&self.draft),
            PreviewMode::Worker => self
                .draft
                .roles
                .iter()
                .find(|r| r.id == self.preview_worker_id)
                .or_else(|| self.draft.roles.first())
                .map(format_worker_role_preview)
                .unwrap_or_default(),
        };
        let worker_options = self.choices(Choice::PreviewWorker);
        let tab = |idx: usize, mode: PreviewMode, label: &'static str, cx: &mut Context<Self>| {
            let active = self.preview_mode == mode;
            Self::button(
                ("dispatch-preview-mode", idx),
                div()
                    .h(px(24.))
                    .px(px(8.))
                    .rounded(px(5.))
                    .flex()
                    .items_center()
                    .text_size(px(11.))
                    .font_weight(FontWeight(if active { 600. } else { 450. }))
                    .when(active, |el| {
                        el.bg(rgba(colors.card))
                            .text_color(rgba(colors.palette.text))
                    })
                    .when(!active, |el| el.text_color(rgba(colors.palette.muted)))
                    .child(label),
                &self.preview_tab_focus[idx],
                true,
                move |this, _, cx| {
                    this.preview_mode = mode;
                    cx.notify();
                },
                cx,
            )
        };
        div()
            .flex()
            .flex_col()
            .rounded(px(6.))
            .border_1()
            .border_color(rgba(colors.palette.line))
            .bg(rgba(colors.control))
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .px(px(8.))
                    .py(px(5.))
                    .border_b_1()
                    .border_color(rgba(colors.palette.line))
                    .bg(rgba(colors.palette.line))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .child(tab(
                                0,
                                PreviewMode::Lead,
                                self.text(
                                    "1. 主会话岗位清单（mt-foreman roles）",
                                    "1. Lead roster (mt-foreman roles)",
                                ),
                                cx,
                            ))
                            .child(tab(
                                1,
                                PreviewMode::Worker,
                                self.text("2. 协作者接活收到的岗位定位", "2. Worker role prompt"),
                                cx,
                            )),
                    )
                    .when(self.preview_mode == PreviewMode::Worker, |el| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(Self::label(colors, self.text("预览岗位：", "Role:")))
                                .child(div().w(px(136.)).child(self.trigger(
                                    Choice::PreviewWorker,
                                    &worker_options,
                                    colors,
                                    cx,
                                ))),
                        )
                    }),
            )
            .child(
                div()
                    .id("dispatch-markdown-preview")
                    .max_h((viewport.height / 3.).min(px(260.)))
                    .overflow_y_scroll()
                    .p(px(9.))
                    .text_size(px(11.))
                    .line_height(px(17.))
                    .whitespace_normal()
                    .font_family(if cfg!(windows) { "Consolas" } else { "Menlo" })
                    .child(preview_text),
            )
    }

    fn policy(
        &self,
        narrow: bool,
        compact: bool,
        viewport: Size<Pixels>,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> Div {
        let description = self.text(
            "未指定 --role 时走默认兜底岗位。建议保持 3～6 个边界清晰的核心岗位，避免主会话选人犹豫。",
            "Used when --role is omitted. Keep 3–6 distinct roles so the lead can route clearly.",
        );
        let default = self.choices(Choice::Default);
        let fallback = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .min_w_0()
            .child(Self::label(colors, self.text("默认兜底岗位", "Default role")).flex_none())
            .child(div().flex_1().min_w_0().child(self.trigger(
                Choice::Default,
                &default,
                colors,
                cx,
            )));
        let number_row = |range: std::ops::Range<usize>, cx: &mut Context<Self>| {
            div()
                .flex()
                .gap(px(8.))
                .children(range.map(|index| self.number_field(index, colors, cx)))
        };
        let numbers = if compact {
            div()
                .flex()
                .flex_col()
                .gap(px(7.))
                .child(number_row(0..2, cx))
                .child(number_row(2..4, cx))
        } else {
            number_row(0..4, cx)
        };
        let description = Self::label(colors, description);
        #[cfg(debug_assertions)]
        let description = observe_layout(description, |probe, children| {
            probe.description = children[0];
        });
        let card = colors
            .card()
            .flex_none()
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight(700.))
                            .child(self.text("全局兜底与监督策略", "Fallback and supervision")),
                    )
                    .child(Self::button(
                        "dispatch-preview-toggle",
                        Self::label(
                            colors,
                            if self.preview {
                                self.text("收起提示预览", "Hide prompt preview")
                            } else {
                                self.text("查看双方实际收到的提示预览", "Preview lead & worker prompts")
                            },
                        )
                        .text_color(rgba(colors.palette.accent)),
                        &self.preview_focus,
                        true,
                        |this, _, cx| {
                            this.preview = !this.preview;
                            cx.notify();
                        },
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap(px(12.))
                    .when(narrow, |el| el.flex_col().gap(px(6.)))
                    .child(fallback.when(!narrow, |el| el.w(px(332.)).flex_none()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(description),
                    ),
            )
            .child(numbers)
            .when(self.preview, |el| {
                el.child(self.preview_box(viewport, colors, cx))
            });
        #[cfg(debug_assertions)]
        let card = observe_layout(card, |probe, children| {
            probe.policy_content_bottom = children.last().unwrap().bottom();
        });
        card
    }

    fn role_card(
        &self,
        index: usize,
        duplicates: &HashSet<String>,
        narrow: bool,
        compact: bool,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> Div {
        let role = &self.draft.roles[index];
        let widget = &self.role_widgets[index];
        let role_count = self.draft.roles.len();
        let fallback = self.draft.default_role == role.id && role.enabled;
        let fixed = effort_is_fixed(&role.agent, &role.model);
        let modes = self.choices(Choice::Mode(index));
        let preset_default = role.preset_default_text();
        let customized_role = preset_default.is_some_and(|default| role.role != default);
        let name_text = widget.name_input.read(cx).text.clone();
        let trimmed_name = name_text.trim();
        let name_invalid =
            !valid_role_name(trimmed_name) || duplicates.contains(&trimmed_name.to_lowercase());
        let role_len = widget
            .role_input
            .read(cx)
            .text
            .replace("\r\n", "\n")
            .chars()
            .count();
        let name_input = widget.name_input.clone();
        let name_focus = name_input.read(cx).focus.clone();
        let role_input = widget.role_input.clone();

        let mut form = div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .min_w_0()
            .when(!narrow, |el| el.w(px(332.)).flex_none());
        for (choice, label) in [
            (Choice::Agent(index), self.text("执行工具", "CLI agent")),
            (Choice::Model(index), self.text("默认模型", "Default model")),
            (Choice::Effort(index), self.text("推理档位", "Reasoning")),
            (Choice::Speed(index), self.text("推理速度", "Speed")),
        ] {
            if matches!(choice, Choice::Speed(_)) && role.agent != "codex" {
                continue;
            }
            let options = self.choices(choice);
            form = form.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(Self::label(colors, label).w(px(67.)).flex_none())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.trigger(choice, &options, colors, cx)),
                    ),
            );
            if role.agent == "codex"
                && matches!(choice, Choice::Model(_))
                && let Some(message) = self
                    .last_resolution
                    .as_ref()
                    .and_then(|last| last.notice(&self.catalog, self.locale))
            {
                form = form.child(
                    Self::label(colors, message)
                        .pl(px(72.))
                        .text_color(rgba(colors.error)),
                );
            }
        }
        if fixed {
            form = form.child(
                Self::label(
                    colors,
                    self.text(
                        "Orchestrator 可自派子代理并行干活",
                        "Orchestrator can run its own subagents in parallel",
                    ),
                )
                .pl(px(72.)),
            );
        }

        let cli_hint = if trimmed_name.is_empty() {
            self.text("--role <岗位名>", "--role <name>").to_owned()
        } else {
            format!("--role {trimmed_name}")
        };
        let show_starters = role.preset_key.is_none() && role.role.trim().is_empty();

        colors
            .card()
            .flex_none()
            .when(!role.enabled, |el| el.opacity(0.68))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .when(compact, |el| el.flex_col().items_start())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap(px(7.))
                            .min_w_0()
                            .child(Self::button(
                                ("dispatch-enabled", index),
                                div()
                                    .flex()
                                    .items_center()
                                    .child(Self::checkbox(role.enabled, colors)),
                                &widget.enabled_focus,
                                true,
                                move |this, _, cx| {
                                    if let Some(item) = this.draft.roles.get_mut(index) {
                                        item.enabled = !item.enabled;
                                    }
                                    this.draft.normalize_default_role();
                                    this.changed(cx);
                                },
                                cx,
                            ))
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(8.))
                                    .rounded_full()
                                    .bg(rgba(colors.agent_dot(&role.agent))),
                            )
                            .child(
                                colors
                                    .field()
                                    .id(("dispatch-role-name", index))
                                    .h(px(28.))
                                    .w(px(148.))
                                    .flex_none()
                                    .font_weight(FontWeight(700.))
                                    .when(name_invalid, |el| el.border_color(rgba(colors.error)))
                                    .child(name_input)
                                    .child(focus_ring_with(
                                        name_focus,
                                        6.,
                                        true,
                                        FocusRingStyle::Shell,
                                    )),
                            )
                            .when(fallback, |el| {
                                el.child(
                                    Self::label(
                                        colors,
                                        self.text("默认兜底主力", "Default fallback"),
                                    )
                                    .text_size(px(10.))
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(px(5.))
                                    .bg(rgba(colors.palette.accent_soft))
                                    .text_color(rgba(colors.palette.accent)),
                                )
                            })
                            .when(!compact, |el| {
                                el.child(
                                    Self::label(colors, cli_hint)
                                        .font_family(if cfg!(windows) {
                                            "Consolas"
                                        } else {
                                            "Menlo"
                                        })
                                        .text_size(px(10.5)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .flex_none()
                            .when(compact, |el| el.w_full())
                            .child(
                                Self::label(colors, self.text("调度方式", "Mode")).flex_none(),
                            )
                            .child(
                                div()
                                    .when(compact, |el| el.flex_1().min_w_0())
                                    .when(!compact, |el| {
                                        el.w(px(if self.locale == InterfaceLocale::English {
                                            142.
                                        } else {
                                            132.
                                        }))
                                    })
                                    .child(self.trigger(Choice::Mode(index), &modes, colors, cx)),
                            )
                            .child(Self::button(
                                ("dispatch-move-up", index),
                                self.icon_button(colors, "↑", false),
                                &widget.up_focus,
                                index > 0,
                                move |this, _, cx| this.move_role(index, -1, cx),
                                cx,
                            ))
                            .child(Self::button(
                                ("dispatch-move-down", index),
                                self.icon_button(colors, "↓", false),
                                &widget.down_focus,
                                index + 1 < role_count,
                                move |this, _, cx| this.move_role(index, 1, cx),
                                cx,
                            ))
                            .child(Self::button(
                                ("dispatch-delete-role", index),
                                self.icon_button(colors, "✕", true),
                                &widget.delete_focus,
                                role_count > 1,
                                move |this, _, cx| this.delete_role(index, cx),
                                cx,
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(px(16.))
                    .when(narrow, |el| el.flex_col().gap(px(8.)))
                    .child(form)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(6.))
                                    .child(
                                        Self::label(
                                            colors,
                                            format!(
                                                "{}  {role_len} / {ROLE_MAX_CHARS} {}",
                                                self.text(
                                                    "职责与岗位准则（主会话选人 & 协作者接活共用）",
                                                    "Responsibilities (shared by lead & worker)",
                                                ),
                                                self.text("字", "chars")
                                            ),
                                        )
                                        .when(role_len > ROLE_MAX_CHARS, |el| {
                                            el.text_color(rgba(colors.error))
                                        }),
                                    )
                                    .when_some(preset_default, |el, default_text| {
                                        el.child(Self::button(
                                            ("dispatch-reset-role", index),
                                            Self::label(
                                                colors,
                                                self.text("恢复默认文案", "Restore default"),
                                            )
                                            .text_color(rgba(if customized_role {
                                                colors.palette.accent
                                            } else {
                                                colors.palette.muted
                                            })),
                                            &widget.reset_focus,
                                            customized_role,
                                            move |this, window, cx| {
                                                if let Some(item) = this.draft.roles.get_mut(index) {
                                                    item.role = default_text.into();
                                                }
                                                if let Some(w) = this.role_widgets.get(index) {
                                                    Self::replace_input(
                                                        &w.role_input,
                                                        default_text,
                                                        window,
                                                        cx,
                                                    );
                                                }
                                                this.changed(cx);
                                            },
                                            cx,
                                        ))
                                    }),
                            )
                            .when(show_starters, |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(5.))
                                        .py(px(1.))
                                        .child(Self::label(
                                            colors,
                                            self.text("一键填入常用模板：", "Starter templates:"),
                                        ))
                                        .children(STARTER_ROLE_TEMPLATES.iter().enumerate().map(
                                            |(tpl_idx, tpl)| {
                                                Self::button(
                                                    ("dispatch-starter", index * 3 + tpl_idx),
                                                    div()
                                                        .px(px(7.))
                                                        .py(px(2.))
                                                        .rounded(px(5.))
                                                        .border_1()
                                                        .border_color(rgba(
                                                            colors.palette.line_strong,
                                                        ))
                                                        .bg(rgba(colors.control))
                                                        .text_size(px(11.))
                                                        .text_color(rgba(colors.palette.text))
                                                        .hover(move |s| {
                                                            s.border_color(rgba(
                                                                colors.palette.accent,
                                                            ))
                                                            .text_color(rgba(
                                                                colors.palette.accent,
                                                            ))
                                                        })
                                                        .child(self.text(
                                                            tpl.title_zh,
                                                            tpl.title_en,
                                                        )),
                                                    &widget.starter_focus[tpl_idx],
                                                    true,
                                                    move |this, window, cx| {
                                                        this.apply_starter(
                                                            index, tpl_idx, window, cx,
                                                        );
                                                    },
                                                    cx,
                                                )
                                            },
                                        )),
                                )
                            })
                            .child(
                                div()
                                    .h(px(90.))
                                    .min_w_0()
                                    .flex()
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(rgba(if role_len > ROLE_MAX_CHARS {
                                        colors.error
                                    } else {
                                        colors.palette.line_strong
                                    }))
                                    .bg(rgba(colors.control))
                                    .child(role_input),
                            )
                            .when(role_len > ROLE_MAX_CHARS, |el| {
                                el.child(
                                    Self::label(
                                        colors,
                                        format!(
                                            "{} {ROLE_MAX_CHARS}",
                                            self.text("职责文案字数上限", "Maximum characters"),
                                        ),
                                    )
                                    .text_color(rgba(colors.error)),
                                )
                            }),
                    ),
            )
    }

    fn footer(&self, compact: bool, colors: Colors, cx: &mut Context<Self>) -> Div {
        let validation = self.validation_error(cx);
        let notice = if let Some(error) = validation {
            Some((error, colors.error))
        } else {
            self.save_status.as_ref().map(|status| match status {
                Ok(()) => (
                    self.text(
                        "已保存，立即对新派活生效；进行中或续跑的旧任务仍沿用原配置",
                        "Saved. Applies to new dispatches immediately; ongoing or resumed tasks keep their original role.",
                    )
                    .to_owned(),
                    colors.success,
                ),
                Err(error) => (
                    format!("{} {error}", self.text("保存失败。", "Save failed.")),
                    colors.error,
                ),
            })
        };
        let path = self.store.path().display().to_string();
        let visible_path = if compact {
            self.store
                .path()
                .file_name()
                .map(|name| format!("…/{}", name.to_string_lossy()))
                .unwrap_or_else(|| path.clone())
        } else {
            path.clone()
        };
        let path = SharedString::from(path);
        let file_text = StyledText::new(format!(
            "{} {visible_path}",
            self.text("配置文件：", "Configuration:")
        ));
        #[cfg(debug_assertions)]
        let file_layout = file_text.layout().clone();
        let file = Self::label_style(colors).child(file_text);
        #[cfg(debug_assertions)]
        let file = observe_layout(file, move |probe, _| {
            probe.file_text = file_layout.text();
        });
        let file = file
            .id("dispatch-config-file")
            .min_w_0()
            .whitespace_nowrap()
            .overflow_hidden()
            .text_ellipsis()
            .tooltip(move |_, cx| cx.new(|_| CardTooltip(path.clone())).into());
        let scope = Self::label(
            colors,
            self.text(
                "（仅作用于码头内会话，不修改外部全局配置）",
                "(Applies to Matou-managed sessions only)",
            ),
        );
        div()
            .flex()
            .flex_none()
            .justify_between()
            .items_center()
            .gap(px(8.))
            .pt(px(8.))
            .border_t_1()
            .border_color(rgba(colors.palette.line))
            .when(compact, |el| el.flex_col().items_start().gap(px(4.)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .when(compact, |el| el.w_full())
                    .child(
                        div()
                            .flex()
                            .gap(px(5.))
                            .min_w_0()
                            .when(compact, |el| el.flex_col().gap(px(1.)))
                            .child(file)
                            .child(scope),
                    )
                    .children(notice.map(|(message, color)| {
                        Self::label(colors, message).text_color(rgba(color))
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .gap(px(8.))
                    .when(compact, |el| el.w_full().justify_end())
                    .child(Self::button(
                        "dispatch-restore",
                        self.action(
                            colors,
                            self.text("恢复本页默认", "Reset this tab"),
                            false,
                        ),
                        &self.restore_focus,
                        true,
                        Self::restore,
                        cx,
                    ))
                    .child(Self::button(
                        "dispatch-save",
                        self.action(colors, self.text("保存", "Save"), true),
                        &self.save_focus,
                        self.can_save(cx),
                        Self::save,
                        cx,
                    )),
            )
    }

    #[cfg(debug_assertions)]
    pub fn probe_agent_scroll(&self) -> (Bounds<Pixels>, Pixels) {
        (self.agent_scroll.bounds(), self.agent_scroll.offset().y)
    }

    #[cfg(debug_assertions)]
    pub fn probe_focus_model(&self, index: usize, window: &mut Window) {
        if let Some(widget) = self.role_widgets.get(index) {
            window.focus(&widget.model_focus);
        }
    }

    #[cfg(debug_assertions)]
    pub fn probe_focus_number(&self, index: usize, window: &mut Window, cx: &App) {
        window.focus(&self.numbers[index].read(cx).focus);
    }

    #[cfg(debug_assertions)]
    pub fn probe_number_focused(&self, index: usize, window: &Window, cx: &App) -> bool {
        self.numbers[index].read(cx).focus.is_focused(window)
    }

    #[cfg(debug_assertions)]
    pub fn probe_focus_save(&self, window: &mut Window) {
        window.focus(&self.save_focus);
    }
}

impl Render for DispatchRolesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let pane_width = self.pane_width.get();
        let narrow = viewport.width < px(760.) || (pane_width > px(0.) && pane_width < px(620.));
        let compact = if pane_width > px(0.) {
            pane_width < px(380.)
        } else {
            narrow
        };
        let width = self.pane_width.clone();
        let colors = Colors::new(&self.skin);
        // Previous-frame anchors are read by the menu. Each enabled trigger
        // publishes its new bounds in the current frame.
        let menu = self.render_menu(viewport, colors, cx);
        let backdrop =
            (menu.is_some() || self.guides.menu_open).then(|| self.backdrop(viewport, cx));
        let root = div();
        #[cfg(debug_assertions)]
        let root = observe_layout(root, |probe, children| {
            if let [panel, _, policy, _, footer, ..] = children {
                probe.panel = *panel;
                probe.policy = *policy;
                probe.footer = *footer;
            }
        });
        let root = root
            .id("dispatch-unified")
            .flex()
            .flex_col()
            .h_full()
            .min_h_0()
            .w_full()
            .gap(px(10.))
            .text_color(rgba(colors.palette.text))
            .capture_key_down(cx.listener(Self::menu_key))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        if width.replace(bounds.size.width) != bounds.size.width {
                            window.request_animation_frame();
                        }
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            );
        if let Page::Guide(topic) = self.page {
            return root.child(self.guide_view(topic, colors, cx));
        }
        let root = root.child(self.header(colors, compact, cx));
        if let Page::Document(kind) = self.page {
            return root
                .capture_key_down(cx.listener(Self::document_key))
                .child(self.document_view(kind, colors, compact, cx))
                .children(backdrop);
        }
        let duplicates = self.duplicate_names(cx);
        let role_count = self.draft.roles.len();
        root.child(self.policy(narrow, compact, viewport, colors, cx))
            .child(
                div()
                    .id("dispatch-agent-scroll")
                    .flex_1()
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .gap(px(10.))
                    .overflow_y_scroll()
                    .track_scroll(&self.agent_scroll)
                    .children((0..role_count).map(|index| {
                        self.role_card(index, &duplicates, narrow, compact, colors, cx)
                    })),
            )
            .child(self.footer(compact, colors, cx))
            .children(backdrop)
            .children(menu)
    }
}

#[cfg(test)]
mod tests {
    use super::{Colors, DispatchModelCatalog, InterfaceLocale};
    use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};

    #[test]
    fn last_dispatch_hint_follows_the_displayed_catalog() {
        let catalog: DispatchModelCatalog = serde_json::from_value(serde_json::json!({
            "refreshedAt": 1, "agy": [], "codex": [{
                "value": "best", "label": "best", "group": "", "efforts": ["medium"],
                "resolved_models": {"medium": "gpt-6.3-astra"}
            }]
        }))
        .unwrap();
        for actual in ["gpt-6.2-astra", "gpt-6.3-astra"] {
            let last = catalog.compare_foreman(
                "best",
                "medium",
                actual,
                None,
                std::path::Path::new("codex"),
                &[serde_json::json!({"slug": actual})],
            );
            let mut snapshot = serde_json::to_value(last).unwrap();
            snapshot["cliVersion"] = serde_json::json!("0.169.1");
            let last: super::ForemanModelResolution = serde_json::from_value(snapshot).unwrap();
            for locale in [InterfaceLocale::Chinese, InterfaceLocale::English] {
                let hint = last.notice(&catalog, locale);
                println!("{actual} {locale:?} {hint:?}");
                if actual == "gpt-6.2-astra" {
                    let text = hint.unwrap();
                    for part in [
                        "gpt-6.3-astra",
                        actual,
                        "best",
                        "medium",
                        "0.169.1",
                        "CODEX_BIN",
                    ] {
                        assert!(text.contains(part));
                    }
                } else {
                    assert!(hint.is_none());
                }
                assert!(
                    last.notice(&DispatchModelCatalog::default(), locale)
                        .is_none()
                );
            }
        }
    }

    #[test]
    fn dark_dispatch_surfaces_are_opaque_and_themed() {
        let light = Colors::new(&resolve_builtin_skin(AppTheme::Light, 0));
        let dark = Colors::new(&resolve_builtin_skin(AppTheme::Dark, 0));
        assert_eq!(light.card, 0xffffffff);
        assert_eq!(light.popup, 0xffffffff);
        for surface in [dark.card, dark.control, dark.popup] {
            assert_eq!(surface & 0xff, 0xff);
            assert_ne!(surface, 0xffffffff);
        }
    }
}
