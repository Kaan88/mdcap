//! Windows calendar and known-folder queries. They run on the library worker.

use mdcap_model::names::Fields;
use std::{io, path::PathBuf};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::{Com::CoTaskMemFree, Time::*};
use windows::Win32::UI::Shell::{
    FOLDERID_Pictures, FOLDERID_Videos, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
};

/// Gets the user's real Pictures directory and appends `Screenshots` without creating it.
pub fn default_folder() -> io::Result<PathBuf> {
    // SAFETY: The shell returns an owned string, read before freeing it with its matching allocator.
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_DONT_VERIFY, None)
            .map_err(io::Error::other)?;
        let value = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        Ok(PathBuf::from(value.map_err(io::Error::other)?).join("Screenshots"))
    }
}

/// Gets the user's Videos known folder without creating the recordings folder.
pub fn default_recording_folder() -> io::Result<PathBuf> {
    // SAFETY: The shell returns an owned string which is freed with its matching allocator.
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DONT_VERIFY, None)
            .map_err(io::Error::other)?;
        let value = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        Ok(PathBuf::from(value.map_err(io::Error::other)?).join("Screen Recordings"))
    }
}

/// Converts a timestamp to calendar fields in the current Windows time zone.
pub fn local_fields(unix_ms: u64) -> io::Result<Fields> {
    let ticks = unix_ms
        .checked_mul(10_000)
        .and_then(|value| value.checked_add(116_444_736_000_000_000))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Timestamp outside FILETIME range",
            )
        })?;
    let file = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: The inputs and writable outputs are live during each synchronous conversion.
    unsafe {
        FileTimeToSystemTime(&file, &mut utc).map_err(io::Error::other)?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).map_err(io::Error::other)?;
    }
    Ok(Fields {
        year: local.wYear.into(),
        month: local.wMonth.into(),
        day: local.wDay.into(),
        hour: local.wHour.into(),
        minute: local.wMinute.into(),
        second: local.wSecond.into(),
        ..Fields::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_conversion_checks_overflow_and_uses_the_local_date() {
        assert!(local_fields(u64::MAX).is_err());
        let fields = local_fields(1_765_000_000_000).unwrap();
        assert_eq!(fields.year, 2025);
        assert!(fields.hour < 24);
        if let Ok(path) = default_folder() {
            assert!(path.ends_with("Screenshots"));
        }
        if let Ok(path) = default_recording_folder() {
            assert!(path.ends_with("Screen Recordings"));
        }
    }
}
