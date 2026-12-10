//! Durable evidence that both files still match the ones checked before progressive publication.

use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
    time::UNIX_EPOCH,
};

pub(crate) const RECEIPT: &str = ".clip-rewrite-verified";

pub(crate) fn file_identity(file: &File) -> io::Result<(u64, u128)> {
    #[cfg(windows)]
    {
        crate::disk::file_identity(file)
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata()?;
        Ok((metadata.dev(), metadata.ino().into()))
    }
}

fn stamp(file: &File) -> io::Result<String> {
    let (volume, id) = file_identity(file)?;
    let meta = file.metadata()?;
    let modified = meta
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    Ok(format!(
        "{volume} {id} {} {}\n",
        meta.len(),
        modified.as_nanos()
    ))
}

pub(crate) fn receipt(part: &File, clip: &File) -> io::Result<String> {
    Ok(format!("1\n{}{}", stamp(part)?, stamp(clip)?))
}

/// Best-effort evidence for recovery. Older or unsupported files can still be compared in full.
pub(crate) fn save(
    directory: &Path,
    receipt: &str,
) -> io::Result<Option<crate::recording::OwnedFile>> {
    let path = directory.join(RECEIPT);
    let owned = crate::recording::write_owned(&path, receipt.as_bytes())?;
    if let Err(error) = crate::sync_dir(directory) {
        if let Some(owned) = owned {
            let _ = crate::recording::remove_owned(&path, owned);
        }
        return Err(error);
    }
    Ok(owned)
}

pub(crate) fn matches(directory: &Path, part: &File, clip: &File) -> bool {
    let path = directory.join(RECEIPT);
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return false;
    };
    if !meta.is_file() || crate::is_reparse_point(&meta) || meta.len() > 256 {
        return false;
    }
    let mut saved = Vec::new();
    let read = File::open(path).and_then(|file| file.take(257).read_to_end(&mut saved));
    read.is_ok() && receipt(part, clip).is_ok_and(|expected| saved == expected.as_bytes())
}

pub(crate) fn remove(directory: &Path) -> io::Result<()> {
    crate::remove(&directory.join(RECEIPT))
}
