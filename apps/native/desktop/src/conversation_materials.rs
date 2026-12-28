//! Local-only composer surface. The card supplies the latest authorized rows,
//! binds callbacks to its draft generation, and routes intents through its owner.
//! Never serialize Intent or keep a previous render after authorization changes.
use crate::conversation_style::ConversationStyle;
use gpui::{prelude::*, *};
use matou_native_core::sessions::InterfaceLocale;
use std::{path::PathBuf, rc::Rc, sync::Arc};

#[cfg(test)]
mod tests;

pub(crate) enum Intent {
    Files(Vec<PathBuf>),
    References(Vec<PathBuf>),
    Mixed {
        images: Vec<PathBuf>,
        references: Vec<PathBuf>,
    },
    Images(Vec<Image>),
    Inspect(PreviewImage),
    OpenFile(PathBuf),
    Remove(String),
    Retry(String),
    Confirm(String),
    Cancel(String),
}
pub(crate) type Handler = Rc<dyn Fn(Intent, &mut Window, &mut App)>;
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Expired,
    Preview,
    Pending,
    Transferring,
    Failed,
    Delivered,
    Unresolved,
    Denied,
    Reattach,
    Changed,
}
type RowAction = (&'static str, fn(String) -> Intent);
impl Status {
    fn action(self, locale: InterfaceLocale) -> Option<RowAction> {
        match self {
            Self::Preview => Some((locale.text("加入草稿", "Add to draft"), Intent::Confirm)),
            Self::Failed => Some((locale.text("重试", "Retry"), Intent::Retry)),
            _ => None,
        }
    }

    fn label(self, locale: InterfaceLocale) -> &'static str {
        match self {
            Self::Expired => locale.text(
                "草稿已改动，请取消后重选",
                "Draft changed. Cancel and select again.",
            ),
            Self::Preview => locale.text("待确认", "Review"),
            Self::Pending => locale.text("待发送", "Pending"),
            Self::Transferring => locale.text("传输中", "Sending"),
            Self::Failed => locale.text("传输失败", "Failed"),
            Self::Unresolved => locale.text("交付结果待核对", "Delivery unconfirmed"),
            Self::Delivered => locale.text("已交付", "Delivered"),
            Self::Denied => locale.text("无权分享，已阻止发送", "Sharing denied"),
            Self::Reattach => locale.text("附件未保存，请重新添加或移除", "Reattach or remove the missing item"),
            Self::Changed => locale.text(
                "材料已失效，请移除后重新附加",
                "Material unavailable. Remove and reattach.",
            ),
        }
    }
    fn restricted(self) -> bool {
        matches!(
            self,
            Self::Expired | Self::Denied | Self::Changed | Self::Reattach | Self::Unresolved
        )
    }
}
#[derive(Clone)]
pub(crate) struct PreviewImage {
    pub thumb: Arc<RenderImage>,
    pub original: matou_native_runtime::protocol::ImagePreview,
}

pub(crate) fn render_pixels(mut pixels: ::image::RgbaImage) -> Arc<RenderImage> {
    // GPUI expects BGRA. Do not change the original attachment.
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new([::image::Frame::new(pixels)]))
}

