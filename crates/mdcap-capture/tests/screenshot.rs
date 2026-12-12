//! The GDI screenshot path against the live desktop: two topmost witness windows of known
//! colours are shown, the virtual desktop is copied with `Capture::take`, and the pixels
//! under each witness must be exactly its colour. This proves placement (device pixels,
//! virtual-desktop origin), orientation (top-down DIB) and channel order (XRGB).
//!
//! Ignored by default because it shows windows on the desktop. CI runs it explicitly with
//! `--ignored --exact`. Set `MDCAP_SCREENSHOT_OUT` to a `.bmp` path to keep the copy.

#![cfg(windows)]

use std::{
    sync::mpsc::{self, TryRecvError},
    thread,
    time::{Duration, Instant},
};

use mdcap_capture::{Capture, Clock};
use mdcap_model::geom::Rect;
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{CreateSolidBrush, UpdateWindow},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

/// Distinct, saturated colours that no default desktop wallpaper or taskbar uses exactly.
const TOP: (u8, u8, u8) = (0x12, 0xa4, 0x5c);
const BOTTOM: (u8, u8, u8) = (0xd8, 0x2b, 0x9e);
const SIZE: (i32, i32) = (160, 120);
const TIMEOUT: Duration = Duration::from_secs(10);

unsafe extern "system" fn witness_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Forwarded unchanged from the system dispatch on the owning thread.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// COLORREF is 0x00BBGGRR; the DIB stores XRGB DWORDs, 0xXXRRGGBB.
fn xrgb((r, g, b): (u8, u8, u8)) -> u32 {
    (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
}

fn colorref((r, g, b): (u8, u8, u8)) -> COLORREF {
    COLORREF(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16))
}

/// Shows one topmost, non-activating witness filled with `colour` and returns its
/// window rectangle in physical pixels. The calling thread must pump messages.
unsafe fn witness(class: PCWSTR, colour: (u8, u8, u8), x: i32, y: i32) -> (HWND, RECT) {
    // SAFETY: The caller owns this thread's windows and pumps their messages.
    unsafe {
        let instance = GetModuleHandleW(None).unwrap().into();
        let registered = RegisterClassW(&WNDCLASSW {
            hInstance: instance,
            lpszClassName: class,
            lpfnWndProc: Some(witness_proc),
            hbrBackground: CreateSolidBrush(colorref(colour)),
            ..Default::default()
        });
        assert_ne!(registered, 0, "RegisterClassW failed");
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class,
            w!(""),
            WS_POPUP,
            x,
            y,
            SIZE.0,
            SIZE.1,
            None,
            None,
            Some(instance),
            None,
        )
        .unwrap();
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = UpdateWindow(hwnd);
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).unwrap();
        (hwnd, rect)
    }
}

fn pump() {
    // SAFETY: Drains only this thread's queue.
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Copies the virtual desktop on a fresh capture thread, as the product does, while this
/// thread keeps pumping the witnesses' messages.
fn take() -> (Rect, Vec<u32>) {
    let (send, done) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || {
        let clock = Clock::new().expect("performance counter");
        let capture = Capture::take(clock).expect("Capture::take");
        capture.flush(clock).expect("GdiFlush");
        send.send((capture.rect, capture.pixels().to_vec()))
            .unwrap();
    });
    let deadline = Instant::now() + TIMEOUT;
    loop {
        pump();
        match done.try_recv() {
            Ok(copy) => {
                worker.join().unwrap();
                return copy;
            }
            // The worker panicked: re-raise its panic now, not after the timeout.
            Err(TryRecvError::Disconnected) => {
                worker.join().unwrap();
                unreachable!("the capture thread ended without a result");
            }
            Err(TryRecvError::Empty) => {}
        }
        assert!(
            Instant::now() < deadline,
            "the capture thread did not finish"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

/// Every pixel of the witness, inset by a few pixels for DWM edges, must be its colour.
fn check(desktop: Rect, pixels: &[u32], window: RECT, colour: (u8, u8, u8)) -> Result<(), String> {
    let want = xrgb(colour);
    let inset = 4;
    let mut wrong = 0usize;
    let mut first = None;
    for y in window.top + inset..window.bottom - inset {
        for x in window.left + inset..window.right - inset {
            let (dx, dy) = (x - desktop.x, y - desktop.y);
            assert!(
                dx >= 0 && dy >= 0 && dx < desktop.w && dy < desktop.h,
                "witness at ({x}, {y}) is outside the copied desktop {desktop:?}"
            );
            let got = pixels[(dy * desktop.w + dx) as usize] & 0x00ff_ffff;
            if got != want {
                wrong += 1;
                first.get_or_insert((x, y, got));
            }
        }
    }
    match first {
        None => Ok(()),
        Some((x, y, got)) => Err(format!(
            "{wrong} pixels differ under the witness {:?}; first at ({x}, {y}): \
             {got:06x}, expected {want:06x}",
            (window.left, window.top, window.right, window.bottom)
        )),
    }
}

/// A top-down 32-bit BMP (negative height): small, dependency-free, and opened by any image viewer.
fn save_bmp(path: &std::path::Path, desktop: Rect, pixels: &[u32]) {
    let data = pixels.len() * 4;
    let mut out = Vec::with_capacity(54 + data);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((54 + data) as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&desktop.w.to_le_bytes());
    out.extend_from_slice(&(-desktop.h).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&[0; 24]);
    for pixel in pixels {
        out.extend_from_slice(&(pixel | 0xff00_0000).to_le_bytes());
    }
    std::fs::write(path, out).unwrap();
}

#[test]
#[ignore = "requires a Windows desktop: shows two windows and copies the live screen"]
fn gdi_copy_of_the_desktop_shows_witness_windows_in_place() {
    // SAFETY: This thread owns the witnesses, pumps their messages and destroys them.
    let (top, bottom) = unsafe {
        let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        assert!(!previous.0.is_null());
        let primary = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        assert!(
            primary.0 >= 400 && primary.1 >= 400,
            "primary display is {primary:?}"
        );
        // Placed inside the primary display, clear of the taskbar and of each other.
        let x = primary.0 / 2 - SIZE.0 / 2;
        let top = witness(w!("mdcap ci witness top"), TOP, x, 40);
        let bottom = witness(w!("mdcap ci witness bottom"), BOTTOM, x, 40 + SIZE.1 + 40);
        (top, bottom)
    };

    // DWM composes a shown window on its next frame; allow a few before failing.
    let deadline = Instant::now() + TIMEOUT;
    let outcome = loop {
        pump();
        thread::sleep(Duration::from_millis(100));
        let (desktop, pixels) = take();
        assert_eq!(pixels.len(), (desktop.w * desktop.h) as usize);
        let result = check(desktop, &pixels, top.1, TOP)
            .and_then(|()| check(desktop, &pixels, bottom.1, BOTTOM));
        if result.is_ok() || Instant::now() >= deadline {
            if let Some(path) = std::env::var_os("MDCAP_SCREENSHOT_OUT") {
                save_bmp(path.as_ref(), desktop, &pixels);
            }
            println!(
                "copied {}x{} at ({}, {})",
                desktop.w, desktop.h, desktop.x, desktop.y
            );
            break result;
        }
    };

    // SAFETY: Both windows belong to this thread.
    unsafe {
        let _ = DestroyWindow(top.0);
        let _ = DestroyWindow(bottom.0);
    }
    pump();
    outcome.unwrap();
}
