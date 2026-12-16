use super::*;
#[cfg(windows)]
mod windows;
use std::fs::{self, Metadata, OpenOptions};
use std::io::Read;
use std::path::Path;

/// Exact authorization from the owner. A picker grant for an original does
/// not imply that the agent can resolve its name in the target workspace.
#[derive(Clone)]
pub(crate) struct Grant {
    pub selected: Option<(Arc<fs::File>, Vec<u8>)>,
    pub root: PathBuf,
    pub path: PathBuf,
    pub reference: bool,
    pub attach: bool,
}
impl Grant {
    pub(crate) fn visible_name(name: &str) -> bool {
        !name.is_empty()
            && !name.starts_with('.')
            && !name.chars().any(char::is_control)
            && name.trim() == name
            && !matches!(
                name.to_ascii_lowercase().as_str(),
                "node_modules"
                    | "target"
                    | "library"
                    | "private"
                    | "secrets"
                    | "credentials"
                    | "__pycache__"
            )
    }
    fn visible_relative_path(&self) -> bool {
        self.path
            .strip_prefix(&self.root)
            .is_ok_and(|p| p.iter().all(|s| s.to_str().is_some_and(Self::visible_name)))
    }
}
#[cfg(unix)]
impl Grant {
    // Path disclosure is not a file selection. Bind the spelling and each
    // ancestor to the same local object, without opening the file for reading.
    pub(crate) fn path_proof(&self) -> Result<[u8; 32], Error> {
        use std::os::unix::fs::MetadataExt;
        if !self.reference
            || self.attach
            || self.selected.is_some()
            || !self.visible_relative_path()
            || self.path == self.root
            || !self.path.starts_with(&self.root)
            || self.path.canonicalize().map_err(changed)? != self.path
        {
            return Err(Error::Denied);
        }
        use std::os::unix::ffi::OsStrExt;
        let name =
            std::ffi::CString::new(self.path.as_os_str().as_bytes()).map_err(|_| Error::Denied)?;
        // SAFETY: name is NUL terminated. Access checks the current local user
        // (the grant also requires real and effective UID to agree).
        if unsafe { libc::access(name.as_ptr(), libc::R_OK) } != 0 {
            return Err(Error::Denied);
        }
        let mut hash = Sha256::new();
        let root_dev = self.root.symlink_metadata().map_err(changed)?.dev();
        for part in self.path.ancestors() {
            let m = part.symlink_metadata().map_err(changed)?;
            if m.dev() != root_dev
                || m.mode() & 0o444 == 0
                || (m.is_dir() && m.mode() & 0o111 == 0)
                || !(m.is_dir() || (part == self.path && m.is_file() && m.nlink() == 1))
            {
                return Err(Error::Denied);
            }
            hash.update(m.dev().to_le_bytes());
            hash.update(m.ino().to_le_bytes());
            hash.update(m.uid().to_le_bytes());
            hash.update(m.gid().to_le_bytes());
            hash.update(m.mode().to_le_bytes());
            if part == self.path {
                hash.update(identity(&m)?);
                hash.update(m.ctime().to_le_bytes());
                hash.update(m.ctime_nsec().to_le_bytes());
            }
            if part == self.root {
                return Ok(hash.finalize().into());
            }
        }
        Err(Error::Denied)
    }

