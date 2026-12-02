//! Appearance settings and the local skin package workflows.
use std::{
    cell::RefCell,
    collections::HashMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui::{prelude::*, *};
use matou_native_core::{
    sessions::InterfaceLocale,
    skin_pack::{
        InstallConflictPolicy, InstalledSkinEntry, MAX_COMPRESSED_BYTES, SKIN_EXTENSION,
        SKIN_SPEC_FILE, SkinAuditReport, SkinPackErrorKind, ThemeConfig, ValidatedSkinPack,
        auto_brighten_skin_pack, build_agent_skin_prompt, delete_skin_pack, install_skin_pack,
        is_valid_skin_id, load_installed_skin, parse_and_validate_skin_pack, read_theme_config,
        rename_skin_pack, skin_repair_prompt, skin_spec_sync_error, skins_directory,
        sync_skin_spec_doc,
    },
};

use super::{FocusRingStyle, SettingsShell, SettingsShellEvent, icon, wire_button_with_ring};
use crate::{
    rename_input::{RenameInput, RenameInputEvent},
    workspace::CardTooltip,
};
use matou_native_desktop::{
    skin_decorations::{
        ResolvedDecorationLayer, paint_card_header_fill, paint_skin_fill,
        render_card_header_layers, render_decoration_layers, render_rounded_decoration_layers,
        render_topbar_trailing_decal,
    },
    skin_engine::{ResolvedSkin, SkinFill, resolve_custom_skin},
    skin_poster::{PosterLayout, render_skin_poster_png, render_skin_poster_preview},
    theme_tokens::ThemePreference,
};

pub(crate) fn delete_installed_skin(root: &Path, id: &str) -> io::Result<ThemeConfig> {
    delete_skin_pack(root, id)?;
    read_theme_config(root)
}

fn export_bytes(
    root: &Path,
    id: &str,
    source: Option<&ResolvedSkin>,
    locale: InterfaceLocale,
) -> Result<Arc<Vec<u8>>, String> {
    if let Some(source) = source.filter(|skin| skin.id.as_deref() == Some(id))
        && let Some(bytes) = &source.raw_validated_zip
    {
        return Ok(Arc::clone(bytes));
    }
    load_installed_skin(root, id)
        .map(|pack| Arc::new(pack.raw_zip_bytes))
        .map_err(|error| error.diagnostic(locale))
}

struct ImportPreview {
    pack: Arc<ValidatedSkinPack>,
    thumbnail: SkinThumbnail,
    has_conflict: bool,
    conflict: InstallConflictPolicy,
}

impl ImportPreview {
    fn from_pack(pack: ValidatedSkinPack, has_conflict: bool, scale: f32) -> Result<Self, String> {
        let skin =
            resolve_custom_skin(pack.clone(), 0, scale).map_err(|error| error.to_string())?;
        Ok(Self {
            pack: Arc::new(pack),
            thumbnail: SkinThumbnail::from_skin(&skin),
            has_conflict,
            conflict: InstallConflictPolicy::Reject,
        })
    }

    fn brightened(&self, scale: f32, locale: InterfaceLocale) -> Result<Self, String> {
        let pack = auto_brighten_skin_pack(&self.pack).map_err(|error| error.diagnostic(locale))?;
        let mut preview = Self::from_pack(pack, self.has_conflict, scale)?;
        preview.conflict = self.conflict;
        Ok(preview)
    }
}

fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .is_some_and(|actual| actual.eq_ignore_ascii_case(extension))
}

