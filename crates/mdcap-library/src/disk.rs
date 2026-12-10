//! Windows file attributes, directory flush and volume identity.

use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
};
use windows::{
    Win32::{Foundation::HANDLE, Storage::FileSystem::*},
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
    volume(a)
        .ok()
        .zip(volume(b).ok())
        .is_some_and(|(a, b)| a == b)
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

pub(super) fn open_for_removal(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .access_mode(FILE_GENERIC_READ.0 | DELETE.0)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
}

pub(super) fn remove_by_handle(file: &File) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: The handle was opened with DELETE. The initialized disposition has the required size.
    unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfo,
            (&raw const info).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }.map_err(os_error)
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
    let mut path: Vec<u16> = path.as_os_str().encode_wide().collect();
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
