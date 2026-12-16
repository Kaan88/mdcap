//! Windows file attributes, directory flush and volume identity.

use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, MAX_PATH},
        Storage::FileSystem::*,
    },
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
    sync_directory_handle(&directory)
}

pub(super) fn sync_directory_handle(directory: &File) -> io::Result<()> {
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

fn query_info<T: Default>(file: &File, class: FILE_INFO_BY_HANDLE_CLASS) -> io::Result<T> {
    let mut info = T::default();
    // SAFETY: Callers select the class matching T. The handle and output buffer are live.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            class,
            (&raw mut info).cast(),
            size_of::<T>() as u32,
        )
    }
    .map_err(os_error)?;
    Ok(info)
}

pub(super) fn file_standard(file: &File) -> io::Result<FILE_STANDARD_INFO> {
    query_info(file, FileStandardInfo)
}

pub(super) fn file_basic(file: &File) -> io::Result<FILE_BASIC_INFO> {
    query_info(file, FileBasicInfo)
}

pub(super) fn file_allocated(file: &File, standard: &FILE_STANDARD_INFO) -> io::Result<u64> {
    let attributes = file.metadata()?.file_attributes();
    let bytes = if attributes & (FILE_ATTRIBUTE_SPARSE_FILE.0 | FILE_ATTRIBUTE_COMPRESSED.0) != 0 {
        query_info::<FILE_COMPRESSION_INFO>(file, FileCompressionInfo)?.CompressedFileSize
    } else {
        standard.AllocationSize
    };
    u64::try_from(bytes).map_err(io::Error::other)
}

/// An identity for an existing name, even on volumes where renaming changes the ID.
pub(super) fn named_identity(file: &File) -> io::Result<(u64, u128)> {
    if let Ok(identity) = file_identity(file)
        && identity.1 != 0
    {
        return Ok(identity);
    }
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: The file owns the handle and the output structure is writable.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(os_error)?;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    if index == 0 {
        return Err(io::Error::other("The volume returned no file identity"));
    }
    Ok((u64::from(info.dwVolumeSerialNumber), u128::from(index)))
}

pub(super) fn directory_identity(path: &Path) -> io::Result<(u64, u128)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)?;
    named_identity(&file)
}

/// Delete the verified file through its handle. Replacing the pathname after the open
/// cannot redirect the deletion to a different file.
pub(super) fn remove_identified(path: &Path, expected: (u64, u128)) -> io::Result<bool> {
    let file = match OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0 | DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || crate::is_reparse_point(&metadata)
        || named_identity(&file)? != expected
    {
        return Ok(false);
    }
    delete_on_close(&file)?;
    Ok(true)
}

/// Open a file for reading so that nobody can write it while the handle lives. Renaming or
/// deleting it stays allowed: the handle keeps the opened file, whatever its name becomes.
pub(super) fn open_pinned(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
}

/// Open an outgoing file so that it cannot be deleted or written while the handle lives, and
/// so that its last-write time can be set.
pub(super) fn open_pin(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_GENERIC_READ.0 | FILE_WRITE_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
}

/// Open a file to read it and then delete it through the same handle. It fails while anyone
/// holds the file without sharing deletion, and nobody can pin or write the file afterwards.
pub(super) fn open_for_delete(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_GENERIC_READ.0 | DELETE.0)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
}

pub(super) fn is_sharing_violation(error: &io::Error) -> bool {
    error.raw_os_error() == Some(32)
}

/// Delete a small plain file only when `expected` accepts its bytes, through the handle the
/// bytes were read from. While that handle is open nobody can write the file, and replacing
/// the pathname cannot redirect the deletion. Returns whether nothing is left at the path:
/// `true` when the file was absent or deleted, `false` when it was kept.
pub(super) fn remove_verified(
    path: &Path,
    limit: u64,
    expected: impl FnOnce(&[u8]) -> bool,
) -> io::Result<bool> {
    use std::io::Read;
    let file = match open_for_delete(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || crate::is_reparse_point(&metadata) || metadata.len() > limit {
        return Ok(false);
    }
    let mut bytes = Vec::new();
    (&file).take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit || !expected(&bytes) {
        return Ok(false);
    }
    delete_now(&file)?;
    Ok(true)
}

/// Delete the object opened with DELETE access so that its name is free at once, even
/// while another program still reads it. Older systems and file systems without that mode
/// get the ordinary deletion, which frees the name when the last reader closes.
pub(super) fn delete_now(file: &File) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_INFO_EX_FLAGS(
            FILE_DISPOSITION_FLAG_DELETE.0 | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0,
        ),
    };
    // SAFETY: The live handle has DELETE access and disposition is initialized and sized.
    let posix = unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfoEx,
            (&raw const disposition).cast(),
            size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    };
    match posix {
        Ok(()) => Ok(()),
        Err(_) => delete_on_close(file),
    }
}

/// Mark the object already opened with DELETE access for deletion.
pub(super) fn delete_on_close(file: &File) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: The live handle has DELETE access and disposition is initialized and sized.
    unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfo,
            (&raw const disposition).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }
    .map_err(os_error)
}

/// The file's identity when its volume keeps file IDs across a rename, so that a renamed file
/// can be recognised again. `None` on a volume where a rename may change the ID (FAT, exFAT)
/// and when neither the file system nor the ID can be read.
pub(super) fn stable_file_identity(file: &File) -> Option<(u64, u128)> {
    keeps_file_ids(&filesystem_name(file)?)
        .then(|| file_identity(file).ok())
        .flatten()
}

fn filesystem_name(file: &File) -> Option<String> {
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
    let len = name
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(name.len());
    Some(String::from_utf16_lossy(&name[..len]))
}

