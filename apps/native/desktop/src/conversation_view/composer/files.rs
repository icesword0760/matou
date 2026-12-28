//! Directory browsing is view-only. An explicit reference is sent through
//! the normal material pipeline and must be authorized again by the owner.
use super::*;
use crate::{
    conversation_materials::{Intent, render_pixels},
    right_drawer::DrawerPalette,
};
use gpui_component::{
    Sizable,
    button::{Button, ButtonVariants},
};
use std::{
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};

#[derive(Default)]
pub(super) struct Panel {
    root: PathBuf,
    path: PathBuf,
    local: bool,
    sequence: u64,
    page: Option<Page>,
    notice: Option<&'static str>,
    return_snapshot: Option<FilesReturnSnapshot>,
    pub(super) menu_open: bool,
    menu_button_bounds: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    target_line: Option<usize>,
}

struct FilesReturnSnapshot {
    root: PathBuf,
    path: PathBuf,
    local: bool,
    page: Option<Page>,
}

enum Page {
    Directories(Vec<(String, PathBuf)>),
    Folder(Vec<(String, bool)>, bool),
    Text(String, bool),
    Image(Arc<RenderImage>),
    Unsupported,
    Failure,
}

fn candidate(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !matches!(
        lower.as_str(),
        "." | ".."
            | ".git"
            | ".ssh"
            | ".gnupg"
            | ".aws"
            | ".npmrc"
            | ".netrc"
            | "credentials"
            | "credentials.json"
            | "auth.json"
            | "id_rsa"
            | "id_ed25519"
    ) && !lower.starts_with(".env")
        && !lower.ends_with(".pem")
        && !lower.ends_with(".key")
        && !name.chars().any(char::is_control)
        && !name.contains(['\\', '/', ':'])
}

fn checked(root: &Path, relative: &Path) -> Option<PathBuf> {
    if !root.is_absolute() || !root.is_dir() {
        return None;
    }
    let root = root.canonicalize().ok()?;
    let mut path = root.clone();
    for part in relative.components() {
        let Component::Normal(name) = part else {
            return None;
        };
        if !candidate(name.to_str()?) {
            return None;
        }
        path.push(name);
        if path.symlink_metadata().ok()?.is_symlink() {
            return None;
        }
    }
    (path.canonicalize().ok()? == path && path.starts_with(root)).then_some(path)
}

fn load_page(root: &Path, relative: &Path) -> Option<Page> {
    let path = checked(root, relative)?;
    let metadata = path.symlink_metadata().ok()?;
    if metadata.is_dir() {
        let mut rows = vec![];
        let mut partial = false;
        for entry in path.read_dir().ok()?.flatten() {
            if rows.len() >= 512 {
                partial = true;
                break;
            }
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if !candidate(&name) || !kind.is_dir() && !kind.is_file() {
                continue;
            }
            rows.push((name, kind.is_dir()));
        }
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        return Some(Page::Folder(rows, partial));
    }
    if !metadata.is_file() {
        return None;
    }
    if let Some((_, pixels)) =
        matou_native_runtime::protocol::DesktopImage::selected_preview(path.clone())
    {
        return Some(Page::Image(render_pixels(pixels)));
    }
    let mut bytes = Vec::new();
    let limit = 128 * 1024;
    fs::File::open(path)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let partial = bytes.len() > limit as usize;
    if partial {
        bytes.truncate(limit as usize);
    }
    if bytes.contains(&0) {
        return Some(Page::Unsupported);
    }
    match std::str::from_utf8(&bytes) {
        Ok(s) => Some(Page::Text(s.to_string(), partial)),
        Err(err) if partial && err.error_len().is_none() => Some(Page::Text(
            String::from_utf8(bytes[..err.valid_up_to()].to_owned()).ok()?,
            true,
        )),
        _ => Some(Page::Unsupported),
    }
}