    /// The caller owns the native selection. A path alone is never a selection.
    pub(crate) fn original(
        root: PathBuf,
        path: PathBuf,
        selected: fs::File,
    ) -> Result<Self, Error> {
        use std::os::fd::AsRawFd;
        // SAFETY: selected owns the descriptor throughout this read-only query.
        let flags = unsafe { libc::fcntl(selected.as_raw_fd(), libc::F_GETFL) };
        // SAFETY: same borrowed descriptor, no variadic argument required.
        let descriptor = unsafe { libc::fcntl(selected.as_raw_fd(), libc::F_GETFD) };
        let meta = selected.metadata().map_err(changed)?;
        if descriptor < 0
            || descriptor & libc::FD_CLOEXEC == 0
            || flags < 0
            || flags & libc::O_ACCMODE != libc::O_RDONLY
            || !meta.is_file()
            || !root.is_absolute()
            || !path.starts_with(&root)
            || path.canonicalize().map_err(changed)? != path
            || identity(&meta)? != identity(&fs::symlink_metadata(&path).map_err(changed)?)?
        {
            return Err(Error::Denied);
        }
        Ok(Self {
            selected: Some((Arc::new(selected), identity(&meta)?)),
            root,
            path,
            reference: false,
            attach: true,
        })
    }
}
fn changed(_: std::io::Error) -> Error {
    Error::Changed
}
fn identity(meta: &Metadata) -> Result<Vec<u8>, Error> {
    let mut v = meta.len().to_le_bytes().to_vec();
    v.extend(
        meta.modified()
            .map_err(changed)?
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Error::Changed)?
            .as_nanos()
            .to_le_bytes(),
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        v.extend(meta.dev().to_le_bytes());
        v.extend(meta.ino().to_le_bytes());
    }
    Ok(v)
}
pub(super) fn file(
    ctx: &Context,
    path: &Path,
    reference: bool,
    range: Option<std::ops::Range<usize>>,
) -> Result<(Summary, Value, Vec<u8>), Error> {
    let grant = ctx
        .files
        .iter()
        .find(|g| g.path == path && if reference { g.reference } else { g.attach })
        .ok_or(Error::Denied)?;
    if !path.is_absolute() || !grant.root.is_absolute() {
        return Err(Error::Denied);
    }
    if reference && !grant.attach {
        if path.as_os_str() != grant.path.as_os_str() {
            return Err(Error::Denied);
        }
        #[cfg(windows)]
        let (proof, directory) = grant.windows_proof()?;
        #[cfg(unix)]
        let (proof, directory) = (
            grant.path_proof()?,
            path.symlink_metadata().map_err(changed)?.is_dir(),
        );
        return path_literal(ctx, path, directory, proof.to_vec());
    }
    let root = grant.root.canonicalize().map_err(changed)?;
    let real = path.canonicalize().map_err(changed)?;
    if !real.starts_with(&root) || !path.starts_with(&grant.root) {
        return Err(Error::Denied);
    }
    let meta = fs::symlink_metadata(&real).map_err(changed)?;
    if !meta.is_file() && !(reference && meta.is_dir()) {
        return Err(Error::Denied);
    }
    let stamp = identity(&meta)?;
    let mut proof = real.as_os_str().as_encoded_bytes().to_vec();
    proof.extend(&stamp);
    if reference {
        return path_literal(ctx, path, meta.is_dir(), proof);
    }
    if meta.len() > ctx.limits.bytes as u64 {
        return Err(Error::Limit);
    }
    #[cfg(unix)]
    if let Some((handle, selected_stamp)) = &grant.selected {
        use std::os::unix::fs::FileExt;
        // Read the granted object, never reopen a client-controlled name.
        if range.is_some()
            || selected_stamp != &stamp
            || path != real
            || identity(&handle.metadata().map_err(changed)?)? != stamp
        {
            return Err(Error::Changed);
        }
        let mut bytes = vec![0; meta.len() as usize];
        handle.read_exact_at(&mut bytes, 0).map_err(changed)?;
        if identity(&handle.metadata().map_err(changed)?)? != stamp
            || identity(&fs::symlink_metadata(path).map_err(changed)?)? != stamp
            || path.canonicalize().map_err(changed)? != real
        {
            return Err(Error::Changed);
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(Error::Denied)?;
        let (summary, block) = attachment(ctx, name, &bytes, false)?;
        return Ok((summary, block, proof));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let mut handle = options.open(&real).map_err(|_| Error::Denied)?;
    let check = |handle: &fs::File| -> Result<(), Error> {
        let current = handle.metadata().map_err(changed)?;
        if !current.is_file()
            || identity(&current)? != stamp
            || path.canonicalize().map_err(changed)? != real
        {
            return Err(Error::Changed);
        }
        Ok(())
    };
    check(&handle)?;
    let mut bytes = vec![];
    (&mut handle)
        .take(meta.len().saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(changed)?;
    check(&handle)?;
    if bytes.len() as u64 != meta.len() {
        return Err(Error::Changed);
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(Error::Denied)?;
    if let Some(range) = range {
        let content = std::str::from_utf8(&bytes).map_err(|_| Error::Unsupported)?;
        let selected = content
            .get(range)
            .filter(|s| known(s))
            .ok_or(Error::Changed)?;
        let text = format!("文件选段：{selected}");
        proof.extend(Sha256::digest(&bytes));
        return Ok((
            Summary {
                name: name.into(),
                kind: "文件选段",
                count: 1,
                bytes: text.len(),
                text: Some(text.clone()),
            },
            literal(ctx, text)?,
            proof,
        ));
    }
    let (summary, block) = attachment(ctx, name, &bytes, false)?;
    Ok((summary, block, proof))
}

pub(super) fn snapshot(ctx: &Context, name: &str, image: &ImageBytes) -> Result<(Summary, Value), Error> {
    attachment(ctx, name, image.checked()?, true)
}

fn attachment(
    ctx: &Context,
    name: &str,
    data: &[u8],
    validated_image: bool,
) -> Result<(Summary, Value), Error> {
    if data.len() > ctx.limits.bytes {
        return Err(Error::Limit);
    }
    let mime = if data.starts_with(b"\x89PNG\r\n\x1a\n")
        && data.get(12..16) == Some(b"IHDR")
        && data.ends_with(b"IEND\xaeB`\x82")
    {
        "image/png"
    } else if data.starts_with(&[255, 216, 255]) && data.ends_with(&[255, 217]) {
        "image/jpeg"
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        "image/gif"
    } else if !validated_image && data.starts_with(b"%PDF-") {
        "application/pdf"
    } else {
        return Err(Error::Unsupported);
    };
    let pdf = mime == "application/pdf";
    if !ctx.limits.mime.iter().any(|s| s == mime)
        || pdf && ctx.target.provider != ProviderId::Claude
    {
        return Err(Error::Unsupported);
    }
    if !pdf {
        super::raster::validate(mime, data)?;
        if !validated_image && !super::valid_image(data, ctx.limits.bytes) {
            return Err(Error::Unsupported);
        }
    }
    let encoded = STANDARD.encode(data);
    let block = match ctx.target.provider {
        ProviderId::Claude => {
            json!({"type":if pdf{"document"}else{"image"},"source":{"type":"base64","media_type":mime,"data":encoded}})
        }
        ProviderId::Codex => json!({"type":"image","url":format!("data:{mime};base64,{encoded}")}),
        ProviderId::Antigravity | ProviderId::Dsh => {
            json!({"type":"image","data":encoded,"mimeType":mime})
        }
    };
    Ok((
        Summary {
            name: name.into(),
            kind: mime,
            count: 1,
            bytes: data.len(),
            text: None,
        },
        block,
    ))
}

fn path_literal(
    ctx: &Context,
    path: &Path,
    directory: bool,
    proof: Vec<u8>,
) -> Result<(Summary, Value, Vec<u8>), Error> {
    let name = path
        .to_str()
        .filter(|s| !s.chars().any(char::is_control))
        .ok_or(Error::Denied)?
        .to_owned();
    let text = format!("仅引用路径：{}", json!(name));
    return Ok((
        Summary {
            name,
            kind: if directory {
                "目录路径"
            } else {
                "文件路径"
            },
            count: 1,
            bytes: text.len(),
            text: Some(text.clone()),
        },
        literal(ctx, text)?,
        proof,
    ));
}
