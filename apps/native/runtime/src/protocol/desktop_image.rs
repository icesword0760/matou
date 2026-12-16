//! Private parent/child image snapshot. Only the desktop selection callback
//! opens content. Runtime checks identity and permissions, never reopens bytes.
use crate::conversation::composer::materials::{Error, Grant, ImageBytes, Selection};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopImage {
    #[serde(serialize_with = "encode", deserialize_with = "decode")]
    data: ImageBytes,
    file: Option<(PathBuf, Stamp)>,
    #[cfg(windows)]
    selected_proof: Option<[u8; 32]>,
    pub(crate) revision: u64,
}
impl std::fmt::Debug for DesktopImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DesktopImage(<private>)")
    }
}
fn encode<S: serde::Serializer>(data: &ImageBytes, s: S) -> Result<S::Ok, S::Error> {
    let data = data
        .checked()
        .map_err(|_| serde::ser::Error::custom("invalid image payload"))?;
    s.serialize_str(&STANDARD.encode(data))
}
fn decode<'de, D: serde::Deserializer<'de>>(d: D) -> Result<ImageBytes, D::Error> {
    let text = String::deserialize(d)?;
    let invalid = || serde::de::Error::custom("invalid image payload");
    if text.len() > DesktopImage::MAX_BYTES.div_ceil(3) * 4 {
        return Err(invalid());
    }
    let data = STANDARD.decode(text).map_err(|_| invalid())?;
    if data.is_empty() || data.len() > DesktopImage::MAX_BYTES {
        return Err(invalid());
    }
    Ok(data.into())
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    node: (u64, u64, i64, i64),
    #[cfg(windows)]
    created: u64,
}
fn stamp(m: fs::Metadata) -> Option<Stamp> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(windows)]
    use std::os::windows::fs::MetadataExt;
    if !m.is_file() || m.len() == 0 || m.len() > DesktopImage::MAX_BYTES as u64 {
        return None;
    }
    Some(Stamp {
        len: m.len(),
        modified: m.modified().ok()?,
        #[cfg(unix)]
        node: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
        #[cfg(windows)]
        created: m.creation_time(),
    })
}
/// Display-only handle to the immutable selection. No path, selection grant,
/// serialization or ability to submit it as a new attachment.
#[derive(Clone)]
pub struct ImagePreview(ImageBytes);

impl ImagePreview {
    /// Decode on the desktop worker only while the preview is open.
    pub fn pixels(&self) -> Option<image::RgbaImage> {
        use crate::conversation::composer::materials::decode_image;
        let image = decode_image(self.0.checked().ok()?, DesktopImage::MAX_BYTES)?;
        let pixels = if image.width().max(image.height()) > 2560 {
            image.thumbnail(2560, 2560)
        } else {
            image
        };
        Some(pixels.into_rgba8())
    }
}

impl DesktopImage {
    pub const MAX_BYTES: usize = 768 * 1024;
    pub const MAX_COUNT: usize = 4;
    pub fn at_revision(mut self, revision: u64) -> Self {
        self.revision = revision;
        self
    }
    pub fn len_bytes(&self) -> usize {
        self.data.len()
    }
    pub fn preview(&self) -> ImagePreview {
        ImagePreview(self.data.clone())
    }
    pub(crate) fn bytes(&self) -> &ImageBytes {
        &self.data
    }
    pub fn clipboard(data: Vec<u8>) -> Option<Self> {
        Self::clipboard_preview(data).map(|(image, _)| image)
    }
    pub fn clipboard_preview(data: Vec<u8>) -> Option<(Self, image::RgbaImage)> {
        let (data, thumbnail) = ImageBytes::with_thumbnail(data)?;
        Some((Self {
            data,
            file: None,
            revision: 0,
            #[cfg(windows)]
            selected_proof: None,
        }, thumbnail))
    }
    pub fn selected(path: PathBuf) -> Option<Self> {
        Self::selected_preview(path).map(|(image, _)| image)
    }
    pub fn selected_preview(path: PathBuf) -> Option<(Self, image::RgbaImage)> {
        if !path.is_absolute() || path.to_str()?.len() > 4096 {
            return None;
        }
        // Also rejects aliases, special files and Windows reparse points. Do not
        // compare Windows picker spelling to canonicalize's verbatim prefix.
        let local = Grant {
            root: path.parent()?.into(),
            path: path.clone(),
            selected: None,
            reference: true,
            attach: false,
        };
        #[cfg(windows)]
        let (mut pinned, proof) = Grant::windows_selected_image(&path).ok()?;
        #[cfg(windows)]
        let mut file = pinned.pop()?;
        #[cfg(unix)]
        let proof = local.path_proof().ok()?;
        let before = stamp(path.symlink_metadata().ok()?)?;
        #[cfg(unix)]
        let mut file = {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)
                .ok()?
        };
        if stamp(file.metadata().ok()?)? != before {
            return None;
        }
        let mut data = Vec::with_capacity(before.len as usize);
        (&mut file)
            .take(before.len + 1)
            .read_to_end(&mut data)
            .ok()?;
        if data.len() as u64 != before.len
            || stamp(file.metadata().ok()?)? != before
            || stamp(path.symlink_metadata().ok()?)? != before
        {
            return None;
        }
        drop(file);
        if local.path_proof().ok()? != proof {
            return None;
        }
        let (mut image, thumbnail) = Self::clipboard_preview(data)?;
        #[cfg(windows)]
        {
            image.selected_proof = Some(proof);
        }
        image.file = Some((path, before));
        Some((image, thumbnail))
    }
    pub(crate) fn selection(self, root: &Path) -> Result<Selection, Error> {
        self.data.checked()?;
        if self.file.is_none() {
            return Ok(Selection::Clipboard(self.data));
        }
        self.verify(root)?;
        Ok(Selection::Picked(self, root.into()))
    }
    pub(crate) fn verify(&self, root: &Path) -> Result<(&str, Vec<u8>), Error> {
        let (path, expected) = self.file.as_ref().ok_or(Error::Denied)?;
        if !root.is_absolute()
            || !path.starts_with(root)
            || path.as_os_str().len() > 4096
            || self.data.len() as u64 != expected.len
        {
            return Err(Error::Denied);
        }
        let proof = Grant {
            root: root.into(),
            path: path.clone(),
            selected: None,
            reference: true,
            attach: false,
        }
        .path_proof()?;
        #[cfg(windows)]
        if self.selected_proof != Some(proof) {
            return Err(Error::Changed);
        }
        if path.symlink_metadata().ok().and_then(stamp).as_ref() != Some(expected) {
            return Err(Error::Changed);
        }
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(Error::Denied)?;
        Ok((name, proof.to_vec()))
    }
}

// Limit the batch on the private reader, before it can accumulate a queue of
// decoded images. Non-image previews keep their existing protocol semantics.
pub(super) fn preview<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<super::MaterialPick>, D::Error> {
    use super::MaterialPick;
    struct Batch;
    impl<'de> serde::de::Visitor<'de> for Batch {
        type Value = Vec<MaterialPick>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a material preview batch")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            let mut result = Vec::new();
            let mut remaining = DesktopImage::MAX_BYTES;
            while let Some(item) = seq.next_element::<MaterialPick>()? {
                if let MaterialPick::Image(image) = &item {
                    if result.len() >= DesktopImage::MAX_COUNT || image.len_bytes() > remaining {
                        return Err(serde::de::Error::custom("image batch exceeds limit"));
                    }
                    remaining -= image.len_bytes();
                }
                result.push(item);
            }
            Ok(result)
        }
    }
    d.deserialize_seq(Batch)
}
