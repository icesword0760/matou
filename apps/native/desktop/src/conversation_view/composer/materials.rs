use super::*;
use crate::conversation_materials::{
    Detail, Handler, Intent, MaterialTray, PreviewImage, Row, Status as RowStatus,
};
use matou_native_runtime::protocol::{MaterialEdit, MaterialRequest, MaterialView};
use std::rc::Rc;
use std::collections::VecDeque;
use matou_native_runtime::protocol::SentImages;

// Acceptance and the associated provider message can arrive in either
// order. Keep only this mounted owner's immutable previews.
#[derive(Default)]
pub(super) struct SentPreviews {
    images: VecDeque<(String, PreviewImage)>,
    links: VecDeque<SentImages>,
}

impl SentPreviews {
    const LIMIT: usize = 16;

    pub(super) fn accept(&mut self, previews: Thumbnails) {
        self.images.extend(previews.items);
        while self.images.len() > Self::LIMIT {
            self.images.pop_front();
        }
    }

    pub(super) fn bind(&mut self, link: SentImages) {
        if link.message.is_empty() || link.positions.is_empty()
            || link.positions.len() > Self::LIMIT
            || self.links.iter().any(|old| old.generation == link.generation && old.message == link.message)
        {
            return;
        }
        self.links.push_back(link);
        if self.links.len() > Self::LIMIT {
            self.links.pop_front();
        }
    }