fn available_editor() -> Option<(&'static str, PathBuf)> {
    #[cfg(target_os = "macos")]
    for (name, app) in [
        ("VS Code", "Visual Studio Code.app"),
        ("Cursor", "Cursor.app"),
        ("Zed", "Zed.app"),
    ] {
        let path = PathBuf::from("/Applications").join(app);
        if path.is_dir() {
            return Some((name, path));
        }
    }
    #[cfg(target_os = "windows")]
    for key in ["LocalAppData", "ProgramFiles"] {
        let Some(root) = std::env::var_os(key) else {
            continue;
        };
        let base = if key == "LocalAppData" {
            PathBuf::from(root).join("Programs")
        } else {
            PathBuf::from(root)
        };
        for (name, path) in [
            ("VS Code", base.join("Microsoft VS Code/Code.exe")),
            ("Cursor", base.join("cursor/Cursor.exe")),
        ] {
            if path.is_absolute() && path.is_file() {
                return Some((name, path));
            }
        }
    }
    None
}

fn external(editor: &Path, path: &Path) -> Option<std::process::Command> {
    #[cfg(target_os = "macos")]
    {
        let mut open = std::process::Command::new("/usr/bin/open");
        open.arg("-a").arg(editor).arg(path);
        Some(open)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut open = std::process::Command::new(editor);
        open.arg(path);
        Some(open)
    }
}

impl ConversationView {
    pub(super) fn open_project_root(&mut self, choice: Option<PathBuf>, cx: &mut Context<Self>) {
        let root = self
            .agent_directory
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_default();
        let target = choice.unwrap_or_else(|| root.clone());
        self.composer.files = Panel {
            local: target == root,
            root: target,
            ..Default::default()
        };
        self.browse_relative(PathBuf::new(), cx);
    }

    pub(in crate::conversation_view) fn open_file_in_drawer(
        &mut self,
        root: PathBuf,
        relative: PathBuf,
        line: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.composer.close();
        self.open_drawer(DrawerKind::Files, events::sequence(), String::new(), cx);
        let card_root = self
            .agent_directory
            .as_deref()
            .and_then(|d| Path::new(d).canonicalize().ok());
        let target_root = root.canonicalize().unwrap_or_else(|_| root.clone());
        let local = card_root.as_deref() == Some(target_root.as_path());
        self.composer.files = Panel {
            local,
            root: target_root,
            target_line: line,
            ..Default::default()
        };
        self.browse_relative_keeping_line(relative, cx);
    }

    pub(super) fn toggle_files_menu(&mut self, cx: &mut Context<Self>) {
        self.composer.files.menu_open = !self.composer.files.menu_open;
        self.composer.drawer.notify(cx);
        cx.notify();
    }

    pub(super) fn close_files_menu(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.composer.files.menu_open {
            return false;
        }
        self.composer.files.menu_open = false;
        self.composer.drawer.notify(cx);
        cx.notify();
        true
    }

    fn current_files_target(&self) -> Option<PathBuf> {
        let p = &self.composer.files;
        checked(&p.root, &p.path).or_else(|| {
            let joined = p.root.join(&p.path);
            joined.exists().then_some(joined)
        })
    }

    pub(super) fn files_header_menu_button(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let p = &self.composer.files;
        if matches!(p.page, Some(Page::Directories(_))) || self.current_files_target().is_none() {
            return None;
        }
        let palette = DrawerPalette::for_skin(&self.skin);
        let l = self.strip_locale;
        let trigger_bounds = p.menu_button_bounds.clone();
        Some(
            div()
                .relative()
                .flex_none()
                .child(
                    canvas(
                        move |bounds, _, _| {
                            trigger_bounds.set(Some(bounds));
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
                .child(
                    Button::new("drawer-files-menu")
                        .debug_selector(|| "drawer-files-menu".into())
                        .ghost()
                        .flex_none()
                        .size(px(28.))
                        .p_0()
                        .rounded(px(7.))
                        .when(p.menu_open, |b| b.bg(rgba(palette.accent_soft)))
                        .tooltip(l.text("更多操作", "More actions"))
                        .child(
                            svg()
                                .path("icons/ellipsis.svg")
                                .size(px(15.))
                                .text_color(rgba(palette.secondary)),
                        )
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.toggle_files_menu(cx);
                        })),
                )
                .into_any_element(),
        )
    }

