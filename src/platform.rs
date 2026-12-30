use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct FileIdentity(pub u64, pub u128);

pub fn is_redirected(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

pub fn is_placeholder(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & (0x1000 | 0x40000 | 0x400000) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = metadata;
        false
    }
}

pub fn plain_metadata(path: &Path) -> io::Result<fs::Metadata> {
    // Check every ancestor before accessing the child. No content is opened through a known redirect.
    for ancestor in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let metadata = fs::symlink_metadata(ancestor)?;
        if is_redirected(&metadata) || is_placeholder(&metadata) {
            return Err(io::Error::other(
                "Ссылка, reparse point или облачный placeholder: обход пропущен",
            ));
        }
    }
    fs::symlink_metadata(path)
}

#[cfg(windows)]
pub fn identity(path: &Path) -> Option<FileIdentity> {
    use std::{mem::MaybeUninit, os::windows::ffi::OsStrExt};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdInfo, GetFileInformationByHandle,
            GetFileInformationByHandleEx, OPEN_EXISTING,
        },
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // The handle never follows the final reparse point and carries no write access.
    unsafe {
        let handle = CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut full = MaybeUninit::<FILE_ID_INFO>::uninit();
        if GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            full.as_mut_ptr().cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        ) != 0
        {
            let full = full.assume_init();
            CloseHandle(handle);
            let id = u128::from_le_bytes(full.FileId.Identifier);
            return (id != 0 && id != u128::MAX)
                .then_some(FileIdentity(full.VolumeSerialNumber, id));
        }
        let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        let ok = GetFileInformationByHandle(handle, info.as_mut_ptr());
        CloseHandle(handle);
        if ok == 0 {
            return None;
        }
        let info = info.assume_init();
        let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
        if index == 0 || index == u64::MAX {
            return None;
        }
        Some(FileIdentity(
            info.dwVolumeSerialNumber as u64,
            index as u128,
        ))
    }
}

#[cfg(unix)]
pub fn identity(path: &Path) -> Option<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path)
        .ok()
        .map(|m| FileIdentity(m.dev(), m.ino() as u128))
}

#[cfg(not(any(windows, unix)))]
pub fn identity(_: &Path) -> Option<FileIdentity> {
    None
}

pub fn stable_id(path: &Path) -> String {
    match identity(path) {
        Some(FileIdentity(volume, file)) => format!("{volume:x}:{file:x}"),
        None => format!("path:{}", path.display()),
    }
}

pub fn normalized(path: &Path) -> PathBuf {
    // canonicalize is only used after no-follow checks, never as deletion authorization.
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub fn local_path(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
    }
    #[cfg(not(windows))]
    {
        path.is_absolute()
    }
}

pub fn atomic_write(path: &Path, contents: &[u8]) -> io::Result<()> {
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    {
        use std::io::Write;
        let mut file = fs::File::create(&temporary)?;
        file.write_all(contents)?;
        file.sync_all()?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };
        let from: Vec<u16> = temporary.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        if unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(not(windows))]
    fs::rename(temporary, path)?;
    Ok(())
}

pub fn open_folder(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        std::process::Command::new("explorer.exe")
            .arg(path)
            .spawn()
            .map(|_| ())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err(io::Error::other("Поддерживается Windows"))
    }
}

#[derive(Clone, Debug)]
pub struct Drive {
    pub path: PathBuf,
    pub free: u64,
    pub total: u64,
    pub removable: bool,
}

pub fn drives() -> Vec<Drive> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{
            GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
        };
        let mut result = vec![];
        let mask = unsafe { GetLogicalDrives() };
        for letter in b'A'..=b'Z' {
            if mask & (1 << (letter - b'A')) == 0 {
                continue;
            }
            let path = format!("{}:\\", letter as char);
            let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
            // Fixed and removable local volumes only. Network and optical drives are not probed.
            if kind != 2 && kind != 3 {
                continue;
            }
            let (mut free, mut total, mut available) = (0, 0, 0);
            unsafe {
                GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free);
            }
            result.push(Drive {
                path: path.into(),
                free: available,
                total,
                removable: kind == 2,
            });
        }
        result
    }
    #[cfg(not(windows))]
    {
        vec![]
    }
}

/// Resolve ordinary directory symlinks/junctions using their stored target only.
/// Cloud/opaque reparse providers are never opened or hydrated.
pub fn resolve_directory(path: &Path) -> io::Result<PathBuf> {
    let mut current = path.to_path_buf();
    let mut seen = std::collections::HashSet::new();
    let mut links = std::collections::HashSet::new();
    loop {
        if !seen.insert(current.clone()) {
            return Err(io::Error::other("Цикл ссылок"));
        }
        let mut redirect = None;
        for ancestor in current.ancestors().collect::<Vec<_>>().into_iter().rev() {
            let metadata = fs::symlink_metadata(ancestor)?;
            if is_placeholder(&metadata) {
                return Err(io::Error::other("Облачный placeholder"));
            }
            if is_redirected(&metadata) {
                if let Some(id) = identity(ancestor)
                    && !links.insert(id)
                {
                    return Err(io::Error::other("Цикл физических ссылок"));
                }
                redirect = Some(ancestor.to_path_buf());
                break;
            }
        }
        if let Some(link) = redirect {
            let target = fs::read_link(&link)?;
            let target = if target.is_absolute() {
                target
            } else {
                link.parent().unwrap_or(&link).join(target)
            };
            current = target.join(current.strip_prefix(&link).unwrap_or(Path::new("")));
        } else {
            let metadata = plain_metadata(&current)?;
            if !metadata.is_dir() {
                return Err(io::Error::other("Не каталог"));
            }
            return Ok(normalized(&current));
        }
    }
}