pub(super) fn volume_root(path: &Path) -> Option<PathBuf> {
    let name = volume(path).ok()?;
    let end = name.iter().position(|&unit| unit == 0)?;
    Some(std::ffi::OsString::from_wide(&name[..end]).into())
}

pub(super) enum FileLookup {
    Found(PathBuf),
    Recycled,
    Missing,
    Unavailable,
}

/// Only a successful lookup on a verified original volume can establish that a file is gone.
pub(super) fn find_file_by_id(volume: &Path, expected: (u64, u128), length: u64) -> FileLookup {
    let open = || {
        OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(volume)
    };
    let Ok(hint) = open() else {
        return FileLookup::Unavailable;
    };
    let Ok((serial, hint_id)) = file_identity(&hint) else {
        return FileLookup::Unavailable;
    };
    if serial != expected.0 {
        return FileLookup::Unavailable;
    }
    let Some(fs) = filesystem_name(&hint) else {
        return FileLookup::Unavailable;
    };
    let ntfs = fs.eq_ignore_ascii_case("NTFS");
    if !(fs.eq_ignore_ascii_case("ReFS") || ntfs && expected.1 <= u128::from(u64::MAX)) {
        return FileLookup::Unavailable;
    }
    let open_id = |id: u128| {
        let (kind, id) = if ntfs {
            (
                FileIdType,
                FILE_ID_DESCRIPTOR_0 {
                    FileId: id as u64 as i64,
                },
            )
        } else {
            (
                ExtendedFileIdType,
                FILE_ID_DESCRIPTOR_0 {
                    ExtendedFileId: FILE_ID_128 {
                        Identifier: id.to_le_bytes(),
                    },
                },
            )
        };
        let descriptor = FILE_ID_DESCRIPTOR {
            dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: kind,
            Anonymous: id,
        };
        // SAFETY: The volume hint is live and the descriptor matches the filesystem. The
        // returned handle is transferred to File and closed once.
        unsafe {
            OpenFileById(
                HANDLE(hint.as_raw_handle()),
                &descriptor,
                FILE_READ_ATTRIBUTES.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            )
            .map(|handle| File::from_raw_handle(handle.0))
            .map_err(os_error)
        }
    };
    let file = match open_id(expected.1) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return FileLookup::Missing,
        // NTFS can report INVALID_PARAMETER for a deleted file reference. Check that the
        // exact same request accepts the volume root's known-live ID before treating it as
        // a stale file reference. The caller also requires evidence the stage was renamed.
        Err(error)
            if ntfs
                && error.kind() == io::ErrorKind::InvalidInput
                && open_id(hint_id)
                    .is_ok_and(|file| file_identity(&file).ok() == Some((serial, hint_id))) =>
        {
            return FileLookup::Missing;
        }
        Err(_) => return FileLookup::Unavailable,
    };

    if !file
        .metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() == length && !crate::is_reparse_point(&meta))
        || file_identity(&file).ok() != Some(expected)
    {
        return FileLookup::Unavailable;
    }
    lookup_path(|format| file_path(&file, format))
}

fn lookup_path(
    file_path: impl Fn(GETFINALPATHNAMEBYHANDLE_FLAGS) -> Option<PathBuf>,
) -> FileLookup {
    let Some(relative) = file_path(VOLUME_NAME_NONE) else {
        return FileLookup::Unavailable;
    };
    if is_recycle_bin_path(&relative) {
        return FileLookup::Recycled;
    }
    file_path(VOLUME_NAME_DOS).map_or(FileLookup::Unavailable, FileLookup::Found)
}

fn file_path(file: &File, format: GETFINALPATHNAMEBYHANDLE_FLAGS) -> Option<PathBuf> {
    let mut name = vec![0; 32_768];
    // SAFETY: The handle is still live and the buffer is writable.
    let count =
        unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut name, format) }
            as usize;
    (count != 0 && count < name.len()).then(|| std::ffi::OsString::from_wide(&name[..count]).into())
}

fn is_recycle_bin_path(path: &Path) -> bool {
    use std::path::Component;
    let mut components = path.components();
    matches!(components.next(), Some(Component::RootDir))
        && matches!(components.next(), Some(Component::Normal(name)) if name.eq_ignore_ascii_case("$Recycle.Bin"))
}

#[cfg(test)]
#[test]
fn the_recycle_bin_must_be_at_the_root_of_the_volume() {
    assert!(is_recycle_bin_path(Path::new(
        r"\$recycle.BIN\S-1-5\$Rclip.mp4"
    )));
    assert!(!is_recycle_bin_path(Path::new(
        r"\Videos\$Recycle.Bin\clip.mp4"
    )));
    assert!(!is_recycle_bin_path(Path::new(
        r"\$Recycle.Bin backup\clip.mp4"
    )));
}

#[cfg(test)]
#[test]
fn a_file_with_only_a_volume_guid_path_stays_pending() {
    let result = lookup_path(|format| {
        if format == VOLUME_NAME_NONE {
            Some(PathBuf::from(r"\Videos\clip.mp4"))
        } else if format == VOLUME_NAME_GUID {
            Some(PathBuf::from(r"\\?\Volume{a}\Videos\clip.mp4"))
        } else {
            None
        }
    });
    assert!(matches!(result, FileLookup::Unavailable));
}

/// Whether a file system keeps a file's ID when the file is renamed inside a volume. FAT and
/// exFAT derive the ID from the directory entry, which a rename can move.
pub(super) fn keeps_file_ids(file_system: &str) -> bool {
    ["NTFS", "ReFS"]
        .iter()
        .any(|s| s.eq_ignore_ascii_case(file_system))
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
    }
    .map_err(os_error)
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
