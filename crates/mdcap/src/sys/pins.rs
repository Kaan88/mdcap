//! Reaching the process that holds the pins: its published list, the orders and requests it
//! takes, and both ends of the shared block.
//!
//! The resident calls [`listed`] when it opens its menu and [`order`] or [`close`] after a
//! choice. None of them waits for the other process: the list is read from memory, and orders
//! are posted. Without pins there is no process, no block and no window, and every call says so
//! at once.

use std::sync::atomic::{AtomicU8, AtomicU32, Ordering, fence};

use mdcap_proto::pins::{self, BLOCK, BLOCK_HEAD, Listed, Order, Request};
use windows::Win32::Foundation::{HWND, INVALID_HANDLE_VALUE, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS,
    MapViewOfFile, OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetWindowTextW, PostMessageW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_APP,
    WM_CLOSE, WM_COPYDATA,
};
use windows::core::PCWSTR;

use super::{Owned, wide};

/// The posted message that carries an [`Order`]'s two numbers.
pub const WM_ORDER: u32 = WM_APP + 0x50;

/// A view of the block. Both sides touch it only through atomics.
struct View(MEMORY_MAPPED_VIEW_ADDRESS);

impl View {
    fn map(mapping: &Owned, access: FILE_MAP) -> Result<Self, String> {
        // SAFETY: maps the whole block of a live mapping; unmapped by Drop.
        let view = unsafe { MapViewOfFile(mapping.raw(), access, 0, 0, BLOCK) };
        if view.Value.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(Self(view))
    }

    /// The sequence number (odd while the text is being written) and the text's length.
    fn head(&self) -> &[AtomicU32; 2] {
        // SAFETY: the view is page aligned, at least BLOCK bytes long and lives as long as
        // the borrow. A reader of a read-only view only loads.
        unsafe { &*self.0.Value.cast() }
    }

    fn text(&self) -> &[AtomicU8] {
        // SAFETY: as in `head`; the range ends with the block.
        unsafe {
            std::slice::from_raw_parts(
                self.0.Value.cast::<AtomicU8>().add(BLOCK_HEAD),
                BLOCK - BLOCK_HEAD,
            )
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: the view this value mapped, unmapped once.
        unsafe {
            let _ = UnmapViewOfFile(self.0);
        }
    }
}

/// The list as the pin process publishes it. It disappears with this value or the process.
pub struct Published {
    view: View,
    _mapping: Owned,
}

impl Published {
    /// Makes the block of `instance`, with an empty list.
    pub fn new(instance: Option<&str>) -> Result<Self, String> {
        let name = wide(&pins::names(instance).block);
        // SAFETY: a pagefile-backed mapping; the name outlives the call.
        let mapping = Owned(
            unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    None,
                    PAGE_READWRITE,
                    0,
                    BLOCK as u32,
                    PCWSTR(name.as_ptr()),
                )
            }
            .map_err(|error| error.message().to_string())?,
        );
        // One that exists already is a reader's handle to the block of a process that just
        // ended: the caller holds the instance's mutex. It has the same size and is taken over.
        let mut published = Self {
            view: View::map(&mapping, FILE_MAP_WRITE)?,
            _mapping: mapping,
        };
        published.set(&[]);
        Ok(published)
    }

    /// Replaces the list.
    pub fn set(&mut self, list: &[Listed]) {
        let text = pins::list_text(list);
        let [sequence, length] = self.view.head();
        let odd = sequence.load(Ordering::Relaxed) | 1;
        sequence.store(odd, Ordering::Relaxed);
        fence(Ordering::Release);
        for (to, byte) in self.view.text().iter().zip(text.bytes()) {
            to.store(byte, Ordering::Relaxed);
        }
        length.store(text.len() as u32, Ordering::Relaxed);
        sequence.store(odd.wrapping_add(1), Ordering::Release);
    }
}

/// What the tray can say about the pins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shown {
    /// No process holds pins.
    None,
    /// The pins, oldest first.
    Pins(Vec<Listed>),
    /// The process that holds them is another build of mdcap.
    OtherBuild,
}