fn import_preview(
    root: &Path,
    path: &Path,
    scale: f32,
    locale: InterfaceLocale,
) -> Result<ImportPreview, String> {
    if !has_extension(path, SKIN_EXTENSION) {
        return Err(locale
            .text("请选择 .matouskin 文件。", "Select a .matouskin file.")
            .into());
    }
    let metadata = fs::metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.len() > MAX_COMPRESSED_BYTES as u64 {
        return Err(locale
            .text(
                "请选择不超过 15 MB 的 .matouskin 文件。",
                "Select a .matouskin file no larger than 15 MB.",
            )
            .into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| {
            file.take(MAX_COMPRESSED_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|error| error.to_string())?;
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    let hint = stem.to_ascii_lowercase();
    let mut pack = parse_and_validate_skin_pack(
        if is_valid_skin_id(&hint) {
            &hint
        } else {
            "imported-skin"
        },
        &bytes,
    )
    .map_err(|error| error.diagnostic(locale))?;
    if let Some(id) = pack.manifest.id.as_ref().filter(|id| is_valid_skin_id(id)) {
        pack.id.clone_from(id);
    }
    let filename = format!("{}.{SKIN_EXTENSION}", pack.id);
    let has_conflict = match fs::read_dir(skins_directory(root)) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .any(|entry| entry.file_name().eq_ignore_ascii_case(&filename)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.to_string()),
    };
    ImportPreview::from_pack(pack, has_conflict, scale)
}

#[derive(Clone)]
struct SkinThumbnail {
    sidebar: SkinFill,
    canvas: SkinFill,
    rail: SkinFill,
    sidebar_text: u32,
    topbar: u32,
    topbar_fill: SkinFill,
    topbar_layers: Vec<ResolvedDecorationLayer>,
    topbar_text: u32,
    card: SkinFill,
    card_layers: Vec<ResolvedDecorationLayer>,
    card_text: u32,
    card_border: u32,
    terminal_bg: SkinFill,
    terminal_layers: Vec<ResolvedDecorationLayer>,
    terminal_text: u32,
    terminal_accent: u32,
}

impl SkinThumbnail {
    fn from_skin(skin: &ResolvedSkin) -> Self {
        let colors = &skin.palette;
        Self {
            sidebar: skin.fills.sidebar_bg.clone(),
            canvas: skin.fills.canvas_bg.clone(),
            rail: skin.fills.sidebar_active_rail.clone(),
            sidebar_text: colors.sidebar.heading,
            topbar: colors.chrome.background,
            topbar_fill: skin.fills.topbar_bg.clone(),
            topbar_layers: skin.decorations.topbar_bg.clone(),
            topbar_text: colors.chrome.text,
            card: skin.fills.card_header_bg.clone(),
            card_layers: skin.decorations.card_header.clone(),
            card_text: skin.card_states.title_text,
            card_border: skin.card_states.border_normal,
            terminal_bg: skin.fills.terminal_bg.clone(),
            terminal_layers: skin.decorations.terminal_bg.clone(),
            terminal_text: colors.terminal.foreground,
            terminal_accent: colors.terminal.ansi[2],
        }
    }

    fn from_entry(entry: &InstalledSkinEntry) -> Option<Self> {
        if entry.error.is_some() {
            return None;
        }
        let mut manifest = entry.manifest.clone()?;
        // Library thumbnails use the validated manifest's structural colors.
        // Full-size share renders load the original package and its artwork.
        manifest.decorations = Default::default();
        manifest.extensions.layers = Default::default();
        let skin = resolve_custom_skin(
            ValidatedSkinPack {
                id: entry.id.clone(),
                manifest,
                assets: HashMap::new(),
                raw_zip_bytes: Vec::new(),
                audit: entry.audit.clone()?,
            },
            0,
            1.,
        )
        .ok()?;
        Some(Self::from_skin(&skin))
    }

    fn render(&self, height: f32, locale: InterfaceLocale) -> Div {
        div()
            .w_full()
            .h(px(height))
            .flex_none()
            .flex()
            .overflow_hidden()
            .rounded(px(8.))
            .border_1()
            .border_color(rgba(self.card_border))
            .text_size(px(10.))
            .line_height(px(15.))
            .child(
                div()
                    .relative()
                    .w(relative(0.29))
                    .flex_none()
                    .bg(rgba(self.topbar))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .child(paint_skin_fill(&self.sidebar, 0.)),
                    )
                    .child(
                        div()
                            .relative()
                            .p(px(7.))
                            .text_color(rgba(self.sidebar_text))
                            .child(
                                div()
                                    .relative()
                                    .pl(px(5.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(
                                        div()
                                            .absolute()
                                            .left_0()
                                            .top_0()
                                            .bottom_0()
                                            .w(px(2.))
                                            .child(paint_skin_fill(&self.rail, 1.)),
                                    )
                                    .child("matou"),
                            )
                            .child(
                                div()
                                    .mt(px(4.))
                                    .truncate()
                                    .opacity(0.80)
                                    .child("orbit-engine"),
                            )
                            .when(height >= 100., |side| {
                                side.child(
                                    div()
                                        .truncate()
                                        .opacity(0.65)
                                        .child(locale.text("渲染管线", "Render pipeline")),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .relative()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .child(paint_skin_fill(&self.canvas, 0.)),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .px(px(7.))
                            .py(px(3.))
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .child(paint_skin_fill(&self.topbar_fill, 0.)),
                            )
                            .child(render_decoration_layers(&self.topbar_layers, true))
                            .text_color(rgba(self.topbar_text))
                            .child(locale.text("工作台", "Workspace")),
                    )
                    .child(
                        div()
                            .relative()
                            .m(px(6.))
                            .min_w_0()
                            .min_h_0()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .rounded(px(5.))
                            .overflow_hidden()
                            .border_1()
                            .border_color(rgba(self.card_border))
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .child(paint_skin_fill(&self.terminal_bg, 5.)),
                            )
                            .child(render_rounded_decoration_layers(&self.terminal_layers, 5.))
                            .child(
                                div()
                                    .relative()
                                    .px(px(6.))
                                    .child(
                                        div()
                                            .absolute()
                                            .inset_0()
                                            .child(paint_card_header_fill(&self.card, 5.)),
                                    )
                                    .child(render_card_header_layers(&self.card_layers, 5.))
                                    .text_color(rgba(self.card_text))
                                    .child("Claude Code"),
                            )
                            .child(
                                div()
                                    .px(px(6.))
                                    .pt(px(3.))
                                    .text_color(rgb(self.terminal_text))
                                    .child("$ cargo test"),
                            )
                            .when(height >= 88., |card| {
                                card.child(
                                    div()
                                        .px(px(6.))
                                        .truncate()
                                        .text_color(rgb(self.terminal_accent))
                                        .child(
                                            locale.text("✓ 渲染测试通过", "✓ Render tests passed"),
                                        ),
                                )
                            }),
                    ),
            )
    }
}

enum SkinModal {
    Prompt,
    Import {
        path: PathBuf,
        preview: Option<Arc<ImportPreview>>,
    },
    Delete {
        id: String,
    },
    Share {
        id: String,
        layout: PosterLayout,
        source: Option<Arc<ResolvedSkin>>,
        image: Option<Arc<RenderImage>>,
        rendering: bool,
    },
}

#[derive(Clone, Copy)]
enum FileAction {
    Package,
    CopyPoster,
    SavePoster,
}

fn export_suggested_filename(id: &str, action: FileAction, layout: PosterLayout) -> String {
    match (action, layout) {
        (FileAction::Package, _) => format!("{id}.{SKIN_EXTENSION}"),
        (FileAction::SavePoster | FileAction::CopyPoster, PosterLayout::Landscape16x9) => {
            format!("{id}-poster-16x9.png")
        }
        (FileAction::SavePoster | FileAction::CopyPoster, PosterLayout::Portrait3x4) => {
            format!("{id}-poster-3x4.png")
        }
    }
}

enum FileResult {
    Cancelled,
    Saved,
    Copy(Image),
}

#[derive(Clone, Copy)]
enum ButtonTone {
    Neutral,
    Primary,
    Selected,
    PosterLayoutSelected,
    Danger,
}

struct SkinNameEdit {
    id: String,
    input: Entity<RenameInput>,
    pencil_focus: FocusHandle,
    error: Option<String>,
    _subscription: Subscription,
}

pub(crate) struct SkinSettings {
    pub(crate) root: Option<PathBuf>,
    config: ThemeConfig,
    library: Vec<(InstalledSkinEntry, Option<SkinThumbnail>)>,
    reload_error: Option<String>,
    modal: Option<SkinModal>,
    busy: bool,
    notice: Option<(String, bool)>,
    modal_focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    button_focus: RefCell<HashMap<ElementId, FocusHandle>>,
    modal_buttons: RefCell<Vec<FocusHandle>>,
    name_edit: Option<SkinNameEdit>,
    rename_pending: bool,
}

impl SkinSettings {
    pub(crate) fn new(cx: &App) -> Self {
        Self {
            root: None,
            config: ThemeConfig::default(),
            library: Vec::new(),
            reload_error: None,
            modal: None,
            busy: false,
            notice: None,
            modal_focus: cx.focus_handle(),
            return_focus: None,
            button_focus: RefCell::new(HashMap::new()),
            modal_buttons: RefCell::new(Vec::new()),
            name_edit: None,
            rename_pending: false,
        }
    }

    pub(crate) fn sync(
        &mut self,
        config: &ThemeConfig,
        entries: Option<&[InstalledSkinEntry]>,
        reload_error: Option<String>,
    ) {
        self.config.clone_from(config);
        self.reload_error = reload_error;
        if let Some(entries) = entries
            && !entries
                .iter()
                .eq(self.library.iter().map(|(entry, _)| entry))
        {
            self.library = entries
                .iter()
                .map(|entry| (entry.clone(), SkinThumbnail::from_entry(entry)))
                .collect();
        }
    }

    pub(crate) fn modal_open(&self) -> bool {
        self.modal.is_some()
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.busy
    }

    pub(crate) fn clear_name_edit(&mut self) {
        self.name_edit = None;
    }

    pub(crate) fn cancel_name_edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<SettingsShell>,
    ) -> bool {
        let Some(edit) = self.name_edit.take() else {
            return false;
        };
        window.focus(&edit.pencil_focus);
        cx.notify();
        true
    }

    fn edit_name(
        &mut self,
        id: &str,
        pencil_focus: FocusHandle,
        skin: &ResolvedSkin,
        locale: InterfaceLocale,
        window: &mut Window,
        cx: &mut Context<SettingsShell>,
    ) {
        if self.rename_pending || self.busy || self.modal_open() {
            return;
        }
        let Some(manifest) = self.library.iter().find_map(|(entry, _)| {
            (entry.id == id)
                .then_some(entry.manifest.as_ref())
                .flatten()
        }) else {
            return;
        };
        let input = cx.new(|cx| {
            let mut input = RenameInput::new(manifest.name.clone(), cx);
            input.search_style = true;
            input.placeholder = locale.text("皮肤名称", "Skin name").into();
            let colors = skin.popover_input();
            input.text_color = Some(rgba(colors.text));
            input.placeholder_color = Some(rgba(colors.placeholder));
            input.set_popover_skin(skin);
            input
        });
        let subscription =
            cx.subscribe_in(&input, window, |shell, _, event, window, cx| match event {
                RenameInputEvent::Changed => {
                    if let Some(edit) = &mut shell.appearance.name_edit {
                        edit.error = None;
                        cx.notify();
                    }
                }
                RenameInputEvent::Confirm => shell.save_skin_name(window, cx),
                RenameInputEvent::Cancel => {
                    shell.appearance.cancel_name_edit(window, cx);
                }
            });
        let focus = input.read(cx).focus.clone();
        window.focus(&focus);
        self.name_edit = Some(SkinNameEdit {
            id: id.into(),
            input,
            pencil_focus,
            error: None,
            _subscription: subscription,
        });
        cx.notify();
        // Dispatch after the editor is mounted so the field receives its usual
        // Select All shortcut and uses the same selection semantics as typing.
        window.defer(cx, move |window, cx| {
            if focus.is_focused(window) {
                let shortcut = if cfg!(target_os = "macos") {
                    "cmd-a"
                } else {
                    "ctrl-a"
                };
                window.dispatch_keystroke(Keystroke::parse(shortcut).unwrap(), cx);
            }
        });
    }

    pub(super) fn save_name(
        &mut self,
        locale: InterfaceLocale,
        window: &mut Window,
        cx: &mut Context<SettingsShell>,
    ) {
        if self.rename_pending || self.busy || self.modal_open() {
            return;
        }
        let (Some(root), Some(edit)) = (self.root.clone(), self.name_edit.as_mut()) else {
            return;
        };
        let input = edit.input.read(cx);
        if input.composing() {
            return;
        }
        let name = input.text.clone();
        let id = edit.id.clone();
        let editing = edit.input.downgrade();
        edit.error = None;
        self.rename_pending = true;
        let job = cx
            .background_executor()
            .spawn(async move { rename_skin_pack(&root, &id, &name) });
        cx.notify();
        cx.spawn_in(window, async move |shell, cx| {
            let result = job.await;
            let _ = cx.update(|window, cx| {
                shell.update(cx, |shell, cx| {
                    let state = &mut shell.appearance;
                    state.rename_pending = false;
                    let same_edit = state
                        .name_edit
                        .as_ref()
                        .is_some_and(|edit| editing.upgrade().as_ref() == Some(&edit.input));
                    match result {
                        Ok(renamed) => {
                            if let Some((entry, _)) = state
                                .library
                                .iter_mut()
                                .find(|(entry, _)| entry.id == renamed.id)
                            {
                                *entry = renamed.clone();
                            }
                            if same_edit {
                                state.cancel_name_edit(window, cx);
                            }
                            cx.emit(SettingsShellEvent::SkinRenamed(Box::new(renamed)));
                        }
                        Err(error) if same_edit => {
                            if let Some(edit) = &mut state.name_edit {
                                edit.error = Some(error.diagnostic(locale));
                                window.focus(&edit.input.read(cx).focus);
                            }
                        }
                        Err(_) => {}
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }

    pub(crate) fn report(
        &mut self,
        text: impl Into<String>,
        error: bool,
        cx: &mut Context<SettingsShell>,
    ) {
        self.notice = Some((text.into(), error));
        cx.notify();
    }

    pub(crate) fn close_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<SettingsShell>,
    ) -> bool {
        if self.modal.is_none() {
            return false;
        }
        if !self.busy {
            self.modal = None;
            self.notice = None;
            if let Some(focus) = self.return_focus.take() {
                window.focus(&focus);
            }
            cx.notify();
        }
        true
    }

    fn open_modal(
        &mut self,
        modal: SkinModal,
        window: &mut Window,
        cx: &mut Context<SettingsShell>,
    ) {
        if self
            .name_edit
            .as_ref()
            .is_some_and(|edit| edit.input.read(cx).focus.is_focused(window))
        {
            self.cancel_name_edit(window, cx);
        } else {
            self.clear_name_edit();
        }
        self.return_focus = window.focused(cx);
        self.modal_focus = cx.focus_handle();
        self.notice = None;
        self.modal = Some(modal);
        window.focus(&self.modal_focus);
        cx.notify();
    }

    fn choose_import(
        &mut self,
        window: &Window,
        locale: InterfaceLocale,
        cx: &mut Context<SettingsShell>,
    ) {
        if self.root.is_none() || self.busy {
            return;
        }
        self.busy = true;
        self.notice = None;
        let picked = choose_skin_file(window, cx);
        cx.notify();
        cx.spawn_in(window, async move |shell, cx| {
            let picked = picked.await;
            let _ = cx.update(|window, cx| {
                shell.update(cx, |shell, cx| {
                    shell.appearance.busy = false;
                    match picked {
                        Ok(Some(path)) => {
                            shell.appearance.open_import(path, shell.locale, window, cx)
                        }
                        Ok(None) => cx.notify(),
                        Err(error) => shell.appearance.report(
                            format!(
                                "{} {error}",
                                locale.text(
                                    "无法打开文件选择器。",
                                    "Could not open the file picker."
                                )
                            ),
                            true,
                            cx,
                        ),
                    }
                })
            });
        })
        .detach();
    }

    fn open_import(
        &mut self,
        path: PathBuf,
        locale: InterfaceLocale,
        window: &mut Window,
        cx: &mut Context<SettingsShell>,
    ) {
        let Some(root) = self.root.clone() else {
            return;
        };
        if self.busy || self.modal_open() {
            return;
        }
        self.open_modal(
            SkinModal::Import {
                path: path.clone(),
                preview: None,
            },
            window,
            cx,
        );
        self.busy = true;
        let scale = window.scale_factor();
        let job = cx.background_executor().spawn(async move {
            import_preview(&root, &path, scale, locale)
                .map_err(|error| format!("{}\n{error}", path.display()))
        });
        cx.spawn(async move |shell, cx| {
            let result = job.await;
            let _ = shell.update(cx, |shell, cx| {
                shell.appearance.finish_import_preview(result, cx);
            });
        })
        .detach();
    }

    fn finish_import_preview(
        &mut self,
        result: Result<ImportPreview, String>,
        cx: &mut Context<SettingsShell>,
    ) {
        self.busy = false;
        match result {
            Ok(result) => {
                if let Some(SkinModal::Import { preview, .. }) = &mut self.modal {
                    *preview = Some(Arc::new(result));
                }
                self.notice = None;
            }
            Err(error) => self.report(error, true, cx),
        }
        cx.notify();
    }

    fn brighten(
        &mut self,
        locale: InterfaceLocale,
        window: &Window,
        cx: &mut Context<SettingsShell>,
    ) {
        let Some(SkinModal::Import {
            preview: Some(preview),
            ..
        }) = &self.modal
        else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.notice = None;
        let preview = Arc::clone(preview);
        let scale = window.scale_factor();
        let job = cx
            .background_executor()
            .spawn(async move { preview.brightened(scale, locale) });
        cx.notify();
        cx.spawn(async move |shell, cx| {
            let result = job.await;
            let _ = shell.update(cx, |shell, cx| {
                shell.appearance.finish_import_preview(result, cx);
            });
        })
        .detach();
    }

    fn install(
        &mut self,
        apply: bool,
        locale: InterfaceLocale,
        window: &Window,
        cx: &mut Context<SettingsShell>,
    ) {
        let Some(SkinModal::Import {
            preview: Some(preview),
            ..
        }) = &self.modal
        else {
            return;
        };
        let Some(root) = self.root.clone() else {
            return;
        };
        if self.busy || (preview.has_conflict && preview.conflict == InstallConflictPolicy::Reject)
        {
            return;
        }
        let preview = Arc::clone(preview);
        self.busy = true;
        self.notice = None;
        let job = cx.background_executor().spawn(async move {
            install_skin_pack(
                &root,
                &preview.pack.id,
                &preview.pack.raw_zip_bytes,
                preview.conflict,
            )
        });
        cx.notify();
        cx.spawn_in(window, async move |shell, cx| {
            let result = job.await;
            let _ = cx.update(|window, cx| {
                shell.update(cx, |shell, cx| {
                    let state = &mut shell.appearance;
                    state.busy = false;
                    match result {
                        Ok(id) => {
                            state.close_modal(window, cx);
                            state.report(
                                locale.text("皮肤已加入皮肤库。", "Skin added to your library."),
                                false,
                                cx,
                            );
                            cx.emit(SettingsShellEvent::SkinLibraryChanged(apply.then_some(id)));
                        }
                        Err(error) => {
                            if error.kind == SkinPackErrorKind::Conflict
                                && let Some(SkinModal::Import {
                                    preview: Some(preview),
                                    ..
                                }) = &mut state.modal
                                && let Some(preview) = Arc::get_mut(preview)
                            {
                                preview.has_conflict = true;
                                preview.conflict = InstallConflictPolicy::Reject;
                            }
                            state.report(error.diagnostic(locale), true, cx);
                        }
                    }
                })
            });
        })
        .detach();
    }

    pub(crate) fn finish_delete(
        &mut self,
        result: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<SettingsShell>,
    ) {
        match result {
            Ok(()) => {
                self.close_modal(window, cx);
            }
            Err(error) => self.report(error, true, cx),
        }
    }

    fn open_share(
        &mut self,
        id: String,
        active: Arc<ResolvedSkin>,
        locale: InterfaceLocale,
        window: &mut Window,
        cx: &mut Context<SettingsShell>,
    ) {
        // A rename reaches the library as soon as the file is published. If
        // the workspace is still reloading, load the renamed pack for sharing.
        let current_name = self.reload_error.is_some()
            || self
                .installed_name(&id)
                .is_none_or(|name| name == active.display_name);
        let source = (active.id.as_deref() == Some(&id) && current_name).then_some(active);
        self.open_modal(
            SkinModal::Share {
                id,
                layout: PosterLayout::Landscape16x9,
                source,
                image: None,
                rendering: false,
            },
            window,
            cx,
        );
        self.preview_poster(PosterLayout::Landscape16x9, locale, window, cx);
    }

    fn preview_poster(
        &mut self,
        selected: PosterLayout,
        locale: InterfaceLocale,
        window: &Window,
        cx: &mut Context<SettingsShell>,
    ) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let Some(SkinModal::Share {
            id,
            layout,
            source,
            image,
            rendering,
        }) = &mut self.modal
        else {
            return;
        };
        if self.busy || *rendering || (*layout == selected && image.is_some()) {
            return;
        }
        let was_loaded = source.is_some();
        let source = source.clone();
        let id = id.clone();
        let scale = window.scale_factor();
        *layout = selected;
        *image = None;
        *rendering = true;
        self.notice = None;
        let identity = self.modal_focus.clone();
        // A separate handle identifies each modal opening, even for the same skin.
        let job = cx.background_executor().spawn(async move {
            let skin = match source {
                Some(skin) => Ok(skin),
                None => load_installed_skin(&root, &id)
                    .map_err(|error| error.diagnostic(locale))
                    .and_then(|pack| {
                        resolve_custom_skin(pack, 0, scale).map_err(|error| error.to_string())
                    }),
            };
            match skin {
                Ok(skin) => {
                    let preview = render_skin_poster_preview(&skin, selected)
                        .map_err(|error| error.to_string());
                    (Some(skin), preview)
                }
                Err(error) => (None, Err(error)),
            }
        });
        cx.notify();
        cx.spawn(async move |shell, cx| {
            let (loaded, result) = job.await;
            let _ = shell.update(cx, |shell, cx| {
                let state = &mut shell.appearance;
                if state.modal_focus != identity {
                    return;
                }
                let Some(SkinModal::Share {
                    layout,
                    source,
                    image,
                    rendering,
                    ..
                }) = &mut state.modal
                else {
                    return;
                };
                if *layout != selected {
                    return;
                }
                *rendering = false;
                if !was_loaded {
                    *source = loaded;
                }
                match result {
                    Ok(preview) => *image = Some(preview),
                    Err(error) => state.report(
                        format!("{} {error}", locale.text(
                        "无法生成海报预览。", "Could not render the poster preview.",
                    )),
                        true,
                        cx,
                    ),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn share_file(
        &mut self,
        action: FileAction,
        locale: InterfaceLocale,
        cx: &mut Context<SettingsShell>,
    ) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let Some(SkinModal::Share {
            id, layout, source, ..
        }) = &self.modal
        else {
            return;
        };
        if self.busy {
            return;
        }
        let id = id.clone();
        let layout = *layout;
        let source = source.clone();
        let extension = match action {
            FileAction::Package => SKIN_EXTENSION,
            _ => "png",
        };
        let save_to = (!matches!(action, FileAction::CopyPoster)).then(|| {
            let filename = export_suggested_filename(&id, action, layout);
            cx.prompt_for_new_path(Path::new(""), Some(&filename))
        });
        self.busy = true;
        self.notice = None;
        cx.notify();
        cx.spawn(async move |shell, cx| {
            let result = async {
                let path = match save_to {
                    Some(response) => {
                        let path = response
                            .await
                            .map_err(|error| error.to_string())?
                            .map_err(|error| error.to_string())?;
                        let Some(path) = path else {
                            return Ok(FileResult::Cancelled);
                        };
                        if !has_extension(&path, extension) {
                            return Err(format!(
                                "{} .{extension}",
                                locale.text("请使用文件扩展名", "Use the file extension",)
                            ));
                        }
                        Some(path)
                    }
                    None => None,
                };
                cx.background_executor()
                    .spawn(async move {
                        let bytes = match action {
                            FileAction::Package => {
                                export_bytes(&root, &id, source.as_deref(), locale)?
                            }
                            _ => Arc::new(
                                render_skin_poster_png(
                                    source.as_deref().ok_or_else(|| {
                                        locale
                                            .text(
                                                "未能载入用于海报的皮肤。",
                                                "The skin for this poster could not be loaded.",
                                            )
                                            .to_owned()
                                    })?,
                                    layout,
                                )
                                .map_err(|error| error.to_string())?,
                            ),
                        };
                        if let Some(path) = path {
                            fs::write(&path, &*bytes)
                                .map_err(|error| format!("{}: {error}", path.display()))?;
                            Ok(FileResult::Saved)
                        } else {
                            let bytes = Arc::unwrap_or_clone(bytes);
                            Ok(FileResult::Copy(Image::from_bytes(ImageFormat::Png, bytes)))
                        }
                    })
                    .await
            }
            .await;
            let _ = shell.update(cx, |shell, cx| {
                let state = &mut shell.appearance;
                state.busy = false;
                match result {
                    Ok(FileResult::Copy(image)) => {
                        let copied = write_poster_to_clipboard(&image, cx);
                        state.report(
                            if copied {
                                locale.text("海报已复制。", "Poster copied.")
                            } else {
                                locale.text(
                                    "无法写入剪贴板，请重试或保存 PNG。",
                                    "Could not write to the clipboard. Try again or save a PNG.",
                                )
                            },
                            !copied,
                            cx,
                        );
                    }
                    Ok(FileResult::Saved) => {
                        state.report(locale.text("文件已保存。", "File saved."), false, cx)
                    }
                    Ok(FileResult::Cancelled) => cx.notify(),
                    Err(error) => state.report(
                        format!(
                            "{} {error}",
                            locale.text("无法导出文件。", "Could not export the file.",)
                        ),
                        true,
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    fn open_folder(&mut self, locale: InterfaceLocale, cx: &mut Context<SettingsShell>) {
        let Some(root) = self.root.as_deref() else {
            return;
        };
        let path = skins_directory(root);
        let job = cx.background_executor().spawn(async move {
            open_directory(&path).map_err(|error| format!("{}: {error}", path.display()))
        });
        cx.spawn(async move |shell, cx| {
            if let Err(error) = job.await {
                let _ = shell.update(cx, |shell, cx| {
                    shell.appearance.report(
                        format!(
                            "{} {error}",
                            locale.text("无法打开皮肤目录。", "Could not open the skins folder.",)
                        ),
                        true,
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    fn copy(&mut self, text: String, locale: InterfaceLocale, cx: &mut Context<SettingsShell>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        let copied = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .as_ref()
            == Some(&text);
        self.report(
            if copied {
                locale.text("已复制。", "Copied.")
            } else {
                locale.text(
                    "无法写入剪贴板，请重试。",
                    "Could not write to the clipboard. Try again.",
                )
            },
            !copied,
            cx,
        );
    }

    fn copy_prompt(&mut self, locale: InterfaceLocale, cx: &mut Context<SettingsShell>) {
        if self.ensure_skin_spec(locale, cx)
            && let Some(root) = self.root.as_deref()
        {
            self.copy(build_agent_skin_prompt(root, locale), locale, cx);
        }
    }

    fn ensure_skin_spec(
        &mut self,
        locale: InterfaceLocale,
        cx: &mut Context<SettingsShell>,
    ) -> bool {
        let Some(root) = self.root.as_deref() else {
            return false;
        };
        match sync_skin_spec_doc(root) {
            Ok(_) => true,
            Err(error) => {
                self.report(skin_spec_sync_error(&error, locale), true, cx);
                false
            }
        }
    }
}

pub(crate) fn primary_surface(skin: &ResolvedSkin, radius: f32) -> Div {
    action_surface(
        &skin.fills.settings_primary,
        &skin.fills.settings_primary_hover,
        radius,
    )
}

pub(crate) fn action_surface(fill: &SkinFill, hover: &SkinFill, radius: f32) -> Div {
    div()
        .absolute()
        .inset_0()
        .child(paint_skin_fill(fill, radius))
        .child(
            div()
                .absolute()
                .inset_0()
                .opacity(0.)
                .group_hover("settings-primary", |style| style.opacity(1.))
                .child(paint_skin_fill(hover, radius)),
        )
}

pub(crate) fn action_shadow(color: u32) -> BoxShadow {
    BoxShadow {
        color: rgba(color).into(),
        offset: point(px(0.), px(3.)),
        blur_radius: px(9.),
        spread_radius: px(0.),
    }
}

impl SkinSettings {
    #[cfg(debug_assertions)]
    #[allow(dead_code)]
    pub(crate) fn probe_focus_button(&self, id: &str, window: &mut Window) {
        window.focus(&self.button_focus.borrow()[&ElementId::from(SharedString::from(id.to_owned()))]);
    }

    fn button(
        &self,
        skin: &ResolvedSkin,
        id: impl Into<ElementId>,
        label: &'static str,
        tone: ButtonTone,
        enabled: bool,
        cx: &mut Context<SettingsShell>,
        action: impl Fn(&mut SettingsShell, &mut Window, &mut Context<SettingsShell>) + 'static,
    ) -> Stateful<Div> {
        let id = id.into();
        let styles = skin.settings_ext;
        let border = styles.secondary_btn_border;
        let hover = styles.secondary_btn_hover_bg;
        let base = div()
            .id(id.clone())
            .relative()
            .flex_none()
            .flex()
            .items_center()
            .min_h(px(30.))
            .px(px(9.))
            .rounded(px(7.))
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgba(styles.secondary_btn_text));
        let base = match tone {
            ButtonTone::Primary => base
                .group("settings-primary")
                .text_color(rgba(styles.primary_text))
                .shadow(vec![action_shadow(skin.settings_ext.primary_shadow)])
                .child(primary_surface(skin, 7.)),
            ButtonTone::Neutral => base
                .border_1()
                .border_color(rgba(border))
                .bg(rgba(styles.secondary_btn_bg))
                .hover(move |style| style.bg(rgba(hover))),
            ButtonTone::Selected => base
                .border_1()
                .border_color(rgba(border))
                .bg(rgba(styles.nav_active_bg))
                .text_color(rgba(styles.nav_active_text)),
            ButtonTone::PosterLayoutSelected => base
                .border_1()
                .border_color(rgba(skin.popover_primary_bg()))
                .bg(rgba(skin.popover_primary_bg()))
                .text_color(rgba(skin.popover_primary_text())),
            ButtonTone::Danger => base
                .border_1()
                .border_color(rgba(border))
                .bg(rgba(styles.secondary_btn_bg))
                .text_color(rgba(skin.popover.danger_text))
                .hover(move |style| style.bg(rgba(hover))),
        };
        let base = base.child(div().relative().child(label));
        if !enabled {
            return base.opacity(0.55);
        }
        let focus = self
            .button_focus
            .borrow_mut()
            .entry(id)
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        if self.modal_open() {
            self.modal_buttons.borrow_mut().push(focus.clone());
        }
        wire_button_with_ring(
            base,
            &focus,
            7.,
            true,
            FocusRingStyle::Themed(skin.palette.workspace.accent_line),
            action,
            cx,
        )
    }

    pub(crate) fn header_actions(
        &self,
        skin: &ResolvedSkin,
        locale: InterfaceLocale,
        cx: &mut Context<SettingsShell>,
    ) -> Div {
        let available = self.root.is_some() && !self.busy && !self.modal_open();
        let text = skin.settings_ext.primary_text;
        let mut separator = rgba(text);
        separator.a *= 0.30;
        let split = div()
            .relative()
            .flex()
            .items_center()
            .group("settings-primary")
            .rounded(px(7.))
            .shadow(vec![action_shadow(skin.settings_ext.primary_shadow)])
            .child(primary_surface(skin, 7.))
            .child(self.split_button(
                skin,
                "skin-copy-prompt",
                locale.text("复制 AI 制作提示词", "Copy AI skin prompt"),
                available,
                cx,
                |shell, _, cx| shell.appearance.copy_prompt(shell.locale, cx),
            ))
            .child(div().relative().w(px(1.)).h(px(18.)).bg(separator))
            .child(self.split_button(
                skin,
                "skin-preview-prompt",
                locale.text("查看 ▾", "View ▾"),
                available,
                cx,
                |shell, window, cx| {
                    if shell.appearance.ensure_skin_spec(shell.locale, cx) {
                        shell.appearance.open_modal(SkinModal::Prompt, window, cx);
                    }
                },
            ));
        div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(8.))
            .child(self.button(
                skin,
                "skin-import",
                locale.text("导入皮肤", "Import skin"),
                ButtonTone::Neutral,
                available,
                cx,
                |shell, window, cx| shell.appearance.choose_import(window, shell.locale, cx),
            ))
            .child(split)
    }

    fn split_button(
        &self,
        skin: &ResolvedSkin,
        id: &'static str,
        label: &'static str,
        enabled: bool,
        cx: &mut Context<SettingsShell>,
        action: impl Fn(&mut SettingsShell, &mut Window, &mut Context<SettingsShell>) + 'static,
    ) -> Stateful<Div> {
        let button = div()
            .id(id)
            .relative()
            .flex_none()
            .h(px(31.))
            .flex()
            .items_center()
            .px(px(10.))
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgba(skin.settings_ext.primary_text))
            .child(label);
        if !enabled {
            return button.opacity(0.55);
        }
        let focus = self
            .button_focus
            .borrow_mut()
            .entry(id.into())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        wire_button_with_ring(
            button,
            &focus,
            6.,
            true,
            FocusRingStyle::Themed(skin.palette.workspace.accent_line),
            action,
            cx,
        )
    }

    pub(crate) fn drop_target(
        &self,
        target: Stateful<Div>,
        cx: &mut Context<SettingsShell>,
    ) -> Stateful<Div> {
        if self.root.is_some() && !self.modal_open() && !self.busy {
            let weak = cx.weak_entity();
            target.on_drop(move |drag: &ExternalPaths, window, cx| {
                cx.stop_propagation();
                let _ = weak.update(cx, |shell, cx| {
                    if let [path] = drag.paths() {
                        shell
                            .appearance
                            .open_import(path.clone(), shell.locale, window, cx);
                    } else {
                        shell.appearance.report(
                            shell.locale.text(
                                "每次可导入一个 .matouskin 文件。",
                                "Drop one .matouskin file at a time.",
                            ),
                            true,
                            cx,
                        );
                    }
                });
            })
        } else {
            target
        }
    }

    pub(crate) fn render(
        &self,
        skin: &Arc<ResolvedSkin>,
        locale: InterfaceLocale,
        width: f32,
        cx: &mut Context<SettingsShell>,
    ) -> Stateful<Div> {
        let mut page = div()
            .id("appearance-settings")
            .mt(px(16.))
            .w_full()
            .flex()
            .flex_col()
            .gap(px(13.))
            .text_size(px(12.));
        if self.root.is_none() {
            page = page.child(status_note(
                skin,
                locale.text(
                    "数据目录不可用，无法管理皮肤。",
                    "The data folder is unavailable.",
                ),
                true,
            ));
        }
        if let Some(error) = &self.reload_error {
            let copy = error.clone();
            page = page.child(
                card(skin).flex().flex_col().gap(px(7.)).p(px(12.))
                    .bg(rgba(skin.settings_ext.badge_warm_bg))
                    .text_color(rgba(skin.settings_ext.badge_warm_text))
                    .child(title(locale.text("皮肤热重载失败，已保持上一帧完好界面", "Skin reload failed. The last working appearance is still in use.")))
                    .child(div().whitespace_normal().child(error.clone()))
                    .child(div().flex().child(self.button(
                        skin, "skin-copy-reload-error",
                        locale.text("复制报错发给 Agent 修复", "Copy error for an Agent"),
                        ButtonTone::Neutral, !self.modal_open(), cx,
                        move |shell, _, cx| {
                            let locale = shell.locale;
                            let mut prompt = format!("{}\n\n{copy}", locale.text(
                                "请修复这个 .matouskin 文件，保留原设计并重新打包。",
                                "Repair this .matouskin file, preserving its design, and repackage it.",
                            ));
                            if let Some(root) = &shell.appearance.root {
                                add_spec_path(&mut prompt, root, locale);
                            }
                            shell.appearance.copy(prompt, locale, cx);
                        },
                    ))),
            );
        }
        if !self.modal_open() {
            if let Some((message, error)) = &self.notice {
                page = page.child(status_note(skin, message.clone(), *error));
            } else if self.busy {
                page = page.child(status_note(
                    skin,
                    locale.text("正在选择皮肤文件…", "Choosing a skin file…"),
                    false,
                ));
            }
        }
        page.child(self.active_card(skin, locale, width, cx))
            .child(self.official_picker(skin, locale, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .flex_wrap()
                    .child(title(format!(
                        "{} ({})",
                        locale.text("我的皮肤库", "My skin library"),
                        self.library.len()
                    )))
                    .child(muted(
                        skin,
                        locale.text("可直接拖入 .matouskin 文件", "Drop a .matouskin file here"),
                    )),
            )
            .child(self.gallery(skin, locale, width, cx))
    }

    fn active_card(
        &self,
        skin: &Arc<ResolvedSkin>,
        locale: InterfaceLocale,
        width: f32,
        cx: &mut Context<SettingsShell>,
    ) -> Div {
        let name = if skin.is_custom {
            skin.id
                .as_deref()
                .filter(|_| self.reload_error.is_none())
                .and_then(|id| self.installed_name(id))
                .unwrap_or(&skin.display_name)
                .to_owned()
        } else {
            locale.text("官方默认外观", "Official appearance").into()
        };
        let mut info = div()
            .min_w_0()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(7.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .flex_wrap()
                    .child(title(name))
                    .child(badge(skin, locale.text("使用中", "In use"), false)),
            );
        let enabled =
            self.root.is_some() && !self.busy && !self.modal_open() && !self.rename_pending;
        if let Some(id) = &skin.id {
            let asset_count = self
                .library
                .iter()
                .find(|(entry, _)| &entry.id == id)
                .and_then(|(entry, _)| entry.audit.as_ref())
                .map(|audit| audit.asset_statuses.len());
            let status = locale.text(
                "自定义皮肤已锁定 · 支持热重载",
                "Custom skin locked · hot reload enabled",
            );
            let meta = asset_count.map_or_else(
                || status.to_owned(),
                |count| format!("{status} · {count} {}", locale.text("项素材", "assets")),
            );
            info = info.child(muted(skin, meta));
            if let Some(root) = &self.root {
                let path = skins_directory(root).join(format!("{id}.{SKIN_EXTENSION}"));
                info = info
                    .child(muted(skin, path.to_string_lossy().into_owned()).whitespace_normal());
            }
            info = info.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(self.share_button(skin, id, true, locale, enabled, cx))
                    .child(self.button(
                        skin,
                        "skin-show-folder",
                        locale.text("打开皮肤目录", "Open skins folder"),
                        ButtonTone::Neutral,
                        enabled,
                        cx,
                        |shell, _, cx| shell.appearance.open_folder(shell.locale, cx),
                    ))
                    .child(self.delete_button(skin, id, true, locale, enabled, cx)),
            );
        } else {
            info = info.child(muted(
                skin,
                preference_label(ThemePreference::from(self.config.preference), locale),
            ));
        }
        card(skin)
            .capture_any_mouse_down(cx.listener(|shell, _, window, cx| {
                shell.appearance.cancel_name_edit(window, cx);
            }))
            .flex()
            .gap(px(13.))
            .p(px(12.))
            .when(width < 470., |card| card.flex_col())
            .child(
                div()
                    .flex_none()
                    .when(width >= 470., |thumb| thumb.w(px(208.)))
                    .child(SkinThumbnail::from_skin(skin).render(102., locale)),
            )
            .child(info)
    }

    fn official_picker(
        &self,
        skin: &ResolvedSkin,
        locale: InterfaceLocale,
        cx: &mut Context<SettingsShell>,
    ) -> Div {
        card(skin)
            .debug_selector(|| "skin-official-appearance".into())
            .p(px(10.))
            .flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(8.))
            .child(title(locale.text("官方默认外观", "Official appearance")))
            .child(
                div().flex().flex_wrap().gap(px(4.)).children(
                    [
                        ThemePreference::System,
                        ThemePreference::Light,
                        ThemePreference::Dark,
                    ]
                    .into_iter()
                    .zip(["skin-system", "skin-light", "skin-dark"])
                    .map(|(preference, id)| {
                        let selected = self.config.active_skin.is_none()
                            && self.config.preference == preference.into();
                        self.button(
                            skin,
                            id,
                            preference_label(preference, locale),
                            if selected {
                                ButtonTone::Selected
                            } else {
                                ButtonTone::Neutral
                            },
                            self.root.is_some() && !self.busy && !self.modal_open(),
                            cx,
                            move |shell, _, cx| {
                                shell.appearance.clear_name_edit();
                                shell.appearance.notice = None;
                                cx.emit(SettingsShellEvent::SaveTheme(preference));
                            },
                        )
                    }),
                ),
            )
    }

    fn installed_name(&self, id: &str) -> Option<&str> {
        self.library
            .iter()
            .find(|(entry, _)| entry.id == id)
            .and_then(|(entry, _)| entry.manifest.as_ref())
            .map(|manifest| manifest.name.as_str())
    }

    fn gallery(
        &self,
        skin: &Arc<ResolvedSkin>,
        locale: InterfaceLocale,
        width: f32,
        cx: &mut Context<SettingsShell>,
    ) -> Div {
        let columns = ((width + 9.) / 228.).floor().clamp(1., 3.);
        let card_width = ((width - (columns - 1.) * 9.) / columns).max(0.);
        let active = skin.id.as_deref();
        let enabled = self.root.is_some() && !self.busy && !self.modal_open();
        let drop_card = self
            .button(
                skin,
                "skin-library-import",
                locale.text("导入皮肤或拖入文件", "Import skin or drop a file"),
                ButtonTone::Neutral,
                enabled,
                cx,
                |shell, window, cx| shell.appearance.choose_import(window, shell.locale, cx),
            )
            .w(px(card_width))
            .max_w_full()
            .min_h(px(158.))
            .justify_center()
            .border_dashed()
            .bg(rgba(skin.settings_ext.card_muted_bg));
        div()
            .flex()
            .flex_wrap()
            .gap(px(9.))
            .children(self.library.iter().map(|(entry, thumbnail)| {
                let id = entry.id.clone();
                let current = active == Some(&id);
                let mut item = card(skin)
                    .w(px(card_width))
                    .max_w_full()
                    .p(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(7.))
                    .when(current, |item| {
                        item.border_color(rgba(skin.palette.workspace.accent))
                    });
                if let Some(thumbnail) = thumbnail {
                    item = item.child(thumbnail.render(89., locale));
                } else if current {
                    item = item.child(SkinThumbnail::from_skin(skin).render(89., locale));
                } else {
                    item = item.child(
                        div()
                            .h(px(89.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(7.))
                            .bg(rgba(skin.settings_ext.card_muted_bg))
                            .child(muted(skin, locale.text("无法预览", "Preview unavailable"))),
                    );
                }
                let button_id = SharedString::from(format!("skin-apply-{id}"));
                let apply_id = id.clone();
                item = item.child(self.skin_name(
                    skin,
                    locale,
                    entry,
                    current,
                    enabled && entry.error.is_none(),
                    cx,
                ));
                let delete = self.delete_button(
                    skin, &id, false, locale, enabled && !self.rename_pending, cx,
                );
                if let Some(error) = &entry.error {
                    let diagnostic = error.diagnostic(locale);
                    let summary = diagnostic.lines().next().unwrap_or_default().to_owned();
                    let repair = self
                        .root
                        .as_ref()
                        .map(|root| skin_repair_prompt(root, &entry.path, &diagnostic, locale));
                    return item.child(status_note(skin, summary, true)).child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(4.))
                            .children(repair.map(|repair| {
                                self.button(
                                    skin,
                                    SharedString::from(format!("skin-copy-error-{id}")),
                                    locale.text("复制报错", "Copy error"),
                                    ButtonTone::Neutral,
                                    !self.modal_open(),
                                    cx,
                                    move |shell, _, cx| shell.appearance.copy(repair.clone(), shell.locale, cx),
                                )
                                .debug_selector(|| format!("skin-copy-error-{id}"))
                            }))
                            .child(delete),
                    );
                }
                item.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(4.))
                        .child(self.button(
                            skin,
                            button_id,
                            locale.text("应用皮肤", "Apply skin"),
                            ButtonTone::Neutral,
                            enabled && !current && thumbnail.is_some(),
                            cx,
                            move |shell, _, cx| {
                                shell.appearance.clear_name_edit();
                                shell.appearance.notice = None;
                                cx.emit(SettingsShellEvent::SelectSkin(Some(apply_id.clone())));
                            },
                        ))
                        .child(self.share_button(
                            skin,
                            &id,
                            false,
                            locale,
                            enabled && !self.rename_pending && (current || thumbnail.is_some()),
                            cx,
                        ))
                        .child(delete),
                )
            }))
            .child(drop_card)
    }

    fn skin_name(
        &self,
        skin: &Arc<ResolvedSkin>,
        locale: InterfaceLocale,
        entry: &InstalledSkinEntry,
        current: bool,
        enabled: bool,
        cx: &mut Context<SettingsShell>,
    ) -> Div {
        let id = &entry.id;
        if let Some(edit) = self.name_edit.as_ref().filter(|edit| edit.id == *id) {
            let colors = skin.popover_input();
            let save = self.name_action(
                skin,
                SharedString::from(format!("skin-rename-save-{id}")).into(),
                locale.text("保存名称", "Save name"),
                "✓".into_any_element(),
                enabled && !self.rename_pending,
                |shell, window, cx| shell.save_skin_name(window, cx),
                cx,
            );
            let cancel = self.name_action(
                skin,
                SharedString::from(format!("skin-rename-cancel-{id}")).into(),
                locale.text("取消改名", "Cancel rename"),
                "×".into_any_element(),
                true,
                |shell, window, cx| {
                    shell.appearance.cancel_name_edit(window, cx);
                },
                cx,
            );
            return div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(3.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .px(px(6.))
                                .rounded(px(5.))
                                .bg(rgba(colors.background))
                                .border_1()
                                .border_color(rgba(colors.focus_border))
                                .child(edit.input.clone()),
                        )
                        .child(save)
                        .child(cancel),
                )
                .children(edit.error.as_ref().map(|error| {
                    status_note(skin, error.clone(), true)
                        .debug_selector(|| "skin-rename-error".into())
                }));
        }
        let mut row = div().flex().gap(px(4.)).items_center().min_w_0();
        if let Some(manifest) = &entry.manifest {
            let button_id: ElementId = SharedString::from(format!("skin-rename-{id}")).into();
            let id = id.clone();
            let button = self.name_action(
                skin,
                button_id.clone(),
                locale.text("重命名皮肤", "Rename skin"),
                icon("pencil", 12., skin.palette.workspace.muted >> 8).into_any_element(),
                enabled && !self.rename_pending,
                move |shell, window, cx| {
                    let focus = shell.appearance.button_focus.borrow()[&button_id].clone();
                    shell
                        .appearance
                        .edit_name(&id, focus, &shell.skin, shell.locale, window, cx);
                },
                cx,
            );
            row = row
                .child(title(manifest.name.clone()).min_w_0().truncate())
                .child(button);
        } else {
            row = row.child(title(id.clone()).min_w_0().truncate());
        }
        row.children(current.then(|| {
            badge(skin, locale.text("使用中", "In use"), false)
                .ml_auto()
                .flex_none()
        }))
    }

    fn name_action(
        &self,
        skin: &ResolvedSkin,
        id: ElementId,
        label: &'static str,
        glyph: AnyElement,
        enabled: bool,
        action: impl Fn(&mut SettingsShell, &mut Window, &mut Context<SettingsShell>) + 'static,
        cx: &mut Context<SettingsShell>,
    ) -> Stateful<Div> {
        let color = skin.settings_ext.secondary_btn_hover_bg;
        let button = div()
            .debug_selector(|| id.to_string())
            .id(id.clone())
            .size(px(22.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .text_size(px(14.))
            .text_color(rgba(skin.settings_ext.secondary_btn_text))
            .child(glyph);
        if !enabled {
            return button.opacity(0.55);
        }
        let focus = self
            .button_focus
            .borrow_mut()
            .entry(id)
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let button = button
            .cursor_pointer()
            .hover(move |style| style.bg(rgba(color)))
            .tooltip(move |_, cx| cx.new(|_| CardTooltip(label.into())).into());
        wire_button_with_ring(
            button,
            &focus,
            5.,
            true,
            FocusRingStyle::Themed(skin.palette.workspace.accent_line),
            action,
            cx,
        )
    }

    fn share_button(
        &self,
        skin: &Arc<ResolvedSkin>,
        id: &str,
        hero: bool,
        locale: InterfaceLocale,
        enabled: bool,
        cx: &mut Context<SettingsShell>,
    ) -> Stateful<Div> {
        let id = id.to_owned();
        let button_id = SharedString::from(format!("skin-share-{hero}-{id}"));
        let source = Arc::clone(skin);
        self.button(
            skin,
            button_id,
            if hero {
                locale.text("导出 / 晒图海报", "Export / showcase poster")
            } else {
                locale.text("分享", "Share")
            },
            ButtonTone::Neutral,
            enabled,
            cx,
            move |shell, window, cx| {
                shell.appearance.open_share(
                    id.clone(),
                    Arc::clone(&source),
                    shell.locale,
                    window,
                    cx,
                );
            },
        )
    }

    fn delete_button(
        &self,
        skin: &ResolvedSkin,
        id: &str,
        hero: bool,
        locale: InterfaceLocale,
        enabled: bool,
        cx: &mut Context<SettingsShell>,
    ) -> Stateful<Div> {
        let id = id.to_owned();
        let button_id = SharedString::from(format!("skin-delete-{hero}-{id}"));
        self.button(
            skin,
            button_id,
            locale.text("删除", "Delete"),
            ButtonTone::Danger,
            enabled,
            cx,
            move |shell, window, cx| {
                shell
                    .appearance
                    .open_modal(SkinModal::Delete { id: id.clone() }, window, cx)
            },
        )
    }

    pub(crate) fn render_modal(
        &self,
        skin: &Arc<ResolvedSkin>,
        locale: InterfaceLocale,
        viewport: Size<Pixels>,
        cx: &mut Context<SettingsShell>,
    ) -> Option<AnyElement> {
        let modal = self.modal.as_ref()?;
        self.modal_buttons.borrow_mut().clear();
        let close = self.button(
            skin,
            "skin-modal-close",
            locale.text("关闭", "Close"),
            ButtonTone::Neutral,
            !self.busy,
            cx,
            |shell, window, cx| {
                shell.appearance.close_modal(window, cx);
            },
        );
        let width = (f32::from(viewport.width) - 56.).clamp(250., 680.);
        let (heading, body, footer) = match modal {
            SkinModal::Prompt => (
                locale.text("复制 AI 皮肤制作提示词", "Copy AI skin prompt"),
                self.prompt_details(skin, locale, cx),
                actions().child(self.button(skin, "skin-modal-copy-prompt", locale.text("一键复制提示词", "Copy prompt"),
                    ButtonTone::Primary, self.root.is_some(), cx, |shell, _, cx| shell.appearance.copy_prompt(shell.locale, cx))),
            ),
            SkinModal::Import { path, preview } => (
                locale.text("导入皮肤与自动体检", "Import and check skin"),
                self.import_details(skin, locale, path, preview.as_deref(), width, cx),
                actions()
                    .child(self.import_button(skin, locale, preview.as_deref(), false, cx))
                    .child(self.import_button(skin, locale, preview.as_deref(), true, cx)),
            ),
            SkinModal::Delete { id } => {
                let deleting_active = skin.id.as_deref() == Some(id) || self.config.active_skin.as_ref() == Some(id);
                let id = id.clone();
                (
                    locale.text("删除皮肤？", "Delete skin?"),
                    div().flex().flex_col().gap(px(7.))
                        .child(format!("{} {id}.{SKIN_EXTENSION}", locale.text("将永久删除", "Permanently delete")))
                        .when(deleting_active, |body| body.child(muted(skin, locale.text(
                            "删除后将自动切回官方默认外观。", "Matou will switch back to the saved official appearance.",
                        )))),
                    actions().child(self.button(skin, "skin-confirm-delete", locale.text("确认删除", "Delete permanently"),
                        ButtonTone::Danger, !self.busy, cx, move |shell, _, cx| {
                            if matches!(&shell.appearance.modal, Some(SkinModal::Delete { id: selected }) if selected == &id) {
                                shell.appearance.notice = None;
                                cx.emit(SettingsShellEvent::DeleteSkin(id.clone()));
                            }
                        })),
                )
            }
            SkinModal::Share { layout, source, image, rendering, .. } => (
                locale.text("导出与晒图海报", "Export and showcase poster"),
                self.share_details(skin, locale, *layout, image.as_ref(), *rendering, cx),
                div().flex().flex_col().gap(px(7.))
                    .child(muted(skin, locale.text(
                        "海报中的会话与账号使用内置内容。请自行检查皮肤立绘或铭牌里的署名。",
                        "The poster uses built-in sessions and accounts. Check any signatures in your skin artwork or decals.",
                    )))
                    .child(actions()
                        .child(self.file_button(skin, locale, FileAction::CopyPoster, source.is_some() && !*rendering, cx))
                        .child(self.file_button(skin, locale, FileAction::SavePoster, source.is_some() && !*rendering, cx))),
            ),
        };
        let notice = self
            .notice
            .as_ref()
            .map(|(notice, error)| status_note(skin, notice.clone(), *error))
            .or_else(|| {
                self.busy
                    .then(|| status_note(skin, locale.text("处理中…", "Working…"), false))
            });
        let panel = div()
            .id("skin-modal")
            .track_focus(&self.modal_focus)
            .relative()
            .occlude()
            .flex()
            .flex_col()
            .w(px(width))
            .max_w_full()
            .max_h(viewport.height - px(80.))
            .rounded(px(13.))
            .border_1()
            .border_color(rgba(skin.palette.workspace.line_strong))
            .bg(rgba(skin.palette.settings.dialog))
            .text_color(rgba(skin.palette.workspace.text))
            .text_size(px(13.))
            .shadow(vec![BoxShadow {
                color: rgba(skin.popover.shadow).into(),
                offset: point(px(0.), px(8.)),
                blur_radius: px(32.),
                spread_radius: px(0.),
            }])
            .on_key_down(cx.listener(|shell, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        shell.appearance.close_modal(window, cx);
                    }
                    "tab" => {
                        cx.stop_propagation();
                        window.prevent_default();
                        shell
                            .appearance
                            .cycle_focus(event.keystroke.modifiers.shift, window);
                    }
                    _ => {}
                }
            }))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .p(px(14.))
                    .border_b_1()
                    .border_color(rgba(skin.palette.workspace.line))
                    .child(title(heading).text_size(px(16.)))
                    .child(close),
            )
            .child(
                div()
                    .id("skin-modal-scroll")
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(body)
                    .children(notice),
            )
            .child(
                div()
                    .flex_none()
                    .border_t_1()
                    .border_color(rgba(skin.palette.workspace.line))
                    .p(px(12.))
                    .child(footer),
            );
        Some(
            div()
                .id("skin-modal-scrim")
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .p(px(12.))
                .bg(rgba(0x00000050))
                .child(panel)
                .into_any_element(),
        )
    }

    fn cycle_focus(&self, reverse: bool, window: &mut Window) {
        let buttons = self.modal_buttons.borrow();
        if buttons.is_empty() {
            return;
        }
        let current = buttons.iter().position(|handle| handle.is_focused(window));
        let next = match (current, reverse) {
            (Some(index), true) => (index + buttons.len() - 1) % buttons.len(),
            (Some(index), false) => (index + 1) % buttons.len(),
            (None, true) => buttons.len() - 1,
            (None, false) => 0,
        };
        window.focus(&buttons[next]);
    }

    fn prompt_details(
        &self,
        skin: &ResolvedSkin,
        locale: InterfaceLocale,
        cx: &mut Context<SettingsShell>,
    ) -> Div {
        let Some(root) = &self.root else { return div() };
        let spec = skins_directory(root).join(SKIN_SPEC_FILE);
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(7.))
                    .flex_wrap()
                    .child(title(locale.text(
                        "发给本地 Agent 的开场提示词",
                        "Prompt for a local Agent",
                    )))
                    .child(self.button(
                        skin,
                        "skin-prompt-folder",
                        locale.text("打开皮肤目录", "Open skins folder"),
                        ButtonTone::Neutral,
                        true,
                        cx,
                        |shell, _, cx| shell.appearance.open_folder(shell.locale, cx),
                    )),
            )
            .child(
                card(skin)
                    .p(px(12.))
                    .bg(rgba(skin.settings_ext.card_muted_bg))
                    .child(
                        div()
                            .whitespace_normal()
                            .child(build_agent_skin_prompt(root, locale)),
                    ),
            )
            .child(muted(
                skin,
                locale.text(
                    "在 Agent 会话中贴上提示词，并发给它你选的参考图。",
                    "Paste the prompt into an Agent session and attach your reference images.",
                ),
            ))
            .child(muted(skin, spec.to_string_lossy().into_owned()).whitespace_normal())
    }

    fn import_details(
        &self,
        skin: &ResolvedSkin,
        locale: InterfaceLocale,
        path: &Path,
        preview: Option<&ImportPreview>,
        width: f32,
        cx: &mut Context<SettingsShell>,
    ) -> Div {
        let top = card(skin)
            .p(px(9.))
            .bg(rgba(skin.settings_ext.card_muted_bg))
            .child(
                title(
                    path.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                )
                .whitespace_normal(),
            );
        let mut body = div().flex().flex_col().gap(px(9.)).child(top);
        let Some(preview) = preview else { return body };
        let audit = &preview.pack.audit;
        let left = div()
            .min_w_0()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(title(
                locale.text("安装前预览", "Preview before installing"),
            ))
            .child(preview.thumbnail.render(150., locale))
            .child(muted(
                skin,
                locale.text(
                    "当前外观会保持原样。",
                    "Your current appearance stays in use.",
                ),
            ));
        body = body.child(
            div()
                .flex()
                .gap(px(12.))
                .when(width < 540., |row| row.flex_col())
                .child(left)
                .child(self.audit_details(skin, audit, locale, cx)),
        );
        if preview.has_conflict {
            let overwrites_active = self.config.active_skin.as_ref() == Some(&preview.pack.id);
            body = body.child(
                card(skin)
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .p(px(9.))
                    .child(title(format!(
                        "{} {}.{SKIN_EXTENSION}",
                        locale.text("皮肤库已有", "Already in your library:",),
                        preview.pack.id
                    )))
                    .when(overwrites_active, |row| {
                        row.child(muted(
                            skin,
                            locale.text(
                                "覆盖正在使用的皮肤会立即热重载。",
                                "Replacing the skin in use reloads it immediately.",
                            ),
                        ))
                    })
                    .child(
                        div().flex().flex_wrap().gap(px(6.)).children(
                            [
                                (
                                    InstallConflictPolicy::Overwrite,
                                    "skin-import-overwrite",
                                    locale.text("覆盖原皮肤", "Replace original"),
                                ),
                                (
                                    InstallConflictPolicy::KeepBoth,
                                    "skin-import-keep-both",
                                    locale.text("另存为新副本", "Keep both"),
                                ),
                            ]
                            .into_iter()
                            .map(|(policy, id, label)| {
                                self.button(
                                    skin,
                                    id,
                                    label,
                                    if preview.conflict == policy {
                                        ButtonTone::Selected
                                    } else {
                                        ButtonTone::Neutral
                                    },
                                    !self.busy,
                                    cx,
                                    move |shell, _, cx| {
                                        if let Some(SkinModal::Import {
                                            preview: Some(preview),
                                            ..
                                        }) = &mut shell.appearance.modal
                                            && let Some(preview) = Arc::get_mut(preview)
                                        {
                                            preview.conflict = policy;
                                            cx.notify();
                                        }
                                    },
                                )
                            }),
                        ),
                    ),
            );
        }
        body
    }

    fn audit_details(
        &self,
        skin: &ResolvedSkin,
        audit: &SkinAuditReport,
        locale: InterfaceLocale,
        cx: &mut Context<SettingsShell>,
    ) -> Div {
        let warnings = &audit.contrast_warnings;
        let (covered, total) = audit.zone_coverage;
        let zone_note = format!(
            "{covered}/{total} · {}",
            locale.text("未提供的区域自动派生", "Missing regions are derived")
        );
        let assets_note = format!(
            "{} {}",
            audit.asset_statuses.len(),
            locale.text("项资源已校验", "assets validated")
        );
        let checks = [
            (
                locale.text("安全与像素预算", "Safety and pixel limits"),
                audit.security_ok,
                None,
            ),
            (
                locale.text("区域覆盖与派生", "Region coverage and defaults"),
                true,
                Some(zone_note),
            ),
            (
                locale.text("真实背景对比度", "Contrast on actual backgrounds"),
                warnings.is_empty(),
                None,
            ),
            (
                locale.text("装饰资源", "Decorative assets"),
                true,
                Some(assets_note),
            ),
        ];
        let mut details = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(6.))
            .children(checks.into_iter().map(|(label, passed, note)| {
                card(skin)
                    .p(px(7.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(5.))
                            .child(title(label))
                            .child(badge(
                                skin,
                                if passed {
                                    locale.text("通过", "Passed")
                                } else {
                                    locale.text("警告", "Warning")
                                },
                                !passed,
                            )),
                    )
                    .children(note.map(|note| muted(skin, note)))
            }));
        if !warnings.is_empty() {
            details = details.child(div().flex().flex_col().gap(px(5.))
                .children(warnings.iter().take(3).map(|warning| muted(skin,
                    format!("{} · {:.2}:1", warning.field_path, warning.ratio))))
                .when(warnings.len() > 3, |row| row.child(muted(skin, format!(
                    "+{} {}", warnings.len() - 3, locale.text("处对比度警告", "contrast warnings"),
                ))))
                .child(div().flex().flex_wrap().gap(px(5.))
                    .child(self.button(skin, "skin-brighten", locale.text("码头一键提亮修复", "Auto-fix contrast"),
                        ButtonTone::Neutral, !self.busy, cx, |shell, window, cx| shell.appearance.brighten(shell.locale, window, cx)))
                    .child(self.button(skin, "skin-copy-contrast", locale.text("复制“让 Agent 修复”话术", "Copy fix prompt for an Agent"),
                        ButtonTone::Neutral, !self.busy, cx, |shell, _, cx| {
                            if let Some(SkinModal::Import { path, preview: Some(preview) }) = &shell.appearance.modal {
                                let locale = shell.locale;
                                let mut prompt = format!("{}\n{}\n", locale.text(
                                    "请按规则修复以下皮肤包中的对比度问题，保留配色风格并重新打包。",
                                    "Fix the contrast issues in the following skin pack. Preserve its style and repackage it.",
                                ), path.display());
                                for warning in &preview.pack.audit.contrast_warnings {
                                    let hint = locale.text(warning.hint_zh, warning.hint_en);
                                    prompt.push_str(&format!("- {} ({:.2}:1): {hint}\n", warning.field_path, warning.ratio));
                                }
                                if let Some(root) = &shell.appearance.root {
                                    add_spec_path(&mut prompt, root, locale);
                                }
                                shell.appearance.copy(prompt, locale, cx);
                            }
                        }))));
        }
        details.children((!audit.stretch_warnings.is_empty()).then(|| {
            card(skin).p(px(7.)).flex().flex_col().gap(px(4.))
                .child(title(locale.text("装饰可能变形", "Decorations may stretch")))
                .child(muted(skin, locale.text(
                    "以下图层使用了 fit: \"fill\"，不同窗口比例下可能被压扁或拉长。可改用 contain、cover，或只设一边尺寸。",
                    "These layers use fit: \"fill\" and may stretch as the window shape changes. Try contain, cover, or specifying just one dimension.",
                )).whitespace_normal())
                .children(audit.stretch_warnings.iter().map(|path| muted(skin, path.clone())))
        }))
    }

    fn import_button(
        &self,
        skin: &ResolvedSkin,
        locale: InterfaceLocale,
        preview: Option<&ImportPreview>,
        apply: bool,
        cx: &mut Context<SettingsShell>,
    ) -> Stateful<Div> {
        let enabled = !self.busy
            && preview.is_some_and(|preview| {
                !preview.has_conflict || preview.conflict != InstallConflictPolicy::Reject
            });
        self.button(
            skin,
            if apply {
                "skin-import-and-apply"
            } else {
                "skin-import-only"
            },
            if apply {
                locale.text("导入并立即应用", "Import and apply")
            } else {
                locale.text("仅加入皮肤库", "Add to library")
            },
            if apply {
                ButtonTone::Primary
            } else {
                ButtonTone::Neutral
            },
            enabled,
            cx,
            move |shell, window, cx| shell.appearance.install(apply, shell.locale, window, cx),
        )
    }

    fn share_details(
        &self,
        skin: &Arc<ResolvedSkin>,
        locale: InterfaceLocale,
        layout: PosterLayout,
        image: Option<&Arc<RenderImage>>,
        rendering: bool,
        cx: &mut Context<SettingsShell>,
    ) -> Div {
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(9.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .justify_between()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div().flex().gap(px(5.)).flex_wrap().children(
                            [
                                (
                                    PosterLayout::Landscape16x9,
                                    "skin-poster-wide",
                                    locale.text(
                                        "横版 16:9（X / B站）",
                                        "Landscape 16:9 (X / Bilibili)",
                                    ),
                                ),
                                (
                                    PosterLayout::Portrait3x4,
                                    "skin-poster-tall",
                                    locale.text(
                                        "竖版 3:4（小红书 / 朋友圈）",
                                        "Portrait 3:4 (RedNote / Moments)",
                                    ),
                                ),
                            ]
                            .into_iter()
                            .map(|(choose, id, label)| {
                                self.button(
                                    skin,
                                    id,
                                    label,
                                    if choose == layout {
                                        ButtonTone::PosterLayoutSelected
                                    } else {
                                        ButtonTone::Neutral
                                    },
                                    !self.busy && !rendering,
                                    cx,
                                    move |shell, window, cx| {
                                        shell.appearance.preview_poster(
                                            choose,
                                            shell.locale,
                                            window,
                                            cx,
                                        );
                                    },
                                )
                            }),
                        ),
                    )
                    .child(self.file_button(skin, locale, FileAction::Package, true, cx)),
            )
            .child(
                div()
                    .w_full()
                    .max_w(px(if layout == PosterLayout::Portrait3x4 {
                        260.
                    } else {
                        620.
                    }))
                    .h(px(if layout == PosterLayout::Portrait3x4 {
                        320.
                    } else {
                        265.
                    }))
                    .rounded(px(8.))
                    .overflow_hidden()
                    .flex()
                    .justify_center()
                    .items_center()
                    .bg(rgba(skin.settings_ext.card_muted_bg))
                    .when_some(image.cloned(), |stage, image| {
                        stage.child(img(image).size_full().object_fit(ObjectFit::Contain))
                    })
                    .when(rendering, |stage| {
                        stage.child(muted(
                            skin,
                            locale.text("正在生成海报预览…", "Rendering poster preview…"),
                        ))
                    }),
            )
    }

    fn file_button(
        &self,
        skin: &Arc<ResolvedSkin>,
        locale: InterfaceLocale,
        action: FileAction,
        enabled: bool,
        cx: &mut Context<SettingsShell>,
    ) -> Stateful<Div> {
        let (id, label, tone) = match action {
            FileAction::Package => (
                "skin-export-pack",
                locale.text("导出 .matouskin 包", "Export .matouskin"),
                ButtonTone::Neutral,
            ),
            FileAction::CopyPoster => (
                "skin-copy-poster",
                locale.text("复制海报图片", "Copy poster image"),
                ButtonTone::Neutral,
            ),
            FileAction::SavePoster => (
                "skin-save-poster",
                locale.text("保存 PNG 海报", "Save PNG poster"),
                ButtonTone::Primary,
            ),
        };
        self.button(
            skin,
            id,
            label,
            tone,
            enabled && !self.busy,
            cx,
            move |shell, _, cx| shell.appearance.share_file(action, shell.locale, cx),
        )
    }
}

fn add_spec_path(prompt: &mut String, root: &Path, locale: InterfaceLocale) {
    let spec = skins_directory(root).join(SKIN_SPEC_FILE);
    prompt.push_str(&format!(
        "\n{} {}",
        locale.text("皮肤规则文件", "Skin specification"),
        spec.display(),
    ));
}

fn actions() -> Div {
    div()
        .flex()
        .justify_end()
        .items_center()
        .flex_wrap()
        .gap(px(7.))
}

fn preference_label(preference: ThemePreference, locale: InterfaceLocale) -> &'static str {
    match preference {
        ThemePreference::System => locale.text("跟随系统", "Follow system"),
        ThemePreference::Light => locale.text("默认浅色", "Default light"),
        ThemePreference::Dark => locale.text("默认深色", "Default dark"),
    }
}

fn card(skin: &ResolvedSkin) -> Div {
    div()
        .rounded(px(10.))
        .border_1()
        .border_color(rgba(skin.palette.workspace.line))
        .bg(rgba(skin.settings_ext.card_bg))
}

fn title(text: impl Into<SharedString>) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(text.into())
}

fn muted(skin: &ResolvedSkin, text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(11.))
        .line_height(px(16.))
        .text_color(rgba(skin.palette.workspace.muted))
        .child(text.into())
}

fn badge(skin: &ResolvedSkin, text: &'static str, warm: bool) -> Div {
    let ext = skin.settings_ext;
    let (bg, fg) = if warm {
        (ext.badge_warm_bg, ext.badge_warm_text)
    } else {
        (ext.badge_cool_bg, ext.badge_cool_text)
    };
    div()
        .flex_none()
        .px(px(7.))
        .py(px(2.))
        .rounded_full()
        .bg(rgba(bg))
        .text_color(rgba(fg))
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

fn status_note(skin: &ResolvedSkin, text: impl Into<SharedString>, error: bool) -> Div {
    card(skin)
        .p(px(8.))
        .text_size(px(12.))
        .whitespace_normal()
        .bg(rgba(if error {
            skin.settings_ext.badge_warm_bg
        } else {
            skin.settings_ext.badge_cool_bg
        }))
        .text_color(rgba(if error {
            skin.settings_ext.badge_warm_text
        } else {
            skin.settings_ext.badge_cool_text
        }))
        .child(text.into())
}

pub(crate) fn settings_header_decal(skin: &ResolvedSkin, width: f32, height: f32) -> Option<Div> {
    if width <= 0. {
        return None;
    }
    let layers = &skin.decorations.settings_header;
    let occupied = layers
        .iter()
        .map(|layer| {
            let occupied = layer.logical_size()[0] + layer.margin_right.max(0.);
            // The paint layer checks its minimum again against the final slot.
            occupied.max(layer.min_free_width.unwrap_or(0.))
        })
        .filter(|minimum| *minimum <= width)
        .fold(0., f32::max)
        .ceil()
        .min(width);
    let decal = render_topbar_trailing_decal(layers, px(occupied))?;
    Some(
        div()
            .relative()
            .w(px(occupied))
            .h(px(height))
            .flex_none()
            .child(decal),
    )
}

#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn choose_skin_file(window: &Window, cx: &App) -> Task<Result<Option<PathBuf>, String>> {
    use block2::RcBlock;
    use cocoa::{
        appkit::NSOpenPanel,
        base::{NO, YES, id, nil},
        foundation::NSString,
    };
    use objc::{class, msg_send, sel, sel_impl};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::{ffi::CStr, os::unix::ffi::OsStrExt};

    let owner = HasWindowHandle::window_handle(window)
        .ok()
        .and_then(|handle| match handle.as_raw() {
            RawWindowHandle::AppKit(handle) => Some(handle.ns_view.as_ptr()),
            _ => None,
        });
    let (send, receive) = async_channel::bounded(1);
    unsafe {
        let pool: id = msg_send![class!(NSAutoreleasePool), new];
        let panel = NSOpenPanel::openPanel(nil);
        panel.setCanChooseFiles_(YES);
        panel.setCanChooseDirectories_(NO);
        panel.setAllowsMultipleSelection_(NO);
        panel.setResolvesAliases_(NO);
        let extension = NSString::alloc(nil).init_str(SKIN_EXTENSION);
        let types: id = msg_send![class!(NSArray), arrayWithObject: extension];
        let _: () = msg_send![extension, release];
        let _: () = msg_send![panel, setAllowedFileTypes: types];
        let _: () = msg_send![panel, setAllowsOtherFileTypes: NO];
        let block = RcBlock::new(move |response: isize| {
            let result = if response == 1 {
                let url: id = msg_send![panel, URL];
                let path: *const std::ffi::c_char = msg_send![url, fileSystemRepresentation];
                if path.is_null() {
                    Err("The file picker returned an invalid path.".into())
                } else {
                    let bytes = CStr::from_ptr(path).to_bytes();
                    Ok(Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes))))
                }
            } else {
                Ok(None)
            };
            let _ = send.try_send(result);
        });
        let owner: id = owner.map_or(nil, |view| msg_send![view as id, window]);
        if owner == nil {
            let _: () = msg_send![panel, beginWithCompletionHandler: &*block];
        } else {
            let _: () =
                msg_send![panel, beginSheetModalForWindow: owner completionHandler: &*block];
        }
        let _: () = msg_send![pool, drain];
    }
    cx.foreground_executor()
        .spawn(async move { receive.recv().await.map_err(|error| error.to_string())? })
}

#[cfg(windows)]
fn choose_skin_file(window: &Window, cx: &App) -> Task<Result<Option<PathBuf>, String>> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::os::windows::ffi::OsStringExt;
    use windows::{
        Win32::{
            Foundation::{ERROR_CANCELLED, HWND},
            System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree},
            UI::Shell::{
                Common::COMDLG_FILTERSPEC, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FileOpenDialog,
                IFileOpenDialog, SIGDN_FILESYSPATH,
            },
        },
        core::{HRESULT, w},
    };

    let owner = HasWindowHandle::window_handle(window)
        .ok()
        .and_then(|handle| match handle.as_raw() {
            RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as _)),
            _ => None,
        });
    cx.foreground_executor().spawn(async move {
        let result = unsafe {
            (|| -> windows::core::Result<_> {
                let dialog: IFileOpenDialog =
                    CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
                dialog.SetOptions(FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM)?;
                dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
                    pszName: w!("Matou skin (*.matouskin)"),
                    pszSpec: w!("*.matouskin"),
                }])?;
                match dialog.Show(owner) {
                    Ok(()) => {}
                    Err(error) if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => {
                        return Ok(None);
                    }
                    Err(error) => return Err(error),
                }
                let item = dialog.GetResult()?;
                let path = item.GetDisplayName(SIGDN_FILESYSPATH)?;
                let result = PathBuf::from(std::ffi::OsString::from_wide(path.as_wide()));
                CoTaskMemFree(Some(path.0.cast()));
                Ok(Some(result))
            })()
        };
        result.map_err(|error| error.to_string())
    })
}

