//! Directory browsing is view-only. An explicit reference is sent through
//! the normal material pipeline and must be authorized again by the owner.
use super::*;
use crate::{
    conversation_materials::{Intent, render_pixels},
    conversation_style::ConversationStyle,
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

    fn browse_relative(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let seq = events::sequence();
        self.drawer_next(seq, path.to_string_lossy().into_owned());
        let panel = &mut self.composer.files;
        panel.path = path.clone();
        panel.page = None;
        panel.notice = None;
        panel.sequence = seq;
        let root = panel.root.clone();
        let task = cx
            .background_executor()
            .spawn(async move { load_page(&root, &path).unwrap_or(Page::Failure) });
        cx.spawn(async move |this, cx| {
            let page = task.await;
            let _ = this.update(cx, |v, cx| {
                if v.composer.files.sequence == seq && v.drawer_request(DrawerKind::Files,seq) {
                    v.composer.files.page = Some(page);
                    v.composer.drawer.notify(cx);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn project_files(&self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = &self.composer.files;
        let l = self.strip_locale;
        let st = ConversationStyle::resolve(&self.skin);
        let path = p.root.join(&p.path);
        let breadcrumb = p.path.parent().map(Path::to_owned);
        let mut group = div()
            .flex()
            .items_center()
            .flex_none()
            .flex_wrap()
            .gap(px(6.));
        if let Some(parent) = breadcrumb {
            group = group.child(
                Button::new("browse-up")
                    .ghost()
                    .small()
                    .label(l.text("上一级", "Up"))
                    .on_click(
                        cx.listener(move |v, _, _, cx| v.browse_relative(parent.clone(), cx)),
                    ),
            );
        }
        group = group.child(
            Button::new("browse-roots")
                .small()
                .ghost()
                .label(l.text("选择目录", "Folders"))
                .on_click(cx.listener(|v, _, _, cx| {
                    let mut choices = v.project_folders.clone();
                    if let Some(current) = &v.agent_directory {
                        choices.retain(|(_, path)| path != Path::new(current));
                        choices.insert(
                            0,
                            (
                                v.strip_locale.text("当前卡片", "Current card").into(),
                                current.into(),
                            ),
                        );
                    }
                    v.composer.files.sequence = events::sequence();
                    v.drawer_next(v.composer.files.sequence, String::new());
                    v.composer.files.page = Some(Page::Directories(choices));
                    cx.notify();
                })),
        );
        if matches!(
            p.page,
            Some(Page::Folder(..) | Page::Text(..) | Page::Image(_))
        ) {
            let copy = path.to_string_lossy().to_string();
            group = group.child(
                Button::new("file-copy-path")
                    .small()
                    .ghost()
                    .label(l.text("复制路径", "Copy path"))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                        v.composer.files.notice =
                            Some(v.strip_locale.text("已复制路径", "Path copied"));
                        cx.notify();
                    })),
            );
            if let Some((name, editor)) = available_editor() {
                group = group.child(
                    Button::new("file-editor")
                        .small()
                        .ghost()
                        .label(format!("{name} ↗"))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            let p = &v.composer.files;
                            let opened = checked(&p.root, &p.path)
                                .and_then(|path| external(&editor, &path))
                                .and_then(|mut cmd| cmd.spawn().ok());
                            if let Some(mut child) = opened {
                                let _ = std::thread::Builder::new()
                                    .name("editor-wait".into())
                                    .spawn(move || {
                                        let _ = child.wait();
                                    });
                            } else {
                                v.composer.files.notice = Some(
                                    v.strip_locale
                                        .text("无法打开编辑器。", "Could not open editor."),
                                );
                                cx.notify();
                            }
                        })),
                );
            }
        }
        let mut inner = div()
            .id("project-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(3.));
        let row = |n: usize| {
            div()
                .id(("project-file", n)).debug_selector(move || format!("project-file-{n}"))
                .flex_none()
                .cursor_pointer()
                .w_full()
                .py(px(6.))
                .px(px(8.))
                .rounded(px(7.))
                .text_size(px(13.))
                .hover(|r| r.bg(rgba(st.hover)))
        };
        match &p.page {
            None => inner = inner.child(l.text("正在读取…", "Reading…")),
            Some(Page::Directories(choices)) => {
                inner=inner.child(div().text_color(rgba(st.secondary)).child(l.text("仅在本机查看其他目录。不会更改 Agent 的工作目录或授予访问权限。","View other folders locally. This does not change the agent’s workspace or permissions.")));
                for (i, (label, dir)) in choices.iter().enumerate() {
                    let dir = dir.clone();
                    inner = inner.child(
                        row(i)
                            .child(label.clone())
                            .child(
                                div()
                                    .text_color(rgba(st.secondary))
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
                                        if v.composer.files.sequence == sequence && v.drawer_request(DrawerKind::Files,sequence) {
                                            v.open_project_root(Some(path), cx);
                                        }
                                    });
                                }
                            })
                            .detach();
                        })),
                );
            }
            Some(Page::Folder(rows, partial)) => {
                if rows.is_empty() {
                    inner = inner.child(l.text("没有可显示的文件", "No files to show"));
                }
                for (i, (name, directory)) in rows.iter().enumerate() {
                    let relative = p.path.join(name);
                    inner = inner.child(
                        row(i)
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(svg().size(px(15.)).text_color(rgba(st.secondary)).path(
                                if *directory {
                                    "icons/folder.svg"
                                } else {
                                    "icons/document.svg"
                                },
                            ))
                            .child(div().truncate().child(name.clone()))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.browse_relative(relative.clone(), cx)
                            })),
                    );
                }
                if *partial {
                    inner = inner.child(l.text(
                        "目录过大，仅显示前 512 项。",
                        "Showing the first 512 entries.",
                    ));
                }
            }
            Some(Page::Text(text, partial)) => {
                if *partial {
                    inner = inner.child(l.text("只读预览前 128 KiB", "Read-only · First 128 KiB"));
                }
                inner = inner.child(div().debug_selector(|| "project-preview".into()).w_full().min_w_0().text_size(px(13.)).child(
                    crate::conversation_view::replay::selectable_text(
                        format!("preview:{}", p.sequence).into(),
                        text,
                        w,
                        cx,
                    ),
                ));
            }
            Some(Page::Image(image)) => {
                inner = inner.child(
                    img(image.clone())
                        .w_full()
                        .h(px(240.))
                        .object_fit(ObjectFit::Contain),
                )
            }
            Some(Page::Unsupported) => {
                inner = inner.child(l.text("不能预览这种文件。", "No preview for this type."))
            }
            Some(Page::Failure) => {
                inner = inner.child(l.text(
                    "文件已变化或超出所选目录。",
                    "File changed or outside the selected folder.",
                ))
            }
        }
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
                footer = footer.child(
                    Button::new(if references {
                        "file-use-path"
                    } else {
                        "file-use-image"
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
        if !p.local && !matches!(p.page, Some(Page::Directories(_))) {
            footer = footer.child(
                div()
                    .text_color(rgba(st.secondary))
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
            .gap(px(9.))
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .text_color(rgba(st.secondary))
                    .line_height(px(17.))
                    .text_size(px(12.))
                    .child(path.display().to_string()),
            )
            .child(group)
            .children(p.notice)
            .child(inner)
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