/// The pins of `instance` now. Reads shared memory and waits for nothing.
pub fn listed(instance: Option<&str>) -> Shown {
    let name = wide(&pins::names(instance).block);
    // SAFETY: opens an existing mapping for reading; the handle is owned and closed.
    let Ok(mapping) =
        (unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(name.as_ptr())) }).map(Owned)
    else {
        return Shown::None;
    };
    let Ok(view) = View::map(&mapping, FILE_MAP_READ) else {
        return Shown::None;
    };
    // A list is written in microseconds; one caught in the middle is read again.
    for _ in 0..1000 {
        let [sequence, length] = view.head();
        let before = sequence.load(Ordering::Acquire);
        if before % 2 == 0 {
            let length = (length.load(Ordering::Relaxed) as usize).min(BLOCK - BLOCK_HEAD);
            let bytes: Vec<u8> = view.text()[..length]
                .iter()
                .map(|byte| byte.load(Ordering::Relaxed))
                .collect();
            fence(Ordering::Acquire);
            if sequence.load(Ordering::Relaxed) == before {
                if before == 0 {
                    // Made, and not written yet.
                    return Shown::None;
                }
                let list = std::str::from_utf8(&bytes).ok().and_then(pins::read_list);
                return list.map_or(Shown::OtherBuild, Shown::Pins);
            }
        }
        std::hint::spin_loop();
    }
    Shown::None
}

/// The hidden window of the process that holds the pins.
pub fn window(instance: Option<&str>) -> Option<HWND> {
    let class = wide(pins::CLASS);
    let title = wide(&pins::names(instance).title);
    let mut text = vec![0; title.len()];
    let mut previous = None;
    // SAFETY: both strings are terminated. The search ignores case, so the exact title is
    // confirmed before a window is used.
    unsafe {
        while let Ok(hwnd) = FindWindowExW(
            None,
            previous,
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
        ) {
            let length = GetWindowTextW(hwnd, &mut text) as usize;
            if length == title.len() - 1 && text == title {
                return Some(hwnd);
            }
            previous = Some(hwnd);
        }
    }
    None
}

/// Posts an order; whether there was a process to take it.
pub fn order(instance: Option<&str>, order: Order) -> bool {
    let (kind, value) = order.encode();
    // SAFETY: posts two numbers to another process's window.
    window(instance).is_some_and(|hwnd| {
        unsafe { PostMessageW(Some(hwnd), WM_ORDER, WPARAM(kind), LPARAM(value)) }.is_ok()
    })
}

/// Asks the process to save its state, close every pin and end. The message is a plain window
/// close, so an installer's new copy can also ask an old build.
pub fn close(instance: Option<&str>) -> bool {
    // SAFETY: posts a message without data to another process's window.
    window(instance).is_some_and(|hwnd| {
        unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok()
    })
}

/// Hands a request to the running process and returns its raw answer
/// ([`crate::args::reply`]). `None` when there is no window or no answer within `timeout_ms`.
pub fn forward(
    instance: Option<&str>,
    request: &Request,
    deadline: u64,
    timeout_ms: u32,
) -> Option<usize> {
    let hwnd = window(instance)?;
    let text = request.encode(deadline);
    let data = COPYDATASTRUCT {
        dwData: pins::MAGIC,
        cbData: text.len() as u32,
        lpData: text.as_ptr() as *mut _,
    };
    let mut answer = 0;
    // SAFETY: the data outlives the synchronous send, and the wait is bounded.
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&raw const data as isize),
            SMTO_ABORTIFHUNG,
            timeout_ms,
            Some(&mut answer),
        )
    };
    (sent.0 != 0).then_some(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_published_list_is_read_until_its_process_lets_go() {
        let instance = format!("pins-test-{}", std::process::id());
        let instance = Some(instance.as_str());
        assert_eq!(listed(instance), Shown::None);
        assert!(!order(instance, Order::CloseAll));
        assert!(!close(instance));
        assert_eq!(forward(instance, &Request::Restore, 0, 10), None);
        let mut published = Published::new(instance).unwrap();
        assert_eq!(listed(instance), Shown::Pins(Vec::new()));
        let pin = |serial, title: &str| Listed {
            serial,
            through: true,
            title: title.into(),
        };
        let long = vec![pin(1, "Orders by day"), pin(2, "Map")];
        published.set(&long);
        assert_eq!(listed(instance), Shown::Pins(long));
        // A shorter list leaves nothing of the longer one.
        published.set(&[pin(3, "A")]);
        assert_eq!(listed(instance), Shown::Pins(vec![pin(3, "A")]));
        // Another build's list is recognised and not misread.
        for (to, byte) in published.view.text().iter().zip(*b"v0") {
            to.store(byte, Ordering::Relaxed);
        }
        assert_eq!(listed(instance), Shown::OtherBuild);
        // One that never gets finished is given up on.
        published.view.head()[0].fetch_add(1, Ordering::Relaxed);
        assert_eq!(listed(instance), Shown::None);
        drop(published);
        assert_eq!(listed(instance), Shown::None);
    }
}