fn write_poster_to_clipboard(image: &Image, cx: &App) -> bool {
    // The Windows backend re-encodes PNG when publishing it. The clipboard
    // sequence and returned format can verify the write independently of bytes.
    #[cfg(windows)]
    use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
    #[cfg(windows)]
    let sequence = unsafe { GetClipboardSequenceNumber() };

    cx.write_to_clipboard(ClipboardItem::new_image(image));
    let Some(item) = cx.read_from_clipboard() else {
        return false;
    };
    item.entries().iter().any(|entry| {
        let ClipboardEntry::Image(actual) = entry else {
            return false;
        };
        #[cfg(windows)]
        return actual.format == ImageFormat::Png
            && unsafe { GetClipboardSequenceNumber() } != sequence;
        #[cfg(not(windows))]
        return actual.id() == image.id();
    })
}

fn open_directory(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(windows)]
    let mut command = std::process::Command::new("explorer.exe");
    if !path.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Skins folder is missing",
        ));
    }
    let status = command.arg(path).status()?;
    #[cfg(target_os = "macos")]
    if !status.success() {
        return Err(io::Error::other(status.to_string()));
    }
    // Explorer hands requests off to the existing process and can return 1.
    #[cfg(windows)]
    let _ = status;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use matou_native_core::skin_pack::{ThemePreferenceValue, write_theme_config};
    use matou_native_desktop::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
    use std::io::{Cursor, Write};

    fn pack(manifest: serde_json::Value) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("skin.json", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(manifest.to_string().as_bytes()).unwrap();
        zip.finish().unwrap().into_inner()
    }

    fn sample() -> Vec<u8> {
        pack(serde_json::json!({
            "schema": "matou-skin/v2", "name": "Orbit", "id": "orbit",
            "zones": {"terminal": {"background": "#faf0e0", "foreground": "#c0b0a0"}}
        }))
    }

    #[::core::prelude::v1::test]
    fn export_suggests_distinct_filenames_for_each_poster_layout() {
        for (layout, name) in [
            (PosterLayout::Landscape16x9, "unit-02-ref-poster-16x9.png"),
            (PosterLayout::Portrait3x4, "unit-02-ref-poster-3x4.png"),
        ] {
            assert_eq!(
                export_suggested_filename("unit-02-ref", FileAction::SavePoster, layout),
                name
            );
            assert_eq!(
                export_suggested_filename("unit-02-ref", FileAction::Package, layout),
                "unit-02-ref.matouskin"
            );
        }
    }

    #[::core::prelude::v1::test]
    fn deleting_active_skin_removes_file_and_falls_back_to_saved_default_preference() {
        let root = tempfile_root();
        let config = ThemeConfig {
            preference: ThemePreferenceValue::Dark,
            active_skin: Some("orbit".into()),
        };
        write_theme_config(&root, &config).unwrap();
        let readable = pack(serde_json::json!({
            "schema": "matou-skin/v2", "name": "Orbit", "id": "orbit"
        }));
        install_skin_pack(&root, "orbit", &readable, InstallConflictPolicy::Reject).unwrap();
        let mut manager = matou_native_desktop::skin_engine::SkinManager::new(AppTheme::Light);
        let reply = manager
            .request(&config, WindowAppearance::Light)
            .scan(&root, 1.);
        manager.apply(reply);
        assert_eq!(manager.active().id.as_deref(), Some("orbit"));

        let updated = delete_installed_skin(&root, "orbit").unwrap();
        assert_eq!(updated.preference, config.preference);
        assert_eq!(updated.active_skin, None);
        assert!(!skins_directory(&root).join("orbit.matouskin").exists());
        assert_eq!(read_theme_config(&root).unwrap(), updated);
        let reply = manager
            .request(&updated, WindowAppearance::Light)
            .scan(&root, 1.);
        manager.apply(reply);
        assert_eq!(manager.active().palette, *AppTheme::Dark.palette());
        fs::remove_dir_all(root).unwrap();
    }

    #[::core::prelude::v1::test]
    fn import_modal_auto_brighten_writes_updated_matouskin_and_clears_warning() {
        let root = tempfile_root();
        let original = sample();
        let mut preview = ImportPreview::from_pack(
            parse_and_validate_skin_pack("orbit", &original).unwrap(),
            false,
            1.,
        )
        .unwrap();
        assert!(!preview.pack.audit.contrast_warnings.is_empty());
        preview = preview.brightened(1., InterfaceLocale::English).unwrap();
        assert!(preview.pack.audit.contrast_warnings.is_empty());
        assert_ne!(preview.pack.raw_zip_bytes, original);
        install_skin_pack(
            &root,
            &preview.pack.id,
            &preview.pack.raw_zip_bytes,
            preview.conflict,
        )
        .unwrap();
        let installed = load_installed_skin(&root, "orbit").unwrap();
        assert_eq!(installed.raw_zip_bytes, preview.pack.raw_zip_bytes);
        assert!(installed.audit.contrast_warnings.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[::core::prelude::v1::test]
    fn export_skin_uses_last_validated_in_memory_bytes_even_if_disk_copy_corrupted() {
        let root = tempfile_root();
        let bytes = sample();
        install_skin_pack(&root, "orbit", &bytes, InstallConflictPolicy::Reject).unwrap();
        let skin =
            resolve_custom_skin(load_installed_skin(&root, "orbit").unwrap(), 1, 1.).unwrap();
        fs::write(skins_directory(&root).join("orbit.matouskin"), b"broken").unwrap();
        assert_eq!(
            &*export_bytes(&root, "orbit", Some(&skin), InterfaceLocale::English).unwrap(),
            &bytes
        );
        let builtin = resolve_builtin_skin(AppTheme::Light, 0);
        assert!(export_bytes(&root, "orbit", Some(&builtin), InterfaceLocale::English).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    fn tempfile_root() -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("matou-skin-settings-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        root
    }
}
