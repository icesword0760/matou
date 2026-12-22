//! Local material validation. No transport, draft text, persistence or provider calls.
//! The owner supplies fresh facts for each read, and binds the resulting batch
//! to its operation, draft version and final write guard.
mod files;
mod raster;
mod sources;
#[cfg(test)]
mod tests;
use crate::conversation::ProviderId;
use base64::{Engine, engine::general_purpose::STANDARD};
pub(crate) use files::Grant;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
pub(crate) use sources::*;
use std::{path::PathBuf, sync::Arc};
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Error {
    Denied,
    Changed,
    Reattach,
    Unsupported,
    Limit,
    Busy,
}
pub fn valid_image(bytes: &[u8], max_bytes: usize) -> bool {
    decode_image(bytes, max_bytes).is_some()
}
pub(crate) fn decode_image(bytes: &[u8], max_bytes: usize) -> Option<::image::DynamicImage> {
    if bytes.is_empty() || bytes.len() > max_bytes {
        return None;
    }
    let mut reader = ::image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format().ok()?;
    if !matches!(
        reader.format(),
        Some(::image::ImageFormat::Png | ::image::ImageFormat::Jpeg | ::image::ImageFormat::WebP)
    ) {
        return None;
    }
    let mut limits = ::image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    use ::image::ImageDecoder;
    let decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    if w == 0
        || h == 0
        || u64::from(w) * u64::from(h) > 40_000_000
        || decoder.total_bytes() > 256 * 1024 * 1024
    {
        return None;
    }
    ::image::DynamicImage::from_decoder(decoder).ok()
}

// Immutable after validation. Both the desktop background task and the
// private input reader construct their own proof; no wire field can assert it.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ImageBytes {
    data: Arc<[u8]>,
    valid: bool,
}
impl From<Vec<u8>> for ImageBytes {
    fn from(data: Vec<u8>) -> Self {
        let valid = valid_image(&data, crate::protocol::DesktopImage::MAX_BYTES);
        Self { data: data.into(), valid }
    }
}
impl ImageBytes {
    // Desktop only. Use the pixels already decoded for validation and never
    // reopen a selected path or serialize the thumbnail on the private pipe.
    pub(crate) fn with_thumbnail(data: Vec<u8>) -> Option<(Self, ::image::RgbaImage)> {
        Self::with_thumbnail_and_compression(data).map(|(bytes, thumb, _)| (bytes, thumb))
    }

    pub(crate) fn with_thumbnail_and_compression(
        data: Vec<u8>,
    ) -> Option<(Self, ::image::RgbaImage, bool)> {
        const RAW_PASSTHROUGH_BYTES: usize = 768 * 1024;
        const MAX_RASTER_EDGE: u32 = 8192;
        const MAX_RASTER_PIXELS: u64 = 16_777_216;
        let decoded = decode_image(&data, crate::protocol::DesktopImage::MAX_SOURCE_BYTES)?;
        let mut preview_pixels = decoded.clone();
        let (w, h) = (preview_pixels.width(), preview_pixels.height());
        if w > 4 * h || h > 4 * w {
            preview_pixels = preview_pixels.crop_imm(0, 0, w.min(h * 4), h.min(w * 4));
        }
        let thumb = if preview_pixels.width().max(preview_pixels.height()) > 240 {
            preview_pixels.thumbnail(240, 240).into_rgba8()
        } else {
            preview_pixels.into_rgba8()
        };
        if data.len() <= RAW_PASSTHROUGH_BYTES
            && decoded.width() <= MAX_RASTER_EDGE
            && decoded.height() <= MAX_RASTER_EDGE
            && u64::from(decoded.width()) * u64::from(decoded.height()) <= MAX_RASTER_PIXELS
        {
            return Some((
                Self {
                    data: data.into(),
                    valid: true,
                },
                thumb,
                false,
            ));
        }
        let compressed = compress_large_image(
            &decoded,
            crate::protocol::DesktopImage::SINGLE_IMAGE_TARGET_BYTES,
        )?;
        Some((
            Self {
                data: compressed.into(),
                valid: true,
            },
            thumb,
            true,
        ))
    }
    pub(crate) fn checked(&self) -> Result<&[u8], Error> {
        self.valid.then_some(self.data.as_ref()).ok_or(Error::Unsupported)
    }
    pub(crate) fn len(&self) -> usize { self.data.len() }
}

