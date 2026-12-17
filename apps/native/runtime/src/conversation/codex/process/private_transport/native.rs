//! Format check for the trusted CLI supplied by the host, not proof of publisher identity.
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub(super) fn verify(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    #[cfg(windows)]
    super::endpoint::validate_root(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    #[cfg(unix)]
    let path = fs::canonicalize(path)?;
    #[cfg(windows)]
    let path = path.to_owned();
    if !native(&path)? {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(path)
}

#[cfg(unix)]
fn native(path: &Path) -> io::Result<bool> {
    use std::{io::Read, os::unix::fs::MetadataExt};
    if path.file_name() != Some(std::ffi::OsStr::new("codex"))
        || path.metadata()?.mode() & 0o111 == 0
    {
        return Ok(false);
    }
    let mut header = [0; 32];
    fs::File::open(path)?.read_exact(&mut header)?;
    #[cfg(target_os = "macos")]
    // MH_MAGIC_64, MH_EXECUTE. The distributed CLI is a per-architecture binary.
    return Ok(header[..4] == 0xfeedfacfu32.to_le_bytes() && header[12..16] == 2u32.to_le_bytes());
    #[cfg(not(target_os = "macos"))]
    // ELF executable or position-independent executable.
    return Ok(
        &header[..4] == b"\x7fELF" && matches!(u16::from_ne_bytes([header[16], header[17]]), 2 | 3)
    );
}

#[cfg(windows)]
fn native(path: &Path) -> io::Result<bool> {
    use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetBinaryTypeW};
    if !path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("codex.exe"))
        || path.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Ok(false);
    }
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut kind = 0;
    // SAFETY: NUL-terminated file name and writable DWORD; SCS_64BIT_BINARY.
    Ok(unsafe { GetBinaryTypeW(wide.as_ptr(), &mut kind) } != 0 && kind == 6)
}

// The npm command is a JS launcher. A reconnectable terminal needs the
// actual per-architecture executable, since the launcher has a different PID.
// Resolve only the installed package associated with this exact CLI.
#[cfg(target_os = "macos")]
pub(super) fn npm_binary(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let script = path.canonicalize().ok()?;
    if !script.ends_with("@openai/codex/bin/codex.js") {
        return None;
    }
    let root = script.parent()?.parent()?;
    let metadata = |dir: &Path| -> Option<serde_json::Value> {
        let manifest = dir.join("package.json");
        if !manifest.symlink_metadata().ok()?.is_file()
            || manifest.metadata().ok()?.len() > 256 * 1024
        {
            return None;
        }
        serde_json::from_slice(&fs::read(manifest).ok()?).ok()
    };
    let package = metadata(root)?;
    if package["name"] != "@openai/codex" || package["bin"]["codex"] != "bin/codex.js" {
        return None;
    }
    let (suffix, triple) = match std::env::consts::ARCH {
        "aarch64" => ("darwin-arm64", "aarch64-apple-darwin"),
        "x86_64" => ("darwin-x64", "x86_64-apple-darwin"),
        _ => return None,
    };
    let dir = root.join(format!("node_modules/@openai/codex-{suffix}"));
    if dir.canonicalize().ok()? != dir {
        return None;
    }
    let native = metadata(&dir)?;
    if native["name"] != package["name"]
        || native["version"] != format!("{}-{suffix}", package["version"].as_str()?)
    {
        return None;
    }
    let file = dir.join("vendor").join(triple).join("bin/codex");
    verify(&file).ok().filter(|v| v == &file)
}
