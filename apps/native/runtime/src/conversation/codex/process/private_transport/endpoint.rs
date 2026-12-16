use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub(super) struct Endpoint {
    pub(super) path: PathBuf,
    pub(super) address: String,
}

pub(super) fn socket_address(path: &Path) -> io::Result<String> {
    // Darwin sun_path is 104 bytes including NUL. Never truncate or use a
    // relative fallback: the terminal may start in a different directory.
    let text = path.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    if !path.is_absolute() || text.len() >= 104 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(format!("unix://{text}"))
}

#[cfg(unix)]
pub(super) fn default_root() -> io::Result<PathBuf> {
    fs::canonicalize("/tmp")
}

#[cfg(windows)]
pub(super) fn default_root() -> io::Result<PathBuf> {
    Err(io::ErrorKind::InvalidInput.into())
}

pub(super) fn validate_root(root: &Path) -> io::Result<()> {
    if !root.is_absolute()
        || root
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    platform::validate(root)
}

impl Endpoint {
    pub(super) fn new(root: &Path) -> io::Result<Self> {
        validate_root(root)?;
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| io::ErrorKind::Other)?;
        let dir = root.join(format!("mt-{:032x}", u128::from_le_bytes(nonce)));
        let path = dir.join("s");
        let address = socket_address(&path)?;
        platform::create(&dir)?;
        Ok(Self { path, address })
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(self.path.parent().unwrap());
    }
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    pub(super) fn validate(root: &Path) -> io::Result<()> {
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        for dir in root.ancestors() {
            let meta = fs::symlink_metadata(dir)?;
            let trusted_tmp = meta.uid() == 0 && meta.mode() & 0o1000 != 0;
            if !meta.is_dir()
                || (meta.uid() != 0 && meta.uid() != uid)
                || (!trusted_tmp
                    && (meta.mode() & 0o022 != 0 || (dir == root && meta.uid() != uid)))
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        Ok(())
    }
    pub(super) fn create(dir: &Path) -> io::Result<()> {
        fs::DirBuilder::new().mode(0o700).create(dir)
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::{
        os::windows::{ffi::OsStrExt, fs::MetadataExt},
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            },
            GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_USER, TokenUser,
        },
        Storage::FileSystem::{
            CreateDirectoryW, FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW, GetVolumeInformationW,
        },
    };

    pub(super) fn validate(root: &Path) -> io::Result<()> {
        use std::path::{Component, Prefix};
        let mut parts = root.components();
        let Some(Component::Prefix(prefix)) = parts.next() else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        let Prefix::Disk(letter) = prefix.kind() else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        for part in parts {
            if let Component::Normal(name) = part {
                let name = name.to_str().ok_or(io::ErrorKind::InvalidInput)?;
                if name.ends_with(['.', ' ']) || name.contains([':', '\0']) {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
            }
        }
        let drive = [letter as u16, 58, 92, 0];
        let mut flags = 0;
        // Require DRIVE_FIXED and FILE_PERSISTENT_ACLS before relying on the DACL.
        // SAFETY: drive is NUL terminated; only the flags output is requested.
        unsafe {
            if GetDriveTypeW(drive.as_ptr()) != 3
                || GetVolumeInformationW(
                    drive.as_ptr(),
                    null_mut(),
                    0,
                    null_mut(),
                    null_mut(),
                    &mut flags,
                    null_mut(),
                    0,
                ) == 0
                || flags & 8 == 0
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        let mut current = PathBuf::new();
        for part in root.components() {
            current.push(part);
            if matches!(part, Component::Normal(_)) {
                let meta = fs::symlink_metadata(&current)?;
                if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
            }
        }
        Ok(())
    }

    pub(super) fn create(dir: &Path) -> io::Result<()> {
        // TokenUser plus SECURITY_MAX_SID_SIZE, aligned for TOKEN_USER.
        let mut token = [0usize; 32];
        let mut returned = 0;
        let mut sid = null_mut();
        let mut descriptor = null_mut();
        let path: Vec<_> = dir.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: -4 is the documented GetCurrentProcessToken pseudo-handle.
        // SID points into token while converting; both Win32 allocated strings/
        // descriptors are freed after their last use. CreateDirectoryW applies
        // the protected DACL atomically and fails on any pre-existing entry.
        unsafe {
            if GetTokenInformation(
                (-4isize) as _,
                TokenUser,
                token.as_mut_ptr().cast(),
                size_of_val(&token) as u32,
                &mut returned,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let user = &*token.as_ptr().cast::<TOKEN_USER>();
            if ConvertSidToStringSidW(user.User.Sid, &mut sid) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut len = 0;
            while *sid.add(len) != 0 {
                len += 1;
            }
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(sid, len));
            LocalFree(sid.cast());
            // Elevated tokens may otherwise default to the Administrators group.
            // Codex checks the owner as well as the private ACL before binding.
            let sddl: Vec<_> = format!("O:{text}D:P(A;OICI;FA;;;{text})\0")
                .encode_utf16()
                .collect();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut descriptor,
                null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            let result = if CreateDirectoryW(path.as_ptr(), &attributes) == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            };
            LocalFree(descriptor);
            result
        }
    }
}
