//! Taking a capture out of the library: Copy, the file handoff, Save As and the system's dialogs.

use super::CaptureId;
use super::library::DECODE_GATE;
use mdshared_text::image::Image;
use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};
use windows::{
    Win32::Foundation::HWND,
    Win32::UI::Controls::Dialogs::{
        CommDlgExtendedError, GetSaveFileNameW, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
        OFN_PATHMUSTEXIST, OPENFILENAMEW,
    },
    core::{PWSTR, w},
};

pub(super) fn copy(image: &Image) -> Result<(), String> {
    let png = mdcap_library::png(image).map_err(|e| e.to_string())?;
    mdcap_capture::publish_clipboard(&crate::annotation::picture_formats(image, png)?)
        .map_err(|e| e.to_string())
}

pub(super) fn output_pixels(
    root: &Path,
    source: &mdcap_library::ScreenshotSource,
    expected: Option<(&Image, &mdcap_library::annotations::Document)>,
) -> io::Result<mdcap_library::annotations::VerifiedOutput> {
    let cancel = AtomicBool::new(false);
    let _permit = DECODE_GATE
        .acquire(&cancel)
        .expect("output is not cancellable");
    mdcap_library::annotations::output_checked(root, source, expected, &|| Ok(()))
}

/// The file a capture has outside the library, or for a recording its clip in the library: what
/// "Copy as a file" copies of a recording and "Show in the folder" selects. It asks the disk
/// nothing, so the file may be gone.
pub(super) fn file_of(entry: Option<&mdcap_library::HistoryEntry>) -> Option<PathBuf> {
    let entry = entry?;
    let copy = entry.capture.copied_to.as_ref().map(PathBuf::from);
    copy.filter(|path| path.is_absolute()).or_else(|| {
        let recording = entry.capture.kind == mdcap_model::journal::CaptureKind::Recording;
        let finished = entry.capture.finished.is_some();
        let directory = entry.directory.as_ref().filter(|_| recording && finished)?;
        Some(directory.join(mdcap_library::CLIP_FILE))
    })
}

/// What a finished Save As says: the folder is what the user will look for.
pub(super) fn saved_words(path: &Path) -> String {
    let folder = path.parent().and_then(Path::file_name);
    folder.map_or_else(
        || "Saved".into(),
        |folder| format!("Saved to {}", folder.to_string_lossy()),
    )
}

/// Opens the folder of a file with the file selected, or the folder itself.
pub(super) fn show_in_folder(path: &Path) -> Result<(), String> {
    let mut explorer = std::process::Command::new("explorer.exe");
    if path.is_dir() {
        explorer.arg(path);
    } else if path.is_file() {
        // Explorer reads its own command line: the quotes go round the path alone.
        use std::os::windows::process::CommandExt;
        explorer.raw_arg(format!("/select,\"{}\"", path.display()));
    } else {
        return Err(format!("{} is not there any more.", path.display()));
    }
    explorer.spawn().map(|_| ()).map_err(|e| e.to_string())
}

pub(super) fn copy_text(value: &str) -> Result<(), String> {
    mdcap_capture::publish_clipboard(&mdcap_clip::Formats::text(value)).map_err(|e| e.to_string())
}

/// Stages the outgoing file in the library's handoff area and offers it. The file is
/// pinned against the sweeper until the clipboard names it, or until the shell's drag loop
/// has returned.
pub(super) fn handoff(
    root: &Path,
    prepared: &mdcap_library::annotations::VerifiedOutput,
    drag: bool,
) -> Result<String, String> {
    let staged = mdcap_library::handoff::stage(root, prepared, &crate::annotation::advertised)
        .map_err(|e| e.to_string())?;
    if drag {
        mdcap_capture::drag_file(staged.path()).map_err(|e| e.to_string())?;
        // The program it was dropped on shows it.
        Ok(String::new())
    } else {
        crate::annotation::copy_file(staged.path())?;
        Ok("Copied as a file".into())
    }
}

/// The Save As destination and whether the user agreed to replace a file that is there.
///
/// The dialog asks before an existing file is chosen and adds `.png` to a name without an
/// extension. The name is then used exactly as the dialog returned it: a name with another
/// extension is refused instead of being quietly renamed to a file the dialog never asked
/// about.
pub(super) fn chosen(path: PathBuf) -> io::Result<(PathBuf, bool)> {
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("png"))
    {
        return Err(io::Error::other(
            "mdcap saves screenshots as PNG. Use a name ending in .png",
        ));
    }
    let replace = path.exists();
    Ok((path, replace))
}

