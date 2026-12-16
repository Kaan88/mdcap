//! Windows calendar and known-folder queries. They run on the library worker.

use mdcap_model::{
    journal,
    names::{self, Fields},
};
use std::{io, path::PathBuf};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::{Com::CoTaskMemFree, Time::*};
use windows::Win32::UI::Shell::{
    FOLDERID_Pictures, FOLDERID_Videos, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
};

/// The user's Videos/Screen Recordings folder, including redirected known folders.
pub fn recordings_folder() -> io::Result<PathBuf> {
    // SAFETY: The shell allocates the returned string with the COM allocator.
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DONT_VERIFY, None)
            .map_err(io::Error::other)?;
        let value = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        Ok(PathBuf::from(value.map_err(io::Error::other)?).join("Screen Recordings"))
    }
}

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

/// The name of a recording's flat copy, without its extension: the default template filled
/// from the recording's time and source, as the screenshot copy is named.
pub fn recording_export_stem(capture: &journal::Capture) -> io::Result<String> {
    recording_export_stem_with_template(capture, crate::TEMPLATE)
}

/// Fills the configured template from the recording's journal metadata.
pub fn recording_export_stem_with_template(
    capture: &journal::Capture,
    template: &str,
) -> io::Result<String> {
    let mut fields = local_fields(capture.time_ms)?;
    fields.app.clone_from(&capture.app);
    fields.title.clone_from(&capture.title);
    fields.width = capture.width;
    fields.height = capture.height;
    fields.n = u32::try_from(capture.id.seq().saturating_add(1)).unwrap_or(u32::MAX);
    Ok(names::render_or_fallback(template, &fields))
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
    use mdcap_model::{ids::CaptureId, journal::CaptureKind};

    #[test]
    fn calendar_conversion_checks_overflow_and_uses_the_local_date() {
        assert!(local_fields(u64::MAX).is_err());
        let fields = local_fields(1_765_000_000_000).unwrap();
        assert_eq!(fields.year, 2025);
        assert!(fields.hour < 24);
        if let Ok(path) = default_folder() {
            assert!(path.ends_with("Screenshots"));
        }
        if let Ok(path) = recordings_folder() {
            assert!(path.ends_with("Screen Recordings"));
        }
    }

    #[test]
    fn a_recording_is_named_by_the_screenshots_template() {
        let mut capture = journal::Capture::new(
            CaptureId::new(1, 0),
            1_765_000_000_000,
            CaptureKind::Recording,
        );
        capture.app = String::from("Edge");
        assert_eq!(
            recording_export_stem(&capture).unwrap(),
            names::render(crate::TEMPLATE, &local_fields(capture.time_ms).unwrap()) + " Edge"
        );
        // A recording with no known source still gets a plain, valid name.
        capture.app.clear();
        let stem = recording_export_stem(&capture).unwrap();
        assert_eq!(
            stem,
            names::render(crate::TEMPLATE, &local_fields(capture.time_ms).unwrap())
        );
        assert!(
            !stem.is_empty() && !stem.contains([':', '/', '\\']),
            "{stem}"
        );
    }
}