    pub(super) fn files_header_menu_popover(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let p = &self.composer.files;
        if !p.menu_open || matches!(p.page, Some(Page::Directories(_))) {
            return None;
        }
        let target = self.current_files_target()?;
        let palette = DrawerPalette::for_skin(&self.skin);
        let st = crate::conversation_style::ConversationStyle::resolve(&self.skin);
        let l = self.strip_locale;
        let reveal_target = target.clone();
        let open_target = target.clone();
        let copy_str = target.to_string_lossy().into_owned();
        let editor = available_editor();

        let item = |id: &'static str, icon: &'static str, label: String| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(8.))
                .h(px(30.))
                .px(px(10.))
                .rounded(px(6.))
                .text_size(px(12.5))
                .text_color(rgba(palette.text))
                .hover(|d| d.bg(rgba(palette.accent_soft)))
                .child(
                    svg()
                        .path(icon)
                        .size(px(13.5))
                        .flex_none()
                        .text_color(rgba(palette.secondary)),
                )
                .child(div().flex_1().min_w_0().truncate().child(label))
        };

        let trigger_bounds = p.menu_button_bounds.clone();
        let mut menu = div()
            .id("drawer-files-menu-popover")
            .debug_selector(|| "drawer-files-menu-popover".into())
            .occlude()
            .absolute()
            .top(px(46.))
            .right(px(12.))
            .w(px(210.))
            .p(px(5.))
            .rounded(px(10.))
            .bg(rgba(st.background))
            .border_1()
            .border_color(rgba(palette.border))
            .shadow(st.soft_shadow())
            .flex()
            .flex_col()
            .gap(px(2.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(move |v, e: &MouseDownEvent, _, cx| {
                if trigger_bounds
                    .get()
                    .is_some_and(|bounds| bounds.contains(&e.position))
                {
                    return;
                }
                v.close_files_menu(cx);
            }))
            .child(
                item(
                    "drawer-files-reveal-path",
                    "icons/folder.svg",
                    l.text("打开文件所在路径", "Reveal in file manager").to_owned(),
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.close_files_menu(cx);
                    cx.reveal_path(&reveal_target);
                })),
            )
            .child(
                item(
                    "drawer-files-open-system",
                    "icons/panel-right-open.svg",
                    l.text("用系统默认应用打开", "Open with default app").to_owned(),
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.close_files_menu(cx);
                    cx.open_with_system(&open_target);
                })),
            )
            .child(
                item(
                    "drawer-files-copy-path",
                    "icons/copy.svg",
                    l.text("复制完整路径", "Copy full path").to_owned(),
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_str.clone()));
                    v.composer.files.notice =
                        Some(v.strip_locale.text("已复制路径", "Path copied"));
                    v.close_files_menu(cx);
                })),
            );

        if let Some((name, editor_path)) = editor {
            let label = match l {
                InterfaceLocale::Chinese => format!("在 {name} 中打开"),
                InterfaceLocale::English => format!("Open in {name}"),
            };
            menu = menu.child(
                item("drawer-files-open-editor", "icons/pencil.svg", label).on_click(
                    cx.listener(move |v, _, _, cx| {
                        v.close_files_menu(cx);
                        v.open_files_editor(&editor_path, cx);
                    }),
                ),
            );
        }

        Some(menu.into_any_element())
    }

    fn browse_relative(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.composer.files.target_line = None;
        self.browse_relative_keeping_line(path, cx);
    }

    fn browse_relative_keeping_line(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let seq = events::sequence();
        self.drawer_next(seq, path.to_string_lossy().into_owned());
        let panel = &mut self.composer.files;
        panel.path = path.clone();
        panel.page = None;
        panel.notice = None;
        panel.menu_open = false;
        panel.sequence = seq;
        let root = panel.root.clone();
        let task = cx
            .background_executor()
            .spawn(async move { load_page(&root, &path).unwrap_or(Page::Failure) });
        cx.spawn(async move |this, cx| {
            let page = task.await;
            let _ = this.update(cx, |v, cx| {
                if v.composer.files.sequence == seq && v.drawer_request(DrawerKind::Files, seq) {
                    v.composer.files.page = Some(page);
                    v.composer.drawer.notify(cx);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Enter only once: repeated activation must never replace the original page.
    pub(super) fn enter_files_directories(&mut self, cx: &mut Context<Self>) {
        let panel = &mut self.composer.files;
        if matches!(panel.page, Some(Page::Directories(_))) {
            return;
        }
        panel.return_snapshot = Some(FilesReturnSnapshot {
            root: panel.root.clone(),
            path: panel.path.clone(),
            local: panel.local,
            page: panel.page.take(),
        });
        let mut choices = self.project_folders.clone();
        if let Some(current) = &self.agent_directory {
            choices.retain(|(_, path)| path != Path::new(current));
            choices.insert(
                0,
                (
                    self.strip_locale.text("当前卡片", "Current card").into(),
                    current.into(),
                ),
            );
        }
        let sequence = events::sequence();
        self.composer.files.sequence = sequence;
        self.composer.files.page = Some(Page::Directories(choices));
        self.composer.files.notice = None;
        self.drawer_next(sequence, String::new());
        self.composer.drawer.notify(cx);
        cx.notify();
    }

    /// Both the back button and Escape revoke picker callbacks before restoring.
    pub(super) fn exit_files_directories(&mut self, cx: &mut Context<Self>) -> bool {
        if !matches!(self.composer.files.page, Some(Page::Directories(_))) {
            return false;
        }
        let Some(snapshot) = self.composer.files.return_snapshot.take() else {
            return false;
        };
        let sequence = events::sequence();
        self.drawer_next(sequence, snapshot.path.to_string_lossy().into_owned());
        let panel = &mut self.composer.files;
        panel.sequence = sequence;
        panel.root = snapshot.root;
        panel.path = snapshot.path;
        panel.local = snapshot.local;
        panel.page = snapshot.page;
        panel.notice = None;
        if panel.page.is_none() {
            // The original read was invalidated on entry; start a new one.
            let path = panel.path.clone();
            self.browse_relative(path, cx);
        }
        self.composer.drawer.notify(cx);
        cx.notify();
        true
    }

    fn select_files_directory(&mut self, sequence: u64, path: PathBuf, cx: &mut Context<Self>) {
        if self.composer.files.sequence == sequence
            && self.drawer_request(DrawerKind::Files, sequence)
            && matches!(self.composer.files.page, Some(Page::Directories(_)))
        {
            self.open_project_root(Some(path), cx);
        }
    }

    fn open_files_editor(&mut self, editor: &Path, cx: &mut Context<Self>) {
        let p = &self.composer.files;
        let opened = checked(&p.root, &p.path)
            .and_then(|path| external(editor, &path))
            .and_then(|mut cmd| cmd.spawn().ok());
        if let Some(mut child) = opened {
            let _ = std::thread::Builder::new()
                .name("editor-wait".into())
                .spawn(move || {
                    let _ = child.wait();
                });
        } else {
            self.composer.files.notice = Some(
                self.strip_locale
                    .text("无法打开编辑器。", "Could not open editor."),
            );
            cx.notify();
        }
    }

    pub(super) fn project_files(&self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = &self.composer.files;
        let l = self.strip_locale;
        let palette = DrawerPalette::for_skin(&self.skin);
        let path = p.root.join(&p.path);
        let selecting = matches!(p.page, Some(Page::Directories(_)));
        let tool = |id: &'static str, icon: &'static str, label: &'static str| {
            Button::new(id)
                .debug_selector(move || id.into())
                .ghost()
                .small()
                .w(px(26.))
                .h(px(26.))
                .icon(gpui_component::Icon::default().path(icon).size(px(13.5)))
                .tooltip(label)
        };
        let mut crumbs = div()
            .id("files-breadcrumbs")
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .flex()
            .items_center()
            .gap(px(4.))
            .text_size(px(12.));
        let root_name = p
            .root
            .file_name()
            .unwrap_or(p.root.as_os_str())
            .to_string_lossy()
            .into_owned();
        crumbs = crumbs.child(
            div()
                .id("files-root")
                .flex_none()
                .cursor_pointer()
                .text_color(rgba(palette.secondary))
                .child(if root_name.is_empty() {
                    l.text("项目", "Project").to_owned()
                } else {
                    root_name
                })
                .on_click(cx.listener(|v, _, _, cx| v.browse_relative(PathBuf::new(), cx))),
        );
        let mut relative = PathBuf::new();
        for (n, component) in p.path.components().enumerate() {
            relative.push(component);
            let target = relative.clone();
            crumbs = crumbs
                .child(
                    div()
                        .flex_none()
                        .text_color(rgba(palette.secondary))
                        .child("/"),
                )
                .child(
                    div()
                        .id(("files-crumb", n))
                        .flex_none()
                        .cursor_pointer()
                        .text_color(rgba(if target == p.path {
                            palette.text
                        } else {
                            palette.secondary
                        }))
                        .child(component.as_os_str().to_string_lossy().into_owned())
                        .on_click(
                            cx.listener(move |v, _, _, cx| v.browse_relative(target.clone(), cx)),
                        ),
                );
        }
        let mut tools = div().flex_none().flex().items_center().gap(px(2.));
        if !selecting {
            if let Some(parent) = p.path.parent().map(Path::to_owned) {
                tools = tools.child(
                    tool("browse-up", "icons/arrow-up.svg", l.text("上一级", "Up")).on_click(
                        cx.listener(move |v, _, _, cx| v.browse_relative(parent.clone(), cx)),
                    ),
                );
            }
            tools = tools.child(
                tool(
                    "browse-roots",
                    "icons/folder-input.svg",
                    l.text("选择目录", "Folders"),
                )
                .on_click(cx.listener(|v, _, _, cx| v.enter_files_directories(cx))),
            );
            let copy = path.to_string_lossy().into_owned();
            tools = tools.child(
                tool(
                    "file-copy-path",
                    "icons/copy.svg",
                    l.text("复制路径", "Copy path"),
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                    v.composer.files.notice =
                        Some(v.strip_locale.text("已复制路径", "Path copied"));
                    cx.notify();
                })),
            );
            if let Some((name, editor)) = available_editor() {
                tools = tools.child(
                    tool("file-editor", "icons/panel-right-open.svg", name)
                        .on_click(cx.listener(move |v, _, _, cx| v.open_files_editor(&editor, cx))),
                );
            }
        }
        let toolbar = div()
            .h(px(38.))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .border_b_1()
            .border_color(rgba(palette.border))
            .when(selecting, |d| {
                d.child(
                    Button::new("files-dirs-back")
                        .debug_selector(|| "files-dirs-back".into())
                        .small()
                        .ghost()
                        .label(l.text("‹ 返回", "‹ Back"))
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.exit_files_directories(cx);
                        })),
                )
            })
            .when(!selecting, |d| d.child(crumbs))
            .child(tools);
        let mut inner = div()
            .id("project-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(10.))
            .flex()
            .flex_col()
            .gap(px(2.));
        let row = |n: usize| {
            div()
                .id(("project-file", n))
                .debug_selector(move || format!("project-file-{n}"))
                .flex_none()
                .cursor_pointer()
                .w_full()
                .min_h(px(30.))
                .px(px(8.))
                .rounded(px(7.))
                .text_size(px(12.5))
                .text_color(rgba(palette.text))
                .hover(|r| r.bg(rgba(palette.accent_soft)))
        };
        let empty = |text: &'static str| {
            div()
                .flex_1()
                .min_h(px(100.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .p(px(16.))
                .text_size(px(12.))
                .text_color(rgba(palette.secondary))
                .child(text)
        };
        match &p.page {
            None => inner = inner.child(empty(l.text("正在读取…", "Reading…"))),
            Some(Page::Directories(choices)) => {
                inner = inner.child(div().rounded(px(8.)).p(px(10.)).mb(px(6.))
                    .bg(rgba(palette.accent_soft)).text_size(px(12.)).text_color(rgba(palette.secondary))
                    .child(l.text("仅在本机查看其他目录。不会更改 Agent 的工作目录或授予访问权限。", "View folders locally. The agent’s workspace and permissions stay unchanged.")));
                for (i, (label, dir)) in choices.iter().enumerate() {
                    let dir = dir.clone();
                    inner = inner.child(
                        row(i)
                            .py(px(7.))
                            .child(div().child(label.clone()))
                            .child(
                                div()
                                    .text_color(rgba(palette.secondary))
                                    .text_size(px(11.))
                                    .child(dir.display().to_string()),
                            )
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.open_project_root(Some(dir.clone()), cx)
                            })),
                    );
                }
                inner = inner.child(
                    Button::new("select-other-reference")
                        .small()
                        .ghost()
                        .label(l.text("临时查看其他目录…", "View another folder…"))
                        .on_click(cx.listener(|v, _, _, cx| {
                            let picker = cx.prompt_for_paths(PathPromptOptions {
                                files: false,
                                directories: true,
                                multiple: false,
                                prompt: None,
                            });
                            let sequence = v.composer.files.sequence;
                            cx.spawn(async move |this, cx| {
                                if let Ok(Ok(Some(mut paths))) = picker.await
                                    && let Some(path) = paths.pop()
                                {
                                    let _ = this.update(cx, |v, cx| {
                                        v.select_files_directory(sequence, path, cx);
                                    });
                                }
                            })
                            .detach();
                        })),
                );
            }
            Some(Page::Folder(rows, partial)) => {
                if rows.is_empty() {
                    inner = inner.child(empty(l.text("没有可显示的文件", "No files to show")));
                }
                for (i, (name, directory)) in rows.iter().enumerate() {
                    let relative = p.path.join(name);
                    inner = inner.child(
                        row(i)
                            .h(px(30.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                svg()
                                    .size(px(14.))
                                    .flex_none()
                                    .text_color(rgba(if *directory {
                                        palette.accent
                                    } else {
                                        palette.secondary
                                    }))
                                    .path(if *directory {
                                        "icons/folder.svg"
                                    } else {
                                        "icons/document.svg"
                                    }),
                            )
                            .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.browse_relative(relative.clone(), cx)
                            })),
                    );
                }
                if *partial {
                    inner = inner.child(
                        div()
                            .p(px(8.))
                            .rounded(px(7.))
                            .bg(rgba(palette.warning_bg))
                            .text_color(rgba(palette.warning_text))
                            .text_size(px(12.))
                            .child(l.text(
                                "目录过大，仅显示前 512 项。",
                                "Showing the first 512 entries.",
                            )),
                    );
                }
            }
            Some(Page::Text(text, partial)) => {
                let name = p
                    .path
                    .file_name()
                    .unwrap_or(p.path.as_os_str())
                    .to_string_lossy()
                    .into_owned();
                inner = inner.child(
                    div()
                        .flex_none()
                        .rounded(px(10.))
                        .bg(rgba(palette.muted_bg))
                        .border_1()
                        .border_color(rgba(palette.border))
                        .overflow_hidden()
                        .child(
                            div()
                                .min_h(px(36.))
                                .px(px(10.))
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.))
                                .border_b_1()
                                .border_color(rgba(palette.border))
                                .text_size(px(12.))
                                .child(name)
                                .when_some(p.target_line, |d, line| {
                                    let badge = match l {
                                        InterfaceLocale::Chinese => format!("第 {line} 行"),
                                        InterfaceLocale::English => format!("Line {line}"),
                                    };
                                    d.child(
                                        div()
                                            .rounded(px(5.))
                                            .px(px(6.))
                                            .py(px(2.))
                                            .bg(rgba(palette.accent_soft))
                                            .text_color(rgba(palette.accent))
                                            .text_size(px(10.))
                                            .child(badge),
                                    )
                                })
                                .when(*partial, |d| {
                                    d.child(
                                        div()
                                            .rounded(px(5.))
                                            .px(px(6.))
                                            .py(px(2.))
                                            .bg(rgba(palette.warning_bg))
                                            .text_color(rgba(palette.warning_text))
                                            .text_size(px(10.))
                                            .child(l.text(
                                                "只读预览前 128 KiB",
                                                "Read-only · First 128 KiB",
                                            )),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .debug_selector(|| "project-preview".into())
                                .w_full()
                                .min_w_0()
                                .p(px(10.))
                                .text_size(px(13.))
                                .child(crate::conversation_view::replay::selectable_text(
                                    format!("preview:{}", p.sequence).into(),
                                    text,
                                    w,
                                    cx,
                                )),
                        ),
                );
            }
            Some(Page::Image(image)) => {
                inner = inner.child(
                    div()
                        .flex_none()
                        .rounded(px(10.))
                        .bg(rgba(palette.muted_bg))
                        .border_1()
                        .border_color(rgba(palette.border))
                        .overflow_hidden()
                        .child(
                            img(image.clone())
                                .w_full()
                                .h(px(240.))
                                .object_fit(ObjectFit::Contain),
                        ),
                );
            }
            Some(Page::Unsupported) => {
                let mut state =
                    empty(l.text("暂不支持预览此类文件", "No preview for this file type")).child(
                        svg()
                            .path("icons/document.svg")
                            .size(px(28.))
                            .text_color(rgba(palette.secondary)),
                    );
                if let Some((name, editor)) = available_editor() {
                    state = state.child(
                        Button::new("file-open-unsupported")
                            .small()
                            .ghost()
                            .label(format!("{name} ↗"))
                            .on_click(
                                cx.listener(move |v, _, _, cx| v.open_files_editor(&editor, cx)),
                            ),
                    );
                }
                inner = inner.child(state);
            }
            Some(Page::Failure) => {
                let mut state = empty(l.text(
                    "文件已变化或超出所选目录。",
                    "File changed or outside the selected folder.",
                ));
                if let Some(parent) = p.path.parent().map(Path::to_owned) {
                    state = state.child(
                        Button::new("file-failure-up")
                            .small()
                            .ghost()
                            .label(l.text("返回上一级", "Back to parent"))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.browse_relative(parent.clone(), cx)
                            })),
                    );
                } else {
                    state = state
                        .child(
                            Button::new("file-retry")
                                .debug_selector(|| "file-retry".into())
                                .small()
                                .ghost()
                                .label(l.text("重试", "Retry"))
                                .on_click(
                                    cx.listener(|v, _, _, cx| {
                                        v.browse_relative(PathBuf::new(), cx)
                                    }),
                                ),
                        )
                        .child(
                            Button::new("file-choose-folder")
                                .debug_selector(|| "file-choose-folder".into())
                                .small()
                                .ghost()
                                .label(l.text("选择其他目录", "Choose another folder"))
                                .on_click(cx.listener(|v, _, _, cx| v.enter_files_directories(cx))),
                        );
                }
                inner = inner.child(state);
            }
        }
        let mut show_footer = false;
        let mut footer = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.));
        if p.local
            && !p.path.as_os_str().is_empty()
            && matches!(
                p.page,
                Some(Page::Folder(..) | Page::Text(..) | Page::Image(_))
            )
        {
            let image = matches!(p.page, Some(Page::Image(_)));
            for references in [true, false] {
                if !self.composer.allows_files(references) || (!references && !image) {
                    continue;
                }
                let file = path.clone();
                show_footer = true;
                footer = footer.child(
                    Button::new(if references {
                        "file-use-path"
                    } else {
                        "file-use-image"
                    })
                    .debug_selector(move || {
                        if references {
                            "file-use-path".into()
                        } else {
                            "file-use-image".into()
                        }
                    })
                    .small()
                    .primary()
                    .label(if references {
                        l.text("引用路径", "Attach path")
                    } else {
                        l.text("添加图片", "Attach image")
                    })
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.dismiss_drawer(cx);
                        w.focus(&v.input.focus);
                        if references {
                            v.prepare_files(Intent::References(vec![file.clone()]), cx);
                        } else {
                            v.prepare_files(Intent::Files(vec![file.clone()]), cx);
                        }
                    })),
                );
            }
        }
        if !p.local && !selecting {
            show_footer = true;
            footer = footer.child(
                div()
                    .text_color(rgba(palette.secondary))
                    .text_size(px(12.))
                    .child(l.text(
                        "外部目录仅本机预览，可手动复制路径。",
                        "Local preview only. Copy the external path if needed.",
                    )),
            );
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .text_color(rgba(palette.text))
            .child(toolbar)
            .children(p.notice.map(|notice| {
                div()
                    .px(px(12.))
                    .py(px(6.))
                    .text_size(px(12.))
                    .text_color(rgba(palette.secondary))
                    .child(notice)
            }))
            .child(inner)
            .when(show_footer, |d| {
                d.child(
                    footer
                        .p(px(10.))
                        .border_t_1()
                        .border_color(rgba(palette.border)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};

    #[::core::prelude::v1::test]
    fn directory_back_preserves_loaded_pages_and_rejects_late_system_picker() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx)
        });
        let image = render_pixels(::image::RgbaImage::new(1, 1));
        for (local, page) in [
            (true, Page::Folder(vec![("child".into(), true)], true)),
            (true, Page::Text("keep preview".into(), true)),
            (false, Page::Image(image.clone())),
            (false, Page::Failure),
            (true, Page::Unsupported),
        ] {
            host.update(&mut cx, |v, _, cx| {
                let root = PathBuf::from("/original-root");
                let path = PathBuf::from("original-path");
                let kind = std::mem::discriminant(&page);
                v.open_drawer(DrawerKind::Files, events::sequence(), String::new(), cx);
                v.composer.files = Panel {
                    root: root.clone(),
                    path: path.clone(),
                    local,
                    page: Some(page),
                    ..Default::default()
                };
                v.enter_files_directories(cx);
                let picker_sequence = v.composer.files.sequence;
                let picker_token = v.drawer_token().unwrap();
                v.enter_files_directories(cx);
                assert_eq!(v.composer.files.sequence, picker_sequence);
                assert!(v.exit_files_directories(cx));
                assert!(!v.drawer_accepts(&picker_token));
                assert_ne!(v.composer.files.sequence, picker_sequence);
                assert_eq!(v.composer.files.root, root);
                assert_eq!(v.composer.files.path, path);
                assert_eq!(v.composer.files.local, local);
                assert_eq!(
                    std::mem::discriminant(v.composer.files.page.as_ref().unwrap()),
                    kind
                );
                match v.composer.files.page.as_ref().unwrap() {
                    Page::Folder(rows, partial) => {
                        assert_eq!(rows[0].0, "child");
                        assert!(partial);
                    }
                    Page::Text(text, partial) => {
                        assert_eq!(text, "keep preview");
                        assert!(partial);
                    }
                    Page::Image(actual) => assert!(Arc::ptr_eq(actual, &image)),
                    Page::Failure | Page::Unsupported => {}
                    Page::Directories(_) => panic!("selector replaced saved page"),
                }
                v.select_files_directory(picker_sequence, PathBuf::from("/late-choice"), cx);
                assert_eq!(v.composer.files.root, root);
                assert!(!v.exit_files_directories(cx));
            })
            .unwrap();
        }
    }

    #[::core::prelude::v1::test]
    fn directory_back_restarts_invalidated_read_and_picker_recomputes_locality() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("readme.txt"), "preview").unwrap();
        let outside = tempfile::tempdir().unwrap();
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx)
        });
        host.update(&mut cx, |v, _, cx| {
            v.agent_directory = Some(root.path().to_string_lossy().into_owned());
            v.open_project_browser(cx);
            assert!(v.composer.files.page.is_none());
            let reading = v.composer.files.sequence;
            v.enter_files_directories(cx);
            assert!(v.exit_files_directories(cx));
            assert_ne!(v.composer.files.sequence, reading);
            assert_eq!(
                v.drawer_token().unwrap().request_id,
                v.composer.files.sequence
            );
        })
        .unwrap();
        cx.run_until_parked();
        host.update(&mut cx, |v, _, cx| {
            assert!(matches!(
                v.composer.files.page,
                Some(Page::Folder(_, false))
            ));
            v.enter_files_directories(cx);
            let sequence = v.composer.files.sequence;
            v.select_files_directory(sequence, outside.path().into(), cx);
            assert_eq!(v.composer.files.root, outside.path());
            assert!(!v.composer.files.local);
            assert!(v.composer.files.return_snapshot.is_none());
        })
        .unwrap();
        cx.run_until_parked();
    }

    #[::core::prelude::v1::test]
    fn local_files_never_follow_replaced_or_foreign_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::write(root.join("demo.txt"), "中文预览").unwrap();
        assert!(
            matches!(load_page(&root,Path::new("demo.txt")),Some(Page::Text(s,false)) if s=="中文预览")
        );
        for path in [
            "../demo.txt",
            ".env",
            "credentials.json",
            ".git/config",
            "/etc/hosts",
        ] {
            assert!(load_page(&root, Path::new(path)).is_none());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("demo.txt"), root.join("alias.txt")).unwrap();
            assert!(load_page(&root, Path::new("alias.txt")).is_none());
        }
    }
}
