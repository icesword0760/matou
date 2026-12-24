//! Local NTFS only. Pin every ancestor against rename and writes while
//! opening the next component. No file data is read, even for read checks.
use super::*;
use std::{
    fs::File,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Component, Prefix},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        Authorization::{ConvertSidToStringSidW, GetSecurityInfo, SE_FILE_OBJECT},
        *,
    },
    Storage::FileSystem::*,
};

type Node = (u64, u64);
struct Chain {
    handles: Vec<File>,
    node: Node,
    directory: bool,
    proof: [u8; 32],
}

fn open(path: &Path, database: bool, workspace: &Path) -> Result<Chain, Error> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(Error::Denied);
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return Err(Error::Denied);
    };
    if parts.next() != Some(Component::RootDir) {
        return Err(Error::Denied);
    }
    let drive = [letter as u16, 58, 92, 0];
    let mut fs = [0u16; 32];
    let mut device = [0u16; 512];
    let dos = [letter as u16, 58, 0];
    // SAFETY: both drive strings are terminated, output lengths are in WCHARs.
    unsafe {
        if QueryDosDeviceW(dos.as_ptr(), device.as_mut_ptr(), device.len() as u32) == 0
            || !String::from_utf16_lossy(&device)
                .split('\0')
                .next()
                .is_some_and(|s| {
                    s.strip_prefix(r"\Device\HarddiskVolume")
                        .is_some_and(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()))
                })
            || GetDriveTypeW(drive.as_ptr()) != 3
            || GetVolumeInformationW(
                drive.as_ptr(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                fs.as_mut_ptr(),
                fs.len() as u32,
            ) == 0
            || !fs.starts_with(&[78, 84, 70, 83, 0])
        {
            return Err(Error::Denied);
        }
    }
    let mut current = PathBuf::from(prefix.as_os_str());
    current.push("\\");
    let mut handles = vec![];
    let mut node = (0, 0);
    let mut directory = false;
    let mut hash = Sha256::new();
    for part in parts {
        let Component::Normal(name) = part else {
            return Err(Error::Denied);
        };
        let name = name.to_str().ok_or(Error::Denied)?;
        if name.ends_with(['.', ' '])
            || name.contains(':')
            || name.chars().any(char::is_control)
            || handles.len() >= 64
        {
            return Err(Error::Denied);
        }
        current.push(name);
        let leaf = current == path;
        let mut options = File::options();
        options.custom_flags(
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
        );
        if database && leaf {
            options
                .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
        } else {
            options
                .access_mode(FILE_READ_ATTRIBUTES | FILE_READ_DATA)
                .share_mode(FILE_SHARE_READ);
        }
        let file = options.open(&current).map_err(changed)?;
        let meta = file.metadata().map_err(changed)?;
        directory = meta.is_dir();
        let attrs = meta.file_attributes();
        if attrs & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_DEVICE)
            != 0
            || (!database
                && current.starts_with(workspace)
                && (attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0
                    || name.starts_with('.')))
            || (!directory && !(leaf && meta.is_file()))
        {
            return Err(Error::Denied);
        }
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: file stays open and info is a writable object of the required type.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
            || (!directory && info.nNumberOfLinks != 1)
        {
            return Err(Error::Denied);
        }
        let volume = u64::from(info.dwVolumeSerialNumber);
        let id = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        if volume == 0 || id == 0 || (node.0 != 0 && node.0 != volume) {
            return Err(Error::Denied);
        }
        node = (volume, id);
        hash.update(volume.to_le_bytes());
        hash.update(id.to_le_bytes());
        hash.update(attrs.to_le_bytes());
        if leaf {
            hash.update(meta.last_write_time().to_le_bytes());
            hash.update(meta.file_size().to_le_bytes());
        }
        handles.push(file);
    }
    if handles.is_empty() || current.as_os_str() != path.as_os_str() {
        return Err(Error::Denied);
    }
    hash.update(path.as_os_str().as_encoded_bytes());
    Ok(Chain {
        handles,
        node,
        directory,
        proof: hash.finalize().into(),
    })
}
impl Grant {
    /// Pin each ordinary NTFS component until the desktop has copied the
    /// selected bytes. Never reopen a name after checking the selected object.
    pub(crate) fn windows_selected_image(path: &Path) -> Result<(Vec<File>, [u8; 32]), Error> {
        let chain = open(path, false, path)?;
        if chain.directory {
            return Err(Error::Denied);
        }
        Ok((chain.handles, chain.proof))
    }
    pub(crate) fn windows_directory(path: &Path) -> Result<(Vec<File>, Node), Error> {
        let chain = open(path, false, path)?;
        if !chain.directory {
            return Err(Error::Denied);
        }
        Ok((chain.handles, chain.node))
    }
    pub(super) fn windows_proof(&self) -> Result<([u8; 32], bool), Error> {
        if self.attach
            || !self.reference
            || self.selected.is_some()
            || self.path == self.root
            || !self.visible_relative_path()
        {
            return Err(Error::Denied);
        }
        let chain = open(&self.path, false, &self.root)?;
        Ok((chain.proof, chain.directory))
    }
    pub(crate) fn path_proof(&self) -> Result<[u8; 32], Error> {
        Ok(self.windows_proof()?.0)
    }
    pub(crate) fn windows_database(path: &Path) -> Result<(String, Node), Error> {
        let chain = open(path, true, path)?;
        Self::windows_owner(chain, false)
    }
    pub(crate) fn windows_workspace(path: &Path) -> Result<(String, Node), Error> {
        Self::windows_owner(open(path, true, path)?, true)
    }
    fn windows_owner(chain: Chain, directory: bool) -> Result<(String, Node), Error> {
        if chain.directory != directory {
            return Err(Error::Denied);
        }
        let file = chain.handles.last().ok_or(Error::Denied)?;
        let mut token = [0usize; 32];
        let mut len = 0;
        let mut owner = null_mut();
        let mut sd = null_mut();
        let mut sid = null_mut();
        // SAFETY: process token pseudo-handle, aligned TOKEN_USER buffer and live
        // file handle. Owner belongs to sd; the converted string is separately owned.
        unsafe {
            if GetTokenInformation(
                (-4isize) as _,
                TokenUser,
                token.as_mut_ptr().cast(),
                size_of_val(&token) as u32,
                &mut len,
            ) == 0
                || GetSecurityInfo(
                    file.as_raw_handle(),
                    SE_FILE_OBJECT,
                    OWNER_SECURITY_INFORMATION,
                    &mut owner,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    &mut sd,
                ) != 0
            {
                return Err(Error::Denied);
            }
            let user = (*token.as_ptr().cast::<TOKEN_USER>()).User.Sid;
            let mut same = !owner.is_null() && EqualSid(owner, user) != 0;
            if !same && !owner.is_null() {
                let mut owner_buf = [0usize; 32];
                let mut owner_len = 0;
                if GetTokenInformation(
                    (-4isize) as _,
                    TokenOwner,
                    owner_buf.as_mut_ptr().cast(),
                    size_of_val(&owner_buf) as u32,
                    &mut owner_len,
                ) != 0
                {
                    let token_owner = (*owner_buf.as_ptr().cast::<TOKEN_OWNER>()).Owner;
                    same = !token_owner.is_null() && EqualSid(owner, token_owner) != 0;
                }
            }
            if !same
                && !owner.is_null()
                && IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0
            {
                // Under Windows UAC, an administrator running a standard
                // (split-token) desktop process still has BUILTIN\Administrators
                // in TokenGroups, while folders/DBs created from elevated
                // shells or secondary drives are owned by BUILTIN\Administrators.
                let mut groups_len = 0u32;
                GetTokenInformation(
                    (-4isize) as _,
                    TokenGroups,
                    null_mut(),
                    0,
                    &mut groups_len,
                );
                if groups_len as usize >= size_of::<TOKEN_GROUPS>() {
                    let words = (groups_len as usize).div_ceil(size_of::<usize>());
                    let mut groups_buf = vec![0usize; words];
                    if GetTokenInformation(
                        (-4isize) as _,
                        TokenGroups,
                        groups_buf.as_mut_ptr().cast(),
                        groups_len,
                        &mut groups_len,
                    ) != 0
                    {
                        let groups = &*(groups_buf.as_ptr().cast::<TOKEN_GROUPS>());
                        let slice = std::slice::from_raw_parts(
                            groups.Groups.as_ptr(),
                            groups.GroupCount as usize,
                        );
                        same = slice.iter().any(|entry| {
                            !entry.Sid.is_null()
                                && IsWellKnownSid(entry.Sid, WinBuiltinAdministratorsSid) != 0
                        });
                    }
                }
            }
            LocalFree(sd.cast());
            if !same || ConvertSidToStringSidW(user, &mut sid) == 0 {
                return Err(Error::Denied);
            }
            let mut n = 0;
            while *sid.add(n) != 0 {
                n += 1;
            }
            let text = String::from_utf16(std::slice::from_raw_parts(sid, n));
            LocalFree(sid.cast());
            Ok((
                format!("windows:{}", text.map_err(|_| Error::Denied)?),
                chain.node,
            ))
        }
    }
}
