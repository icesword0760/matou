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
    Images(Vec<Image>),
    Inspect(PreviewImage),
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
        if paths.is_empty() { return None; }
        // Never reinterpret a failed image decode as consent to send a path.
        let image = |path: &PathBuf| path.extension().and_then(|s| s.to_str()).is_some_and(|s| {
            ["png", "jpg", "jpeg", "webp"].iter().any(|ext| s.eq_ignore_ascii_case(ext))
        });
        if paths.iter().any(image) {
            Some(Intent::Files(paths.to_vec()))
        } else {
            Some(Intent::References(paths.to_vec()))
        }
    }
    /// Only invoke when an in-memory image channel is negotiated. None leaves
    /// text paste (including a copied path) with the existing editor.
    pub fn paste(item: &ClipboardItem) -> Option<Intent> {
        use matou_native_runtime::protocol::DesktopImage;
        let mut remaining = DesktopImage::MAX_BYTES;
        let mut images = Vec::new();
        for entry in item.entries() {
            let ClipboardEntry::Image(image) = entry else { continue };
            // Consume image paste even on refusal: a second text representation
            // must not appear in the editor as a fallback.
            if images.len() == DesktopImage::MAX_COUNT || image.bytes.len() > remaining {
                return Some(Intent::Images(Vec::new()));
            }
            remaining -= image.bytes.len();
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
            .flex()
            .flex_col()
            .min_w_0()
            .gap_1()
            .text_size(px(12.))
            .text_color(rgba(style.text));
        if self.rows.is_empty() {
            return tray;
        }
        if !self.destination.is_empty() {
            tray = tray.child(if locale == InterfaceLocale::English {
                let unit = if self.rows.len() == 1 { "item" } else { "items" };
                format!("To {} · {} {unit}", self.destination, self.rows.len())
            } else {
                format!("发送给 {} · 共 {} 项", self.destination, self.rows.len())
            });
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
        for index in indices {
            let row = &self.rows[index];
            let mut line = div().flex().items_center().gap_1();
            if !row.status.restricted()
                && let Detail::Original { thumbnail: Some(pixels), .. } = &row.detail
            {
                let preview = pixels.clone();
                let handler = handler.clone();
                line = line.child(div().id(("preview-material", index))
                    .cursor_pointer().flex_none().size(px(40.))
                    .child(img(preview.thumb.clone()).size_full().object_fit(ObjectFit::Contain).rounded_md())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        handler(Intent::Inspect(preview.clone()), window, cx)
                    }));
            }
            let caption = div().flex_1().min_w_0();
            line = line.child(if let Detail::Original { bytes, mime, .. } = &row.detail
                && !row.status.restricted()
            {
                let format = mime.strip_prefix("image/").unwrap_or(mime).to_ascii_uppercase();
                let label = if row.name.is_empty() { format.clone() } else { row.name.clone() };
                caption.flex().flex_col()
                    .child(div().truncate().child(label))
                    .child(div().truncate().text_size(px(11.)).text_color(rgba(style.secondary))
                        .child(format!("{} · {format} · {bytes} {}", row.status.label(locale), locale.text("字节", "bytes"))))
            } else if matches!(row.status, Status::Reattach | Status::Changed) {
                caption.whitespace_normal().child(row.caption(locale))
            } else {
                caption.truncate().child(row.caption(locale))
            });
            let button = |label: &'static str, make: fn(String) -> Intent| {
                let id = row.id.clone();
                let handler = handler.clone();
                let hover = style.hover;
                div()
                    .id(SharedString::from(format!("material-{id}-{label}")))
                    .debug_selector(move || format!("material-{index}-{label}"))
                    .flex_none()
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .hover(move |s| s.bg(rgba(hover)))
                    .child(label)
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        handler(make(id.clone()), window, cx)
                    })
            };
            if matches!(row.status, Status::Preview | Status::Expired)
                && index + 1 == self.rows.len()
            {
                line = line.child(button(locale.text("取消", "Cancel"), Intent::Cancel));
            }
            if let Some((label, make)) = row.status.action(locale)
                && (!matches!(row.status, Status::Preview) || index + 1 == self.rows.len())
            {
                line = line.child(button(label, make))
            }
            if !matches!(
                row.status,
                Status::Delivered | Status::Transferring | Status::Preview | Status::Expired
            ) {
                line = line.child(button(locale.text("移除", "Remove"), Intent::Remove))
            }
            let mut card = div()
                .flex()
                .flex_col()
                .p_2()
                .rounded_md()
                .bg(rgba(style.code_bg))
                .child(line);
            if let Some(excerpt) = row.excerpt() {
                // Prefer the actual filesystem spelling. The path passed to the
                // model is JSON-quoted, so a Windows separator would show twice.
                let text = if matches!(row.detail, Detail::Path { .. }) && !row.name.is_empty() {
                    &row.name
                } else {
                    excerpt
                };
                card = card.child(
                    div()
                        .min_w_0()
                        .w_full()
                        .whitespace_normal()
                        .text_color(rgba(style.secondary))
                        .child(text.to_owned()),
                )
            }
            tray = tray.child(card);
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
