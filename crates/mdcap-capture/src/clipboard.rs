//! Publish complete Windows clipboard formats on a worker. No delayed rendering or input hooks.

use mdcap_clip::formats::FormatId;
use std::{
    fmt, ptr, thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::*,
    System::{DataExchange::*, Memory::*},
    UI::WindowsAndMessaging::*,
};
use windows::core::{Error, PCWSTR, w};

/// A call that could not publish the prepared data.
#[derive(Debug)]
pub enum ClipboardError {
    /// The clipboard stayed busy. Windows may not supply a process name.
    Busy(String),
    /// A system call failed or the sequence number did not change.
    Failed(String),
}

impl fmt::Display for ClipboardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy(owner) => write!(f, "Clipboard busy ({owner})"),
            Self::Failed(reason) => write!(f, "Clipboard: {reason}"),
        }
    }
}

impl std::error::Error for ClipboardError {}

impl From<Error> for ClipboardError {
    fn from(error: Error) -> Self {
        Self::Failed(error.to_string())
    }
}

struct Owner(HWND);
impl Drop for Owner {
    fn drop(&mut self) {
        // SAFETY: This message-only owner was created on the same worker thread.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

struct Open;
impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: This is only constructed after a successful OpenClipboard on this thread.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

struct Block(HGLOBAL);
impl Drop for Block {
    fn drop(&mut self) {
        // SAFETY: The block is owned here unless USER accepted it and the handle was reset.
        unsafe {
            if !self.0.0.is_null() {
                let _ = GlobalFree(Some(self.0));
            }
        }
    }
}

/// Publishes prepared bytes in their given order. Allocate all blocks before changing the clipboard.
/// Call only on a worker. Busy owners are retried for up to one second.
pub fn publish_clipboard(formats: &[(FormatId, Vec<u8>)]) -> Result<(), ClipboardError> {
    if formats.is_empty() || formats.iter().any(|(_, bytes)| bytes.is_empty()) {
        return Err(ClipboardError::Failed("No clipboard data".into()));
    }
    // SAFETY: Memory is copied only while locked, and each successful SetClipboardData transfers
    // its block to Windows. All handles and the clipboard lease are otherwise released here.
    unsafe {
        let mut blocks = Vec::with_capacity(formats.len());
        for (id, bytes) in formats {
            let format = format_number(*id)?;
            let block = Block(GlobalAlloc(GMEM_MOVEABLE, bytes.len())?);
            let target = GlobalLock(block.0);
            if target.is_null() {
                return Err(Error::from_thread().into());
            }
            ptr::copy_nonoverlapping(bytes.as_ptr(), target.cast(), bytes.len());
            let _ = GlobalUnlock(block.0);
            blocks.push((format, block));
        }
        let owner = Owner(CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )?);
        let began = Instant::now();
        loop {
            if OpenClipboard(Some(owner.0)).is_ok() {
                break;
            }
            if began.elapsed() >= Duration::from_secs(1) {
                let source = GetOpenClipboardWindow()
                    .ok()
                    .map(crate::desktop::identify)
                    .unwrap_or_default();
                return Err(ClipboardError::Busy(if !source.app.is_empty() {
                    source.app
                } else if !source.title.is_empty() {
                    source.title
                } else {
                    "holder unavailable".into()
                }));
            }
            thread::sleep(Duration::from_millis(15));
        }
        let lease = Open;
        let before = GetClipboardSequenceNumber();
        EmptyClipboard()?;
        for (format, block) in &mut blocks {
            SetClipboardData(*format, Some(HANDLE(block.0.0)))?;
            block.0 = HGLOBAL::default();
        }
        drop(lease);
        if before == GetClipboardSequenceNumber() {
            return Err(ClipboardError::Failed(
                "Sequence number did not change".into(),
            ));
        }
        Ok(())
    }
}

/// The files the clipboard advertises now (`CF_HDROP`), in its order; empty when it holds
/// none. An error means the clipboard could not be read, which is not "no files".
pub fn clipboard_files() -> Result<Vec<std::path::PathBuf>, ClipboardError> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
    const CF_HDROP: u32 = 15;
    // SAFETY: The clipboard is opened and closed on this thread, and the drop handle is
    // only read while it is open.
    unsafe {
        let began = Instant::now();
        while OpenClipboard(None).is_err() {
            if began.elapsed() >= Duration::from_millis(500) {
                return Err(ClipboardError::Busy("holder unavailable".into()));
            }
            thread::sleep(Duration::from_millis(15));
        }
        let _lease = Open;
        if IsClipboardFormatAvailable(CF_HDROP).is_err() {
            return Ok(Vec::new());
        }
        let drop = HDROP(GetClipboardData(CF_HDROP)?.0);
        let count = DragQueryFileW(drop, u32::MAX, None);
        let mut files = Vec::with_capacity(count as usize);
        for index in 0..count {
            let len = DragQueryFileW(drop, index, None) as usize;
            let mut name = vec![0u16; len + 1];
            let written = DragQueryFileW(drop, index, Some(&mut name)) as usize;
            if written == 0 || written > len {
                return Err(ClipboardError::Failed(
                    "The clipboard's file list cannot be read".into(),
                ));
            }
            files.push(std::ffi::OsString::from_wide(&name[..written]).into());
        }
        Ok(files)
    }
}

fn format_number(id: FormatId) -> Result<u32, ClipboardError> {
    let number = match id {
        FormatId::Dib => 8,
        FormatId::DibV5 => 17,
        FormatId::HDrop => 15,
        FormatId::UnicodeText => 13,
        FormatId::Png | FormatId::PreferredDropEffect => {
            let name: Vec<u16> = id.name().encode_utf16().chain([0]).collect();
            // SAFETY: RegisterClipboardFormat reads this terminated name synchronously.
            unsafe { RegisterClipboardFormatW(PCWSTR(name.as_ptr())) }
        }
    };
    if number == 0 {
        Err(Error::from_thread().into())
    } else {
        Ok(number)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_formats_fail_before_opening_the_clipboard() {
        assert!(publish_clipboard(&[]).is_err());
        assert!(publish_clipboard(&[(FormatId::Png, vec![])]).is_err());
        assert_eq!(format_number(FormatId::DibV5).unwrap(), 17);
        assert_eq!(
            ClipboardError::Busy("Example".into()).to_string(),
            "Clipboard busy (Example)"
        );
    }
}
