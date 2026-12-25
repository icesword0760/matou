//! Display-only content for private, verified history snapshots.
use super::{HistoryGapKind as Gap, HistoryRow};
use crate::protocol::{DesktopImage, ImagePreview};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
};

const SCAN_BYTES: u64 = 64 * 1024 * 1024;
pub(super) const MAX_DIALOGUE_ROWS: usize = 500;
pub(super) const MAX_TOTAL_ROWS: usize = 10_000;
pub(super) const MAX_PROJECTION_BYTES: usize = 8 * 1024 * 1024;

pub(super) fn read_tail(mut file: File) -> Result<(Vec<u8>, u64), Gap> {
    let end = file.metadata().map_err(|e| super::gap_for_io(&e))?.len();
    let start = end.saturating_sub(SCAN_BYTES);
    file.seek(SeekFrom::Start(start))
        .map_err(|e| super::gap_for_io(&e))?;
    let mut bytes = Vec::with_capacity((end - start) as usize);
    file.take(end - start)
        .read_to_end(&mut bytes)
        .map_err(|e| super::gap_for_io(&e))?;
    if bytes.len() as u64 != end - start {
        return Err(Gap::InvalidCursor);
    }
    Ok((bytes, start))
}

/// Read newest first, with the original byte offset as a stable row ID.
/// Never treat a partial record on either edge as a completed message.
pub(super) fn recent_records(
    bytes: &[u8],
    start: u64,
) -> impl Iterator<Item = Result<(u64, serde_json::Value), Gap>> + '_ {
    let mut at = start + bytes.len() as u64;
    let mut lines = bytes.split_inclusive(|b| *b == b'\n');
    if start != 0 {
        lines.next();
    }
    lines.rev().filter_map(move |line| {
        at -= line.len() as u64;
        if line.iter().all(u8::is_ascii_whitespace) {
            return None;
        }
        if !line.ends_with(b"\n") {
            return Some(Err(Gap::CorruptRecord));
        }
        if line.len() > 2 * 1024 * 1024 {
            return Some(Err(Gap::OversizedRecord));
        }
        Some(
            serde_json::from_slice(line)
                .map(|row| (at, row))
                .map_err(|_| Gap::CorruptRecord),
        )
    })
}

pub(super) struct Projection {
    /// Verified provider anchors keyed by display row; never serialized.
    pub checkpoints: std::collections::HashMap<String, String>,
    pub rows: Vec<HistoryRow>,
    pub gap: Option<Gap>,
    pub final_reply: Option<String>,
    pub images: Vec<ReplayImage>,
}

/// A bounded, display-only copy from the accepted native user message. It
/// never identifies a file or creates a grant for a future send.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayImage {
    pub row: String,
    pub offset: usize,
    encoded: String,
}

impl std::fmt::Debug for ReplayImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReplayImage(<private>)")
    }
}

impl ReplayImage {
    const MAX_ENCODED: usize = DesktopImage::MAX_BYTES.div_ceil(3) * 4;
    pub const MAX_COUNT: usize = 16;

    /// Decode on a desktop worker, outside both the pipe reader and rendering.
    pub fn preview(&self) -> Option<(ImagePreview, image::RgbaImage)> {
        if self.encoded.len() > Self::MAX_ENCODED {
            return None;
        }
        let (image, thumb) = DesktopImage::clipboard_preview(STANDARD.decode(&self.encoded).ok()?)?;
        Some((image.preview(), thumb))
    }
}

pub(super) struct Photos {
    remaining: usize,
    pub items: Vec<ReplayImage>,
}

impl Photos {
    pub(super) fn new() -> Self {
        Self {
            remaining: ReplayImage::MAX_ENCODED,
            items: Vec::new(),
        }
    }

    // Only explicit base64 images. Do not resolve paths or fetch remote URLs.
    pub(super) fn capture(&mut self, mime: &str, data: &str, row: &str, offset: usize) {
        if self.items.len() >= ReplayImage::MAX_COUNT {
            return;
        }
        if !matches!(mime, "image/png" | "image/jpeg" | "image/webp")
            || data.is_empty()
            || data.len() > self.remaining
            || !data
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        {
            return;
        }
        self.remaining -= data.len();
        self.items.push(ReplayImage {
            row: row.into(),
            offset,
            encoded: data.into(),
        });
    }
}

pub(super) fn clip<'a>(text: &'a str, bytes: usize, gap: &mut Option<Gap>) -> &'a str {
    if text.len() > bytes {
        *gap = Some(Gap::OversizedRecord);
        &text[..text.floor_char_boundary(bytes)]
    } else {
        text
    }
}

// The provider may coalesce material literals and user text into one block.
// Omit ambiguous blocks rather than showing a path, selection or quoted card.
pub(super) fn internal(text: &str) -> bool {
    [
        "仅引用路径：",
        "文件选段：",
        "引用自 ",
        "<environment_context>",
        "<permissions instructions>",
        "<skill>",
        "<system>",
        "<developer>",
        "<user_instructions>",
        "<system-reminder>",
        "<developer_instructions>",
        "# AGENTS.md instructions",
        "data:image/",
    ]
    .iter()
    .any(|tag| text.contains(tag))
}