/// Ask for a folder: the Settings page's "Choose folder" for copies that wait for the user.
/// `None` when the dialog was dismissed or no file-system folder was picked.
pub(super) fn choose_folder(parent: HWND, title: &str) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::{
        Win32::UI::Shell::{
            BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, ILFree, SHBrowseForFolderW,
            SHGetPathFromIDListW,
        },
        core::PCWSTR,
    };
    let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    let mut name = [0u16; 260];
    let info = BROWSEINFOW {
        hwndOwner: parent,
        pszDisplayName: PWSTR(name.as_mut_ptr()),
        lpszTitle: PCWSTR(title.as_ptr()),
        ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
        ..Default::default()
    };
    // SAFETY: the modal dialog runs on the UI thread (OLE is initialised there), with a live
    // owner and buffers that outlive the call.
    let picked = unsafe { SHBrowseForFolderW(&info) };
    if picked.is_null() {
        return None;
    }
    let mut path = [0u16; 260];
    // SAFETY: `picked` came from the dialog above and is freed once, here.
    let ok = unsafe { SHGetPathFromIDListW(picked, &mut path) }.as_bool();
    unsafe { ILFree(Some(picked)) };
    let len = path
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(path.len());
    (ok && len > 0).then(|| PathBuf::from(std::ffi::OsString::from_wide(&path[..len])))
}

/// Ask where to export a recording, for the editor when no verified recording folder is
/// known. `None` when the dialog was dismissed.
pub(super) fn choose_export_path(parent: HWND, name: &str) -> io::Result<Option<PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    let mut buffer = vec![0u16; 32768];
    for (slot, unit) in buffer
        .iter_mut()
        .zip(name.encode_utf16().take(240).filter(|unit| *unit != 0))
    {
        *slot = unit;
    }
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: parent,
        lpstrFilter: w!("MP4 video\0*.mp4\0\0"),
        lpstrFile: PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        lpstrDefExt: w!("mp4"),
        Flags: OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT,
        ..Default::default()
    };
    // SAFETY: The modal dialog runs on the UI thread, with a live owner and output buffer.
    if !unsafe { GetSaveFileNameW(&mut dialog) }.as_bool() {
        let code = unsafe { CommDlgExtendedError() }.0;
        return if code == 0 {
            Ok(None)
        } else {
            Err(io::Error::other(format!("Save dialog error {code}")))
        };
    }
    let len = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    Ok(Some(PathBuf::from(std::ffi::OsString::from_wide(
        &buffer[..len],
    ))))
}

pub(super) fn choose_path(parent: HWND, id: CaptureId) -> io::Result<Option<(PathBuf, bool)>> {
    use std::os::windows::ffi::OsStringExt;
    let mut buffer = vec![0u16; 32768];
    let name = format!("mdcap-{}.png", id.to_text());
    for (slot, unit) in buffer.iter_mut().zip(name.encode_utf16()) {
        *slot = unit;
    }
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: parent,
        lpstrFilter: w!("PNG image\0*.png\0\0"),
        lpstrFile: PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        lpstrDefExt: w!("png"),
        Flags: OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT,
        ..Default::default()
    };
    // SAFETY: The modal dialog runs on the UI thread, with a live owner and output buffer.
    if !unsafe { GetSaveFileNameW(&mut dialog) }.as_bool() {
        let code = unsafe { CommDlgExtendedError() }.0;
        return if code == 0 {
            Ok(None)
        } else {
            Err(io::Error::other(format!("Save dialog error {code}")))
        };
    }
    let len = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    chosen(PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len]))).map(Some)
}

pub(super) fn save(image: &Image, path: &Path, library: &Path, replace: bool) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Choose a destination folder"))?
        .canonicalize()?;
    if parent.starts_with(library.canonicalize()?) {
        return Err(io::Error::other(
            "Choose a folder outside the mdcap library",
        ));
    }
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("Choose a file name"))?;
    mdcap_library::save_png_as_from(library, &parent.join(name), image, replace)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_as_keeps_the_chosen_name_and_refuses_another_extension() {
        let dir = std::env::temp_dir().join(format!("mdcap-chosen-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fresh = dir.join("Shot.PNG");
        assert_eq!(chosen(fresh.clone()).unwrap(), (fresh.clone(), false));
        std::fs::write(&fresh, b"x").unwrap();
        // The dialog asked about this very file, so replacing it is the user's choice.
        assert_eq!(chosen(fresh.clone()).unwrap(), (fresh, true));
        assert!(chosen(dir.join("shot.jpg")).is_err());
        assert!(chosen(dir.join("shot")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
