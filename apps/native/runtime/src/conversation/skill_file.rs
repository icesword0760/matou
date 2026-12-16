//! Shared file identity, content version and Windows read lease for local SKILL.md files.
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    path::Path,
};

const LIMIT: u64 = 128 * 1024;

#[derive(PartialEq, Eq)]
pub(super) struct Version {
    identity: (u64, u64),
    digest: [u8; 32],
}

// Keep ancestors open too: otherwise a parent rename could redirect the same path.
pub(super) struct Lease {
    _handles: Vec<File>,
    pub version: Version,
    pub description: String,
}

pub(super) fn same_path(expected: &Path, reported: &str) -> bool {
    let Some(value) = expected.to_str() else {
        return false;
    };
    // Windows canonicalization may add a verbatim prefix. Never fold case,
    // normalize parent components, or resolve an announced link here.
    #[cfg(windows)]
    let (value, reported) = (
        value.strip_prefix(r"\\?\").unwrap_or(value),
        reported.strip_prefix(r"\\?\").unwrap_or(reported),
    );
    value == reported
}

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A namespaced plugin skill has two simple names. Neither can be a
/// relative path or an unqualified alias.
pub(super) fn plugin_skill(name: &str) -> Option<(&str, &str)> {
    let (plugin, leaf) = name.split_once(':')?;
    (valid_name(plugin) && valid_name(leaf)).then_some((plugin, leaf))
}

// The provider must authorize the root and match its own discovery before calling this.
pub(super) fn read(path: &str, name: &str) -> Option<Lease> {
    if !valid_name(name) { return None; }
    let (declared, lease) = inspect(path, false)?;
    (declared == name).then_some(lease?)
}

// A directory can use a different name from its declaration. Report
// non-simple declarations for collision checks, never for execution.
pub(super) fn inspect(path: &str, allow_folded: bool) -> Option<(String, Option<Lease>)> {
    if path.len() > 2048 || !Path::new(path).is_absolute() {
        return None;
    }
    let (handles, identity) = open(Path::new(path))?;
    let file = handles.last()?;
    let size = file.metadata().ok()?.len();
    if !(1..=LIMIT).contains(&size) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != size {
        return None;
    }
    // Deliberately accept only simple front matter with an unambiguous native name.
    let mut lines = std::str::from_utf8(&bytes).ok()?.lines().peekable();
    if lines.next()? != "---" {
        return None;
    }
    let mut name = None;
    let mut simple = true;
    let mut description = None;
    loop {
        let line = lines.next()?;
        if line == "---" {
            break;
        }
        if let Some(value) = line.strip_prefix("name:") {
            if name.is_some() { return None; }
            name = Some(value.trim());
        } else if let Some(value) = line.strip_prefix("description:") {
            if description.is_some() || value.trim().is_empty() {
                return None;
            }
            if allow_folded && value.trim() == ">-" {
                // Bundled ACP descriptions use one plain paragraph with
                // exactly two spaces of indentation, followed by the fence.
                let mut paragraph = String::new();
                while let Some(line) = lines.next_if(|l| l.starts_with("  ")) {
                    let part = &line[2..];
                    if part.is_empty() || part.trim() != part || part.chars().any(char::is_control) {
                        simple = false;
                    }
                    if !paragraph.is_empty() { paragraph.push(' '); }
                    paragraph.push_str(part);
                }
                simple &= !paragraph.is_empty() && lines.peek() == Some(&"---");
                description = Some(paragraph);
            } else {
                description = Some(value.trim().to_owned());
            }
        } else if !line.trim().is_empty() {
            simple = false;
        }
    }
    let raw = name?;
    let name = raw.trim_matches(['\'', '"']).to_owned();
    if !simple || raw != name || !valid_name(&name)
        || !lines.any(|line| !line.trim().is_empty()) || description.is_none() {
        return Some((name, None));
    }
    Some((name, Some(Lease {
        _handles: handles,
        description: description?,
        version: Version {
            identity,
            digest: Sha256::digest(bytes).into(),
        },
    })))
}

type Opened = (Vec<File>, (u64, u64));

#[cfg(windows)]
fn open(path: &Path) -> Option<Opened> {
    use std::os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    };
    use std::path::{Component, PathBuf, Prefix};
    use windows_sys::Win32::Storage::FileSystem::*;
    let mut components = path.components();
    let Component::Prefix(prefix) = components.next()? else {
        return None;
    };
    let drive = match prefix.kind() {
        Prefix::Disk(d) | Prefix::VerbatimDisk(d) => d,
        _ => return None,
    };
    let root = [drive as u16, 58, 92, 0];
    // SAFETY: root is a terminated UTF-16 drive path.
    if unsafe { GetDriveTypeW(root.as_ptr()) } != 3 || components.next()? != Component::RootDir {
        return None;
    }
    let mut current = PathBuf::from(prefix.as_os_str());
    current.push("\\");
    let mut handles = Vec::new();
    for component in components {
        let Component::Normal(part) = component else {
            return None;
        };
        let s = part.to_str()?;
        if s.ends_with(['.', ' ']) || s.contains(':') || handles.len() >= 48 {
            return None;
        }
        current.push(part);
        let leaf = current == path;
        let mut options = File::options();
        options
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
        // Attributes-only handles do not participate in Windows sharing checks.
        if !leaf {
            options.access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES);
        }
        let file = options.open(&current).ok()?;
        let meta = file.metadata().ok()?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || (if leaf {
                !meta.is_file()
            } else {
                !meta.is_dir()
            })
        {
            return None;
        }
        handles.push(file);
    }
    if current.as_os_str() != path.as_os_str() {
        return None;
    }
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file remains owned by handles and info is writable for the call.
    if unsafe { GetFileInformationByHandle(handles.last()?.as_raw_handle(), &mut info) } == 0
        || info.nNumberOfLinks != 1
    {
        return None;
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    (index != 0).then_some((handles, (info.dwVolumeSerialNumber.into(), index)))
}

// Test the version comparison and routing with temporary files, not a Unix lock claim.
#[cfg(all(test, unix))]
fn open(path: &Path) -> Option<Opened> {
    use std::os::unix::fs::MetadataExt;
    if path.canonicalize().ok()? != path {
        return None;
    }
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    (meta.is_file() && meta.nlink() == 1).then_some((vec![file], (meta.dev(), meta.ino())))
}

#[cfg(not(any(windows, all(test, unix))))]
fn open(_: &Path) -> Option<Opened> {
    None
}