pub(crate) enum Detail {
    Original { mime: String, bytes: usize, thumbnail: Option<PreviewImage> },
    Path { directory: bool, literal: Option<String> },
    FileExcerpt { text: String },
}
pub(crate) struct Row {
    pub id: String,
    pub name: String,
    pub detail: Detail,
    pub status: Status,
}
impl Row {
    fn caption(&self, locale: InterfaceLocale) -> String {
        if self.status.restricted() {
            return self.status.label(locale).to_owned();
        }
        let amount = match &self.detail {
            Detail::Original { mime, bytes, .. } => {
                format!("{mime} · {bytes} {}", locale.text("字节", "bytes"))
            }
            Detail::Path { directory, .. } => {
                let name = self.name.rsplit(['/', '\\']).next().unwrap_or(&self.name);
                let suffix = if *directory { "/" } else { "" };
                return format!("{name}{suffix} · {}", self.status.label(locale));
            }
            Detail::FileExcerpt { .. } => locale.text("仅发送所选文字", "Selected text only").into(),
        };
        format!("{} · {amount} · {}", self.name, self.status.label(locale))
    }
    fn excerpt(&self) -> Option<&str> {
        match &self.detail {
            Detail::Path { literal, .. } if !self.status.restricted() => {
                Some(literal.as_deref().unwrap_or(&self.name))
            }
            Detail::FileExcerpt { text } if !self.status.restricted() => Some(text),
            _ => None,
        }
    }
}
pub(crate) struct MaterialTray {
    /// Include provider, account and destination card in this authorized label.
    #[allow(dead_code)]
    pub destination: String,
    pub rows: Vec<Row>,
}
impl MaterialTray {
    /// Worker preflight for both picked/dropped originals and clipboard data.
    /// Use the exact bytes of the local selection, never a path pasted as text.
    pub fn valid_image(bytes: &[u8], max_bytes: usize) -> bool {
        matou_native_runtime::conversation::valid_image(bytes, max_bytes)
    }
    /// Background only. Never turn a partially valid batch into a smaller send.
    pub fn prepare(intent: Intent, revision: u64) -> Option<(matou_native_runtime::protocol::MaterialEdit, Vec<PreviewImage>)> {
        use matou_native_runtime::protocol::{DesktopImage, MaterialEdit, MaterialPick};
        let mut left = DesktopImage::MAX_BYTES;
        let mut picks = Vec::new();
        let mut thumbnails = Vec::new();
        let mut add = |(image, pixels): (DesktopImage, ::image::RgbaImage)| {
            left = left.checked_sub(image.len_bytes())?;
            thumbnails.push(PreviewImage {
                thumb: render_pixels(pixels),
                original: image.preview(),
            });
            picks.push(MaterialPick::Image(image.at_revision(revision)));
            Some(())
        };
        match intent {
            Intent::References(paths) if !paths.is_empty() && paths.len() <= 16 => {
                return Some((MaterialEdit::ReferenceFiles { revision, paths }, vec![]));
            }
            Intent::Files(paths) if paths.len() <= DesktopImage::MAX_COUNT => {
                for path in paths { add(DesktopImage::selected_preview(path)?)?; }
            }
            Intent::Images(images) if images.len() <= DesktopImage::MAX_COUNT => {
                for image in images { add(DesktopImage::clipboard_preview(image.bytes)?)?; }
            }
            _ => return None,
        }
        (!picks.is_empty()).then_some((MaterialEdit::Preview(picks), thumbnails))
    }
    pub fn picker_options() -> PathPromptOptions {
        PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        }
    }
    pub fn pick(paths: Vec<PathBuf>) -> Option<Intent> {
        (!paths.is_empty()).then_some(Intent::Files(paths))
    }
    pub fn drop_files(paths: &[PathBuf]) -> Option<Intent> {
        if paths.is_empty() {
            return None;
        }
        let (images, references) = crate::clipboard_materials::split_mixed_paths(paths);
        match (images.is_empty(), references.is_empty()) {
            (false, true) => Some(Intent::Files(images)),
            (true, false) => Some(Intent::References(references)),
            (false, false) => Some(Intent::Mixed { images, references }),
            (true, true) => None,
        }
    }
    /// Only invoke when an in-memory image channel is negotiated. None leaves
    /// text paste (including a copied path) with the existing editor.
    pub fn paste(item: &ClipboardItem) -> Option<Intent> {
        use matou_native_runtime::protocol::DesktopImage;
        let mut images = Vec::new();
        for entry in item.entries() {
            let ClipboardEntry::Image(image) = entry else { continue };
            // Consume image paste even on refusal: a second text representation
            // must not appear in the editor as a fallback.
            if images.len() == DesktopImage::MAX_COUNT
                || image.bytes.len() > DesktopImage::MAX_SOURCE_BYTES
            {
                return Some(Intent::Images(Vec::new()));
            }
            images.push(image.clone());
        }
        (!images.is_empty()).then_some(Intent::Images(images))
    }
    pub fn render(
        &self,
        style: &ConversationStyle,
        handler: Handler,
        locale: InterfaceLocale,
    ) -> Div {
        let mut tray = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(6.))
            .text_size(px(12.))
            .text_color(rgba(style.text));
        if self.rows.is_empty() {
            return tray;
        }

        // Put the pending batch action above existing material on a short card.
        let mut indices: Vec<_> = (0..self.rows.len()).collect();
        if self
            .rows
            .last()
            .is_some_and(|r| matches!(r.status, Status::Preview))
        {
            indices.rotate_right(1);
        }

        let is_dark = ((style.background >> 24) & 0xff) < 0x60;
        let close_bg = if is_dark { 0x2c2c30ff } else { 0xffffffff };
        let close_border = if is_dark { 0xffffff28 } else { 0x0000001e };
        let close_shadow = vec![BoxShadow {
            color: rgba(0x00000022).into(),
            offset: point(px(0.), px(1.)),
            blur_radius: px(4.),
            spread_radius: px(0.),
        }];
        let tile_bg = if is_dark {
            style.code_bg
        } else {
            style.background
        };

        let mut strip = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .pt(px(6.))
            .pr(px(6.))
            .pb(px(10.))
            .border_b_1()
            .border_color(rgba(style.border_l2));

        let mut notice_rows: Vec<(usize, &Row)> = Vec::new();

        for index in indices {
            let row = &self.rows[index];
            let abnormal = matches!(
                row.status,
                Status::Preview
                    | Status::Expired
                    | Status::Failed
                    | Status::Changed
                    | Status::Reattach
                    | Status::Denied
                    | Status::Unresolved
            );
            if abnormal {
                notice_rows.push((index, row));
            }

            let border_color = if abnormal && !matches!(row.status, Status::Preview) {
                0xd97706ff
            } else {
                style.border_l2
            };

            let short_name = row
                .name
                .rsplit(['/', '\\'])
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| match &row.detail {
                    Detail::Original { mime, .. } => mime.strip_prefix("image/").unwrap_or(mime),
                    Detail::Path { .. } => locale.text("文件", "File"),
                    Detail::FileExcerpt { .. } => locale.text("摘录", "Excerpt"),
                })
                .to_owned();

            let tooltip_text = if row.status.restricted() {
                row.status.label(locale).to_owned()
            } else if !row.name.is_empty() {
                row.name.clone()
            } else {
                short_name.clone()
            };

            let can_remove = !matches!(row.status, Status::Delivered | Status::Transferring);
            let remove_badge = can_remove.then(|| {
                let id = row.id.clone();
                let handler = handler.clone();
                let (label, make): (&'static str, fn(String) -> Intent) =
                    if matches!(row.status, Status::Preview | Status::Expired) {
                        (locale.text("取消", "Cancel"), Intent::Cancel)
                    } else {
                        (locale.text("移除", "Remove"), Intent::Remove)
                    };
                let hover = style.hover;
                div()
                    .id(SharedString::from(format!("material-x-{id}")))
                    .debug_selector(move || format!("material-{index}-{label}"))
                    .cursor_pointer()
                    .occlude()
                    .absolute()
                    .top(px(-6.))
                    .right(px(-6.))
                    .size(px(20.))
                    .rounded_full()
                    .bg(rgba(close_bg))
                    .border_1()
                    .border_color(rgba(close_border))
                    .shadow(close_shadow.clone())
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(move |s| s.bg(rgba(hover)))
                    .child(
                        svg()
                            .path("icons/x.svg")
                            .size(px(11.))
                            .text_color(rgba(style.text)),
                    )
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        handler(make(id.clone()), window, cx);
                    })
            });

            // Scheme C: unified 56x56 square rounded tiles for both images and files.
            let body: AnyElement = if !row.status.restricted()
                && let Detail::Original {
                    thumbnail: Some(pixels),
                    ..
                } = &row.detail
            {
                let preview = pixels.clone();
                let handler = handler.clone();
                let tip = tooltip_text.clone();
                div()
                    .id(("preview-material", index))
                    .cursor_pointer()
                    .size(px(56.))
                    .rounded(px(10.))
                    .overflow_hidden()
                    .border_1()
                    .border_color(rgba(border_color))
                    .bg(rgba(style.code_bg))
                    .tooltip(move |w, cx| {
                        gpui_component::tooltip::Tooltip::new(tip.clone()).build(w, cx)
                    })
                    .child(img(preview.thumb.clone()).size_full().object_fit(ObjectFit::Cover))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        handler(Intent::Inspect(preview.clone()), window, cx);
                    })
                    .into_any_element()
            } else {
                let icon_path = match &row.detail {
                    Detail::Path { directory: true, .. } => "icons/folder.svg",
                    Detail::Original { .. } => "icons/photo.svg",
                    _ => "icons/document.svg",
                };
                let open_path = (!row.status.restricted()
                    && matches!(row.detail, Detail::Path { .. })
                    && !row.name.is_empty())
                .then(|| PathBuf::from(&row.name));
                let handler = handler.clone();
                let hover = style.hover;
                let tip = tooltip_text.clone();
                let icon_color = if abnormal && !matches!(row.status, Status::Preview) {
                    0xd97706ff
                } else {
                    style.send_bg
                };
                div()
                    .id(("material-tile", index))
                    .debug_selector(move || format!("material-tile-{index}"))
                    .when(open_path.is_some(), |d| d.cursor_pointer())
                    .size(px(56.))
                    .px(px(5.))
                    .py(px(6.))
                    .rounded(px(10.))
                    .bg(rgba(tile_bg))
                    .border_1()
                    .border_color(rgba(border_color))
                    .hover(move |d| d.bg(rgba(hover)))
                    .tooltip(move |w, cx| {
                        gpui_component::tooltip::Tooltip::new(tip.clone()).build(w, cx)
                    })
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(4.))
                    .child(
                        svg()
                            .path(icon_path)
                            .size(px(18.))
                            .flex_none()
                            .text_color(rgba(icon_color)),
                    )
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .text_center()
                            .text_size(px(10.))
                            .text_color(rgba(style.text))
                            .child(short_name),
                    )
                    .when_some(open_path, |d, path| {
                        d.on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            handler(Intent::OpenFile(path.clone()), window, cx);
                        })
                    })
                    .into_any_element()
            };

            strip = strip.child(
                div()
                    .relative()
                    .flex_none()
                    .child(body)
                    .children(remove_badge),
            );
        }

        tray = tray.child(strip);

        // Surface concise inline action rows ONLY for abnormal or unconfirmed items.
        for (index, row) in notice_rows {
            let button = |label: &'static str, make: fn(String) -> Intent| {
                let id = row.id.clone();
                let handler = handler.clone();
                let hover = style.hover;
                div()
                    .id(SharedString::from(format!("material-bar-{id}-{label}")))
                    .debug_selector(move || format!("material-action-{index}-{label}"))
                    .flex_none()
                    .cursor_pointer()
                    .px(px(7.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .text_size(px(11.))
                    .hover(move |s| s.bg(rgba(hover)))
                    .child(label)
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        handler(make(id.clone()), window, cx);
                    })
            };
            let mut banner = div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(8.))
                .py(px(4.))
                .rounded(px(6.))
                .bg(rgba(style.code_bg))
                .text_size(px(11.5))
                .text_color(rgba(style.secondary))
                .child(div().flex_1().min_w_0().truncate().child(row.caption(locale)));
            if let Some((label, make)) = row.status.action(locale)
                && (!matches!(row.status, Status::Preview) || index + 1 == self.rows.len())
            {
                banner = banner.child(button(label, make));
            }
            if matches!(row.status, Status::Preview | Status::Expired)
                && index + 1 == self.rows.len()
            {
                banner = banner.child(button(locale.text("取消", "Cancel"), Intent::Cancel));
            }
            tray = tray.child(banner);
        }

        tray
    }
    /// Attach to the whole composer, including when the tray is empty.
    pub fn bind_drop(surface: Div, handler: Handler) -> Div {
        surface.on_drop(move |paths: &ExternalPaths, window, cx| {
            if let Some(intent) = Self::drop_files(paths.paths()) {
                cx.stop_propagation();
                handler(intent, window, cx)
            }
        })
    }
}