fn compress_large_image(decoded: &::image::DynamicImage, target_bytes: usize) -> Option<Vec<u8>> {
    for (max_edge, quality) in [(2048u32, 85u8), (1600, 78), (1280, 70), (1024, 62)] {
        let scaled = if decoded.width().max(decoded.height()) > max_edge {
            decoded.thumbnail(max_edge, max_edge)
        } else {
            decoded.clone()
        };
        let rgba = scaled.to_rgba8();
        let mut rgb = ::image::RgbImage::new(rgba.width(), rgba.height());
        for (src, dst) in rgba.pixels().zip(rgb.pixels_mut()) {
            let a = u16::from(src[3]);
            let inv = 255 - a;
            dst.0 = [
                ((u16::from(src[0]) * a + 255 * inv) / 255) as u8,
                ((u16::from(src[1]) * a + 255 * inv) / 255) as u8,
                ((u16::from(src[2]) * a + 255 * inv) / 255) as u8,
            ];
        }
        let mut encoded = Vec::new();
        let mut encoder =
            ::image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, quality);
        if encoder.encode_image(&rgb).is_ok()
            && !encoded.is_empty()
            && encoded.len() <= target_bytes
            && valid_image(&encoded, crate::protocol::DesktopImage::MAX_BYTES)
        {
            return Some(encoded);
        }
    }
    None
}

fn known(s: &str) -> bool {
    !s.trim().is_empty()
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub user: String,
    pub workspace: String,
    pub card: String,
    pub session: String,
    pub account: String,
    pub provider: ProviderId,
    pub label: String,
    /// Opaque owner identity including model, connection generation and account route.
    pub route: String,
}
impl Target {
    // Recovery keeps an ownership fingerprint, never an account or a live grant.
    fn owner(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        for key in [&self.user, &self.workspace, &self.card] {
            hash.update(Sha256::digest(key.as_bytes()));
        }
        hash.finalize().into()
    }