    fn content(&self, generation: u64, message: &str, text: &str) -> Option<(String, Vec<PreviewImage>)> {
        let link = self.links.iter().find(|l| l.generation == generation && l.message == message)?;
        let body = crate::conversation_view::photo_body(text, link.positions.iter().map(|(_, offset)| *offset))?;
        let mut images = Vec::new();
        for (id, _) in &link.positions {
            let (_, image) = self.images.iter().find(|(key, _)| key == id)?;
            images.push(image.clone());
        }
        Some((body, images))
    }
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn sent_images_require_message_identity_and_preserve_literal_markers() {
    let mut previews = SentPreviews::default();
    let mut tray = Thumbnails::default();
    let mut data = std::io::Cursor::new(Vec::new());
    ::image::DynamicImage::new_rgb8(2, 3).write_to(&mut data, ::image::ImageFormat::Png).unwrap();
    let image = MaterialTray::prepare(Intent::Images(vec![Image::from_bytes(
        ImageFormat::Png, data.into_inner()
    )]), 0).unwrap().1.pop().unwrap();
    tray.items.insert("actual".into(), image);
    let message = "保留[图片]和[图片]结尾";
    previews.bind(SentImages { generation: 4, message: "native".into(),
        positions: vec![("actual".into(), "保留[图片]和".len())] });
    assert!(previews.content(4, "native", message).is_none());
    previews.accept(tray);
    assert!(previews.content(3, "native", message).is_none());
    assert!(previews.content(4, "other", message).is_none());
    assert!(previews.content(4, "native", "文字变了").is_none());
    let (body, images) = previews.content(4, "native", message).unwrap();
    assert_eq!(body, "保留[图片]和结尾");
    assert_eq!(images.len(), 1);
}

impl ConversationView {
    pub(in crate::conversation_view) fn sent_content(
        &self, generation: u64, message: &str, text: &str,
    ) -> Option<(String, Vec<PreviewImage>)> {
        self.composer.sent_images.content(generation, message, text)
    }
}

// Text edits advance the draft version without changing the attachment owner.
// Keep the bytes only in memory until the latest text has been acknowledged.
pub(super) struct FilePreparation {
    references: bool,
    id: u64,
    owner: FileOwner,
    revision: u64,
    editor: EntityId,
    generation: String,
    tray: u64,
    preview: Option<(MaterialEdit, Vec<PreviewImage>)>,
}

// A preview contains just the new batch. A confirmed view contains every
// remaining item. Match by item identity, never by name, path or list position
// after an edit. Losing the card or its grant discards all local pixels.
#[derive(Default)]
pub(super) struct Thumbnails {
    pub(super) pending: Vec<PreviewImage>,
    items: std::collections::HashMap<String, PreviewImage>,
}
impl Thumbnails {
    fn reconcile(&mut self, view: &MaterialView) {
        let batch = std::mem::take(&mut self.pending);
        if view.blocked {
            self.items.clear();
        } else if !view.preview {
            self.items.retain(|id, _| view.rows.iter().any(|r| r.image_id.as_ref() == Some(id)));
        } else if !batch.is_empty() && batch.len() == view.rows.len()
            && view.rows.iter().all(|r| r.image_id.is_some())
        {
            self.items.extend(view.rows.iter().filter_map(|r| r.image_id.clone()).zip(batch));
        }
    }
}

struct FileOwner {
    card: Option<String>,
    connection: u64,
    scope: u64,
}

impl FileOwner {
    fn matches(&self, composer: &Composer) -> bool {
        self.card == composer.card && composer.catalog.as_ref().is_some_and(|c| {
            c.connection == self.connection && c.scope == self.scope
        })
    }
}

impl ConversationView {
    pub(super) fn material_request(&mut self, edit: MaterialEdit, cx: &mut Context<Self>) {
        let (Some(catalog), Some(d)) = (&self.composer.catalog, &self.input.authority) else {
            return;
        };
        if self.input.draft.read(cx).text != d.text
            || self.composer.material_pending.is_some()
            || self.input.composing(cx)
            || self.composer.submitted.is_some()
            || self.composer.pending.is_some()
        {
            return;
        }
        let request_id = events::sequence();
        let request = MaterialRequest {
            request_id,
            scope: catalog.scope,
            generation: d.generation.clone(),
            version: d.version,
            edit,
        };
        if self
            .composer
            .dispatch(self.strip_locale, ComposerRequest::EditMaterial(request))
        {
            self.composer.material_pending = Some(request_id);
        } else {
            self.composer.feedback = Some(
                self.strip_locale
                    .text(
                        "材料未确认，草稿已保留",
                        "Materials unconfirmed. Draft kept.",
                    )
                    .into(),
            );
        }
        cx.notify();
    }
    fn material_handler(&self, cx: &mut Context<Self>) -> Handler {
        let weak = cx.weak_entity();
        let material_view = self.composer.material_view;
        let revision = self.composer.catalog.as_ref().map(|c| c.revision);
        let scope = self
            .composer
            .catalog
            .as_ref()
            .map(|c| (c.connection, c.scope));
        let draft = self.input.authority.as_ref().map(|d| (d.generation.clone(), self.input.draft.entity_id()));
        Rc::new(move |intent, window, cx| {
            let _ = weak.update(cx, |view, cx| {
                if view
                    .composer
                    .catalog
                    .as_ref()
                    .map(|c| (c.connection, c.scope))
                    != scope
                    || view.composer.material_view != material_view
                    || matches!(
                        &intent,
                        Intent::Files(_)
                            | Intent::Images(_)
                            | Intent::References(_)
                            | Intent::Mixed { .. }
                    )
                        && (view.composer.catalog.as_ref().map(|c| c.revision) != revision
                            || view
                                .input
                                .authority
                                .as_ref()
                                .map(|d| (d.generation.clone(), view.input.draft.entity_id()))
                                != draft)
                {
                    return;
                }
                let edit = match intent {
                    Intent::Inspect(image) => {
                        view.inspect_image(image, window, cx);
                        return;
                    }
                    Intent::OpenFile(path) => {
                        view.open_markdown_link(&path.to_string_lossy(), window, cx);
                        return;
                    }
                    intent @ (Intent::Files(_)
                    | Intent::Images(_)
                    | Intent::References(_)
                    | Intent::Mixed { .. }) => {
                        view.prepare_material_intent(intent, cx);
                        return;
                    }
                    Intent::Cancel(id) => MaterialEdit::Cancel(id),
                    Intent::Confirm(id) => MaterialEdit::Confirm(id),
                    Intent::Remove(id) => MaterialEdit::Remove(id),
                    Intent::Retry(_) => MaterialEdit::Recheck,
                };
                view.material_request(edit, cx);
            });
        })
    }
    pub(super) fn prepare_material_intent(&mut self, intent: Intent, cx: &mut Context<Self>) {
        match intent {
            Intent::Mixed { images, references } => {
                if !self.composer.images_enabled() {
                    let mut all = images;
                    all.extend(references);
                    self.prepare_files(Intent::References(all), cx);
                } else {
                    if self.composer.allows_files(true) && !references.is_empty() {
                        self.composer.queued_material_refs = Some(references);
                    }
                    self.prepare_files(Intent::Files(images), cx);
                }
            }
            Intent::Files(paths) if !self.composer.images_enabled() => {
                self.prepare_files(Intent::References(paths), cx);
            }
            other => self.prepare_files(other, cx),
        }
    }
    pub(crate) fn paste_material_image(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let m = &event.keystroke.modifiers;
        let shortcut = if cfg!(target_os = "macos") { m.platform } else { m.control };
        if event.keystroke.key != "v" || !shortcut || self.input.composing(cx) {
            return false;
        }
        let Some(material) = crate::clipboard_materials::read_os_clipboard_materials(cx) else {
            return false;
        };
        match material {
            crate::clipboard_materials::ClipboardMaterial::Files(paths) => {
                let Some(intent) = MaterialTray::drop_files(&paths) else {
                    return false;
                };
                window.prevent_default();
                cx.stop_propagation();
                if !event.is_held {
                    if !self.composer.files_enabled() {
                        self.composer.feedback = Some(
                            self.strip_locale
                                .text(
                                    "当前卡片不支持添加文件或图片，草稿已保留",
                                    "This card does not support files or images. Draft kept.",
                                )
                                .into(),
                        );
                        cx.notify();
                    } else {
                        self.prepare_material_intent(intent, cx);
                    }
                }
                true
            }
            crate::clipboard_materials::ClipboardMaterial::Images(images) => {
                window.prevent_default();
                cx.stop_propagation();
                if !event.is_held {
                    if !self.composer.images_enabled() {
                        self.composer.feedback = Some(
                            self.strip_locale
                                .text(
                                    "当前卡片不支持发送图片，草稿已保留",
                                    "This card does not support images. Draft kept.",
                                )
                                .into(),
                        );
                        cx.notify();
                    } else {
                        self.prepare_files(Intent::Images(images), cx);
                    }
                }
                true
            }
        }
    }
    pub(super) fn prepare_files(&mut self, intent: Intent, cx: &mut Context<Self>) {
        let references = matches!(intent, Intent::References(_));
        if !self.can_prepare_files() || self.input.composing(cx) {
            return;
        }
        if !self.composer.allows_files(references) {
            self.composer.file_retry = Some(events::sequence());
            self.composer.feedback = Some(self.strip_locale.text(
                "当前卡片不能添加这种文件，草稿已保留",
                "This card cannot add these files. Draft kept.",
            ).into());
            cx.notify();
            return;
        }
        let Some(c) = &self.composer.catalog else { return };
        let Some(d) = &self.input.authority else { return };
        let revision = c.revision;
        let id = events::sequence();
        let mut last_version = d.version;
        self.composer.file_retry = None;
        self.composer.preparing_files = Some(FilePreparation {
            references,
            id,
            owner: FileOwner {
                card: self.composer.card.clone(),
                connection: c.connection,
                scope: c.scope,
            },
            revision,
            editor: self.input.draft.entity_id(),
            generation: d.generation.clone(),
            tray: self.composer.material_view,
            preview: None,
        });
        self.composer.feedback = None;
        cx.notify();
        let task = cx.background_executor().spawn(async move { MaterialTray::prepare(intent, revision) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                let Some(mut job) = view.composer.preparing_files.take_if(|job| job.id == id) else { return };
                if !job.owner.matches(&view.composer) { return; }
                if let Some(edit) = result {
                    job.preview = Some(edit);
                    view.composer.preparing_files = Some(job);
                    view.resume_file_preview(cx);
                } else {
                    view.composer.queued_material_refs = None;
                    view.composer.file_retry = Some(id);
                    view.composer.feedback = Some(if references {
                        view.strip_locale.text("一次最多引用 16 个项目文件", "Reference up to 16 project files at once.")
                    } else { view.strip_locale.text(
                        "图片未加入。请选择最多 4 张 PNG、JPEG 或 WebP（单张不超过 20 MB）。",
                        "Images not added. Choose up to 4 PNG, JPEG or WebP images (up to 20 MB each).")
                    }.into());
                }
                cx.notify();
            });
        }).detach();
        cx.spawn(async move |this, cx| {
            // Bound a stalled decoder or missing draft reply, not an active typing session.
            loop {
                cx.background_executor().timer(std::time::Duration::from_secs(5)).await;
                let keep_waiting = this.update(cx, |view, cx| {
                    let Some(job) = &view.composer.preparing_files else { return false };
                    if job.id != id { return false; }
                    if job.preview.is_some() && let Some(d) = &view.input.authority
                        && d.generation == job.generation && d.version > last_version
                    {
                        last_version = d.version;
                        return true;
                    }
                    if job.owner.matches(&view.composer) {
                        view.composer.file_retry = Some(id);
                    }
                    view.composer.preparing_files = None;
                    cx.notify();
                    false
                });
                if !matches!(keep_waiting, Ok(true)) { break; }
            }
        }).detach();
    }

    pub(super) fn flush_auto_confirm_material(&mut self, cx: &mut Context<Self>) {
        if self.composer.material_pending.is_some()
            || self.input.composing(cx)
            || self.composer.submitted.is_some()
            || self.composer.pending.is_some()
        {
            return;
        }
        let Some(d) = &self.input.authority else {
            return;
        };
        if self.input.draft.read(cx).text != d.text {
            return;
        }
        if let Some(id) = self.composer.auto_confirm_material.take() {
            self.material_request(MaterialEdit::Confirm(id), cx);
        }
    }

    pub(super) fn resume_file_preview(&mut self, cx: &mut Context<Self>) {
        self.flush_auto_confirm_material(cx);
        let Some(job) = self.composer.preparing_files.take() else { return };
        let catalog = self.composer.catalog.as_ref();
        if !job.owner.matches(&self.composer) {
            return;
        }
        let draft = self.input.authority.as_ref();
        if catalog.map(|c| c.revision) != Some(job.revision) || self.composer.material_view != job.tray
            || self.input.draft.entity_id() != job.editor
            || !self.composer.allows_files(job.references) || !self.can_prepare_files()
            || !draft.is_some_and(|d| d.generation == job.generation)
        {
            self.composer.file_retry = Some(job.id);
            cx.notify();
            return;
        }
        let editor = self.input.draft.read(cx);
        if job.preview.is_none() || editor.composing() || !draft.is_some_and(|d| editor.text == d.text)
            || editor.journal.as_ref().is_some_and(|j| j.overflow || !j.pending.is_empty())
        {
            self.composer.preparing_files = Some(job);
            return;
        }
        if let Some((edit, thumbnails)) = job.preview {
            self.material_request(edit, cx);
            self.composer.file_preview = self.composer.material_pending.map(|id| (id, job.references));
            if self.composer.file_preview.is_none() {
                self.composer.file_retry = Some(job.id);
            } else {
                self.composer.thumbnails.pending = thumbnails;
            }
        }
    }
    pub(crate) fn bind_material_drop(&self, surface: Div, cx: &mut Context<Self>) -> Div {
        if self.composer.files_enabled() {
            MaterialTray::bind_drop(surface, self.material_handler(cx))
        } else {
            surface
        }
    }
    pub(super) fn pick_materials(&mut self, references: bool, cx: &mut Context<Self>) {
        if !self.composer.allows_files(references) {
            return;
        }
        let Some(c) = &self.composer.catalog else {
            return;
        };
        let owner = FileOwner {
            card: self.composer.card.clone(),
            connection: c.connection,
            scope: c.scope,
        };
        let revision = c.revision;
        let draft = self.input.authority.as_ref().map(|d| (d.generation.clone(), self.input.draft.entity_id()));
        let tray = self.composer.material_view;
        let picker = cx.prompt_for_paths(MaterialTray::picker_options());
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picker.await else {
                return;
            };
            let Some(Intent::Files(paths)) = MaterialTray::pick(paths) else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                if !owner.matches(&view.composer) { return; }
                if view.composer.catalog.as_ref().map(|c| c.revision) == Some(revision)
                    && view.composer.material_view == tray
                    && view.input.authority.as_ref().map(|d| (d.generation.clone(), view.input.draft.entity_id())) == draft
                {
                    let intent = if references { Intent::References(paths) } else { Intent::Files(paths) };
                    view.prepare_files(intent, cx);
                } else {
                    view.composer.file_retry = Some(events::sequence());
                    cx.notify();
                }
            });
        })
        .detach();
    }
    pub(super) fn material_recovery(&mut self, cx: &mut Context<Self>) {
        self.composer.viewer = None;
        self.composer.queued_material_refs = None;
        self.composer.material_missing = false;
        self.composer.thumbnails = Default::default();
        self.composer.material_view = events::sequence();
        self.composer.material_recover = true;
        self.composer.material_wait = true;
        let label = self
            .strip_locale
            .text("材料状态待核对 · 重新核验", "Materials need review · Retry");
        self.set_material_tray(
            move |cx| {
                div()
                    .id("material-refresh")
                    .debug_selector(|| "material-refresh".into())
                    .cursor_pointer()
                    .child(label)
                    .on_click(cx.listener(|v, _, _, cx| {
                        if v.composer.material_recover {
                            v.material_request(MaterialEdit::Inspect, cx)
                        }
                    }))
                    .into_any_element()
            },
            cx,
        );
    }
    pub(super) fn receive_materials(&mut self, mut v: MaterialView, cx: &mut Context<Self>) {
        if !self
            .composer
            .catalog
            .as_ref()
            .is_some_and(|c| c.scope == v.scope)
            // Owner-initiated invalidation or restoration of a missing attachment.
            || if v.request_id==0{!v.blocked || self.composer.material_pending.is_some()}else{self.composer.material_pending != Some(v.request_id)}
        {
            return;
        }
        self.composer.material_pending = None;
        self.composer.file_preview = None;
        self.composer.auto_confirm_material = None;
        let can_auto_confirm = v.preview && !v.blocked;
        if !self
            .input
            .authority
            .as_ref()
            .is_some_and(|d| {
                d.generation == v.generation
                    && (d.version == v.version || (can_auto_confirm && d.version >= v.version))
            })
        {
            self.material_recovery(cx);
            return;
        }
        // A previous protocol could attach a conversation. Never show its
        // content, confirm it, or turn a mixed draft into a text-only send.
        if !v.choices.is_empty() || v.older || v.newer || v.rows.iter().any(|r| r.kind == "对话选段") {
            v.blocked = true;
            v.destination.clear();
            for row in &mut v.rows {
                row.name.clear();
                row.kind.clear();
                row.text = None;
            }
        }
        self.composer.material_view = events::sequence();
        if v.blocked {
            self.composer.viewer = None;
            self.composer.queued_material_refs = None;
        }
        self.composer.thumbnails.reconcile(&v);
        if v.preview && !v.blocked
            && let Some(id) = v.rows.first().map(|r| r.id.clone()).filter(|s| !s.is_empty())
        {
            self.composer.material_recover = false;
            self.composer.material_wait = true;
            self.composer.auto_confirm_material = Some(id);
            self.flush_auto_confirm_material(cx);
            cx.notify();
            return;
        }
        self.composer.material_recover = false;
        self.composer.material_wait = v.preview || v.blocked;
        self.composer.material_missing = v.blocked && !v.preview
            && matches!(v.rows.as_slice(), [r] if r.id == "discard" && r.kind == "reattach");
        self.composer.rich = !v.preview && !v.blocked && !v.rows.is_empty();
        self.composer.tray = None;
        let mut rows = vec![];
        for r in v.rows {
            let detail = match r.kind.as_str() {
                "目录路径" | "文件路径" => Detail::Path {
                    directory: r.kind == "目录路径",
                    literal: r.text,
                },
                _ => {
                    if let Some(text) = r.text {
                        Detail::FileExcerpt { text }
                    } else {
                        Detail::Original {
                            thumbnail: r.image_id.and_then(|id| self.composer.thumbnails.items.get(&id).cloned()),
                            mime: r.kind,
                            bytes: r.bytes,
                        }
                    }
                }
            };
            rows.push(Row {
                id: r.id,
                name: r.name,
                detail,
                status: if self.composer.material_missing {
                    RowStatus::Reattach
                } else if v.blocked && v.preview {
                    RowStatus::Expired
                } else if v.blocked {
                    RowStatus::Changed
                } else if v.preview {
                    RowStatus::Preview
                } else {
                    RowStatus::Pending
                },
            });
        }
        if v.blocked && rows.is_empty() {
            rows.push(Row {
                id: "discard".into(),
                name: String::new(),
                detail: Detail::Path { directory: false, literal: None },
                status: RowStatus::Changed,
            });
        }
        if !rows.is_empty() {
            let paths = rows.iter().any(|r| matches!(r.detail, Detail::Path { .. }));
            let originals = rows.iter().any(|r| matches!(r.detail, Detail::Original { .. }));
            let destination = if !v.blocked && paths && originals {
                let scope = self.strip_locale.text("发送路径和图片", "Paths and images");
                format!("{} · {scope}", v.destination)
            } else if !v.blocked && rows.iter().all(|r| matches!(r.detail, Detail::Path { .. })) {
                let scope = self.strip_locale.text("当前卡片，仅发送路径", "Current card, paths only");
                format!("{} · {scope}", v.destination)
            } else if !v.blocked && originals {
                let scope = self.strip_locale.text("当前卡片，发送时上传图片", "Current card, images uploaded on send");
                format!("{} · {scope}", v.destination)
            } else {
                v.destination
            };
            let tray = MaterialTray { destination, rows };
            let handler = self.material_handler(cx);
            let style = crate::conversation_style::ConversationStyle::resolve(&self.skin);
            let locale = self.strip_locale;
            self.set_material_tray(
                move |_| {
                    let panel = div()
                        .id("material-panel")
                        .w_full()
                        .min_w_0()
                        .max_h(px(235.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .text_size(px(12.))
                        .text_color(rgba(style.text));
                    panel
                        .child(tray.render(&style, handler.clone(), locale))
                        .into_any_element()
                },
                cx,
            );
        }
        if !v.preview && !v.blocked && self.composer.preparing_files.is_none() {
            if let Some(refs) = self.composer.queued_material_refs.take() {
                self.prepare_files(Intent::References(refs), cx);
            }
        }
        cx.notify();
    }
}
impl Composer {
    fn images_enabled(&self) -> bool {
        self.allows_files(false)
    }
    pub(super) fn allows_files(&self, references: bool) -> bool {
        self.catalog.as_ref().is_some_and(|c| c.status == Status::Ready && (!references || c.references)
            && c.entries.iter().any(|e| e.kind == Kind::File && e.disabled.is_none()
                && (e.id == "project-file") == references))
    }
    fn files_enabled(&self) -> bool {
        self.catalog.as_ref().is_some_and(|c| {
            c.entries
                .iter()
                .any(|e| e.kind == Kind::File && e.disabled.is_none())
        })
    }
}
