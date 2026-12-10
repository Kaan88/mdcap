//! Windows file attributes, directory flush and volume identity.

use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
};
use windows::{
    Win32::{Foundation::{HANDLE, MAX_PATH}, Storage::FileSystem::*},
    core::PCWSTR,
};

pub(super) fn create_temp(path: &Path, hidden: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    if hidden {
        options.attributes(FILE_ATTRIBUTE_HIDDEN.0);
    }
    options.open(path)
}

pub(super) fn reveal(path: &Path) -> io::Result<()> {
    let path = wide(path)?;
    // SAFETY: The path is terminated and remains live during the call.
    unsafe { SetFileAttributesW(PCWSTR(path.as_ptr()), FILE_ATTRIBUTE_NORMAL) }.map_err(os_error)
}

pub(super) fn sync_dir(path: &Path) -> io::Result<()> {
    let directory = OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)?;
    // SAFETY: The file owns a live directory handle for the duration of the call.
    unsafe { FlushFileBuffers(HANDLE(directory.as_raw_handle())) }.map_err(os_error)
}

pub(super) fn same_volume(a: &Path, b: &Path) -> bool {
    volumes_share(a, b).unwrap_or(false)
}

/// Whether two paths are on one volume; `None` when a volume of either cannot be named.
pub(super) fn volumes_share(a: &Path, b: &Path) -> Option<bool> {
    Some(volume(a).ok()? == volume(b).ok()?)
}

pub(super) fn file_identity(file: &File) -> io::Result<(u64, u128)> {
    let mut info = FILE_ID_INFO::default();
    // SAFETY: The handle is live and the output buffer is a writable FILE_ID_INFO.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    }
    .map_err(os_error)?;
    Ok((
        info.VolumeSerialNumber,
        u128::from_le_bytes(info.FileId.Identifier),
    ))
}

/// The file's identity when its volume keeps file IDs across a rename, so that a renamed file
/// can be recognised again. `None` on a volume where a rename may change the ID (FAT, exFAT)
/// and when neither the file system nor the ID can be read.
pub(super) fn stable_file_identity(file: &File) -> Option<(u64, u128)> {
    let mut name = [0u16; MAX_PATH as usize + 1];
    // SAFETY: The handle is live and the name buffer is writable for its whole length.
    unsafe {
        GetVolumeInformationByHandleW(
            HANDLE(file.as_raw_handle()),
            None,
            None,
            None,
            None,
            Some(&mut name),
        )
    }
    .ok()?;
    let len = name.iter().position(|&unit| unit == 0).unwrap_or(name.len());
    keeps_file_ids(&String::from_utf16_lossy(&name[..len]))
        .then(|| file_identity(file).ok())
        .flatten()
}

/// Whether a file system keeps a file's ID when the file is renamed inside a volume. FAT and
/// exFAT derive the ID from the directory entry, which a rename can move.
pub(super) fn keeps_file_ids(file_system: &str) -> bool {
    ["NTFS", "ReFS"].iter().any(|s| s.eq_ignore_ascii_case(file_system))
}

fn volume(path: &Path) -> io::Result<Vec<u16>> {
    let path = wide(&path.canonicalize()?)?;
    let mut mount = vec![0; 32_768];
    let mut name = vec![0; 128];
    // SAFETY: The paths are terminated and the APIs receive valid writable buffers.
    unsafe {
        GetVolumePathNameW(PCWSTR(path.as_ptr()), &mut mount).map_err(os_error)?;
        GetVolumeNameForVolumeMountPointW(PCWSTR(mount.as_ptr()), &mut name).map_err(os_error)?;
    }
    Ok(name)
}

fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let absolute =
        path.canonicalize().or_else(|_| {
            let parent = path
                .parent()
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Path has no parent"))?
                .canonicalize()?;
            Ok::<_, io::Error>(parent.join(
                path.file_name().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "Path has no name")
                })?,
            ))
        })?;
    let mut path: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    if path.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid Windows path",
        ));
    }
    path.push(0);
    Ok(path)
}

fn os_error(error: windows::core::Error) -> io::Error {
    if error.code().0 as u32 >> 16 == 0x8007 {
        io::Error::from_raw_os_error(error.code().0 & 0xffff)
    } else {
        io::Error::other(error)
    }
}