    pub(crate) fn valid(&self) -> bool {
        [
            &self.user,
            &self.workspace,
            &self.card,
            &self.session,
            &self.account,
            &self.label,
            &self.route,
        ]
        .iter()
        .all(|v| known(v))
    }
}
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Limits {
    pub mime: Vec<String>,
    pub bytes: usize,
    pub count: usize,
    /// Only if the receiving endpoint treats these blocks as literal content.
    pub literal: bool,
}
#[derive(Clone)]
pub(crate) struct Context {
    pub target: Target,
    pub limits: Limits,
    pub files: Vec<Grant>,
}
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum Selection {
    File(PathBuf),
    Path(PathBuf),
    Text {
        path: PathBuf,
        range: std::ops::Range<usize>,
    },
    #[serde(skip)]
    Clipboard(ImageBytes),
    #[serde(skip)]
    Picked(crate::protocol::DesktopImage, PathBuf),
    Quote {
        source: String,
        group: Group,
        ids: Vec<String>,
    },
}
pub(crate) struct Summary {
    pub name: String,
    pub kind: &'static str,
    pub count: usize,
    pub bytes: usize,
    pub text: Option<String>,
}
pub(crate) struct Preview {
    target: Target,
    selection: Selection,
    summary: Summary,
    digest: [u8; 32],
}
impl Preview {
    pub fn summary(&self) -> &Summary {
        &self.summary
    }
    pub fn destination(&self) -> &Target {
        &self.target
    }
}
pub(crate) fn literal(ctx: &Context, text: String) -> Result<Value, Error> {
    if !ctx.limits.literal {
        return Err(Error::Unsupported);
    }
    if text.len() > ctx.limits.bytes {
        return Err(Error::Limit);
    }
    let mut block = json!({"type":"text","text":text});
    if ctx.target.provider == ProviderId::Codex {
        block["text_elements"] = json!([])
    }
    Ok(block)
}
fn resolve(
    ctx: &Context,
    selection: &mut Selection,
    sources: &[Source],
) -> Result<(Summary, Value, [u8; 32]), Error> {
    if !ctx.target.valid() {
        return Err(Error::Denied);
    }
    if ctx.limits.count == 0 || ctx.limits.bytes == 0 {
        return Err(Error::Limit);
    }
    let (summary, block, proof) = match selection {
        Selection::File(p) => files::file(ctx, p, false, None)?,
        Selection::Path(p) => files::file(ctx, p, true, None)?,
        Selection::Text { path, range } => files::file(ctx, path, false, Some(range.clone()))?,
        Selection::Picked(image, root) => {
            let (name, proof) = image.verify(root)?;
            let (summary, block) = files::snapshot(ctx, name, image.bytes())?;
            (summary, block, proof)
        }
        Selection::Clipboard(bytes) => {
            let (s, b) = files::snapshot(ctx, "剪贴板图片", bytes)?;
            (s, b, vec![])
        }
        Selection::Quote { source, group, ids } => {
            sources::quote(ctx, sources, source, *group, ids)?
        }
    };
    let mut hash = Sha256::new();
    hash.update(Sha256::digest(proof));
    serde_json::to_writer(&mut hash, &block).map_err(|_| Error::Changed)?;
    Ok((summary, block, hash.finalize().into()))
}
pub(crate) fn preview(
    ctx: &Context,
    selection: &Selection,
    sources: &[Source],
) -> Result<Preview, Error> {
    let mut selection = selection.clone();
    let (summary, _, digest) = resolve(ctx, &mut selection, sources)?;
    Ok(Preview {
        target: ctx.target.clone(),
        selection,
        summary,
        digest,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum State {
    Pending,
    Transferring,
    Failed,
    Delivered,
    Unresolved,
    Reconfirm,
    Reattach,
}
/// Local recovery metadata. A missing selection means ephemeral clipboard data.
/// The enclosing owner record supplies the card and draft identity.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Saved {
    owner: [u8; 32],
    id: [u8; 16],
    state: State,
    selection: Option<Selection>,
    digest: [u8; 32],
}
#[derive(Clone, PartialEq, Eq)]
struct Item {
    owner: [u8; 32],
    id: Uuid,
    selection: Option<Selection>,
    digest: [u8; 32],
    state: State,
}
#[derive(Clone, Default)]
pub(crate) struct MaterialDraft {
    items: Vec<Item>,
    target: Option<Target>,
    active: Option<String>,
}
pub(crate) struct Prepared {
    pub ids: Vec<Uuid>,
    blocks: Vec<Value>,
}
impl Prepared {
    pub fn blocks(&self) -> &[Value] {
        &self.blocks
    }
}
/// Kept in the owner only until the user confirms the entire displayed batch.
/// A snapshot of the old choices also protects edits made while the UI is open.
pub(crate) struct Repreview {
    original: Vec<Item>,
    previous: Option<Target>,
    previews: Vec<Preview>,
}
impl Repreview {
    pub fn rows(&self) -> impl Iterator<Item = (Uuid, &Preview)> {
        self.original.iter().map(|i| i.id).zip(&self.previews)
    }
}
impl MaterialDraft {
    pub(crate) fn invalidate_confirmation(&mut self) {
        self.target = None;
    }

    pub fn repreview(&self, ctx: &Context, sources: &[Source]) -> Result<Repreview, Error> {
        if self.active.is_some() {
            return Err(Error::Busy);
        }
        if self.items.is_empty() || self.items.len() > ctx.limits.count {
            return Err(Error::Limit);
        }
        let owner = ctx.target.owner();
        let mut remaining = ctx.limits.bytes;
        let mut previews = Vec::with_capacity(self.items.len());
        for i in &self.items {
            if i.owner != owner {
                return Err(Error::Denied);
            }
            if matches!(
                i.state,
                State::Delivered | State::Transferring | State::Unresolved
            ) {
                return Err(Error::Busy);
            }
            let p = preview(ctx, i.selection.as_ref().ok_or(Error::Reattach)?, sources)?;
            remaining = remaining.checked_sub(p.summary.bytes).ok_or(Error::Limit)?;
            previews.push(p);
        }
        Ok(Repreview {
            original: self.items.clone(),
            previous: self.target.clone(),
            previews,
        })
    }
    /// Call only after explicit confirmation. No state mutates until every
    /// material still matches both the displayed selection and current grants.
    pub fn reconfirm(
        &mut self,
        batch: Repreview,
        ctx: &Context,
        sources: &[Source],
    ) -> Result<(), Error> {
        if self.items != batch.original
            || self.target != batch.previous
            || batch.previews.iter().any(|p| p.target != ctx.target)
        {
            return Err(Error::Changed);
        }
        let fresh = self.repreview(ctx, sources)?;
        if fresh
            .previews
            .iter()
            .zip(&batch.previews)
            .any(|(a, b)| a.digest != b.digest || a.selection != b.selection)
        {
            return Err(Error::Changed);
        }
        for (item, p) in self.items.iter_mut().zip(fresh.previews) {
            item.selection = Some(p.selection);
            item.digest = p.digest;
            item.state = State::Pending;
        }
        self.target = Some(ctx.target.clone());
        Ok(())
    }

    pub fn add(&mut self, p: Preview) -> Result<Uuid, Error> {
        if self.active.is_some() {
            return Err(Error::Busy);
        }
        if self.target.as_ref().is_some_and(|t| t != &p.target) {
            return Err(Error::Changed);
        }
        let owner = p.target.owner();
        if self.items.iter().any(|i| i.owner != owner) {
            return Err(Error::Denied);
        }
        self.target = Some(p.target);
        let id = Uuid::new_v4();
        self.items.push(Item {
            owner,
            id,
            selection: Some(p.selection),
            digest: p.digest,
            state: State::Pending,
        });
        Ok(id)
    }
    pub fn place_last(&mut self, index: usize) {
        self.items[index..].rotate_right(1);
    }
    pub fn remove(&mut self, id: Uuid) -> bool {
        if self.active.is_some() {
            return false;
        }
        let n = self.items.len();
        self.items.retain(|i| i.id != id);
        if self.items.is_empty() {
            self.target = None
        }
        n != self.items.len()
    }
    pub fn states(&self) -> impl Iterator<Item = (Uuid, State)> + '_ {
        self.items.iter().map(|i| (i.id, i.state))
    }
    pub fn save(&self) -> Vec<Saved> {
        self.items
            .iter()
            .map(|i| Saved {
                owner: i.owner,
                id: i.id.into_bytes(),
                state: i.state,
                digest: i.digest,
                selection: match &i.selection {
                    Some(Selection::Clipboard(_) | Selection::Picked(..)) => None,
                    other => other.clone(),
                },
            })
            .collect()
    }
    pub fn restore(saved: Vec<Saved>) -> Self {
        Self {
            items: saved
                .into_iter()
                .map(|s| Item {
                    owner: s.owner,
                    id: Uuid::from_bytes(s.id),
                    digest: s.digest,
                    state: if matches!(s.state, State::Unresolved | State::Transferring) {
                        State::Unresolved
                    } else if s.state == State::Delivered {
                        State::Delivered
                    } else if s.selection.is_none() {
                        State::Reattach
                    } else {
                        State::Reconfirm
                    },
                    selection: s.selection,
                })
                .collect(),
            ..Self::default()
        }
    }
    pub fn selection(&self, id: Uuid) -> Option<&Selection> {
        self.items.iter().find(|i| i.id == id)?.selection.as_ref()
    }
    /// Explicit replacement after a new preview, preserving the text anchor.
    pub fn replace(&mut self, id: Uuid, p: Preview) -> Result<(), Error> {
        if self.active.is_some() {
            return Err(Error::Busy);
        }
        let i = self
            .items
            .iter_mut()
            .find(|i| i.id == id)
            .ok_or(Error::Changed)?;
        if self.target.as_ref().is_some_and(|t| t != &p.target) {
            return Err(Error::Changed);
        }
        if i.owner != p.target.owner() {
            return Err(Error::Denied);
        }
        if matches!(i.state, State::Unresolved | State::Delivered) {
            return Err(Error::Busy);
        }
        self.target = Some(p.target);
        i.selection = Some(p.selection);
        i.digest = p.digest;
        i.state = State::Pending;
        Ok(())
    }
    fn checked(&self, ctx: &Context, sources: &[Source]) -> Result<Vec<(Summary, Value)>, Error> {
        if self.items.is_empty() || self.items.len() > ctx.limits.count {
            return Err(Error::Limit);
        }
        if self.items.iter().any(|i| i.selection.is_none()) {
            return Err(Error::Reattach);
        }
        if self.target.as_ref() != Some(&ctx.target) {
            return Err(Error::Changed);
        }
        let mut remaining = ctx.limits.bytes;
        self.items
            .iter()
            .map(|item| {
                if matches!(
                    item.state,
                    State::Delivered | State::Transferring | State::Unresolved
                ) {
                    return Err(Error::Busy);
                }
                if item.state == State::Reconfirm {
                    return Err(Error::Changed);
                }
                let (summary, block, digest) = resolve(
                    ctx,
                    &mut item.selection.clone().ok_or(Error::Reattach)?,
                    sources,
                )?;
                if item.digest != digest {
                    return Err(Error::Changed);
                }
                remaining = remaining.checked_sub(summary.bytes).ok_or(Error::Limit)?;
                Ok((summary, block))
            })
            .collect()
    }
    pub fn review(&self, ctx: &Context, sources: &[Source]) -> Result<Vec<Summary>, Error> {
        Ok(self
            .checked(ctx, sources)?
            .into_iter()
            .map(|(s, _)| s)
            .collect())
    }
    pub fn prepare(
        &mut self,
        ctx: &Context,
        sources: &[Source],
        op_id: &str,
    ) -> Result<Prepared, Error> {
        if self.active.is_some() || !known(op_id) {
            return Err(Error::Busy);
        }
        let checked = self.checked(ctx, sources)?;
        self.active = Some(op_id.to_owned());
        for item in &mut self.items {
            item.state = State::Transferring
        }
        Ok(Prepared {
            ids: self.items.iter().map(|i| i.id).collect(),
            blocks: checked.into_iter().map(|(_, b)| b).collect(),
        })
    }
    /// Only call with a definitive delivery or non-delivery receipt. Unknown
    /// results remain locked until the owner resolves the original operation.
    pub fn finish(&mut self, op_id: &str, delivered: bool) {
        if self.active.as_deref() != Some(op_id) {
            return;
        }
        self.active = None;
        for i in &mut self.items {
            i.state = if delivered {
                State::Delivered
            } else {
                State::Failed
            }
        }
    }
}
