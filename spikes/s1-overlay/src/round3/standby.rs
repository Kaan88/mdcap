use super::{fast, hdr};
use crate::{Clock, ENTER, ESC, FULL, Hotkey, Result, Selection, height, save_png, width};
use std::{
    io::{ErrorKind, Read},
    thread,
};
use windows::Win32::Foundation::{CloseHandle, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::System::Threading::{
    EVENT_MODIFY_STATE, GetCurrentThreadId, OpenEventW, SetEvent,
};
use windows::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};
use windows::core::PCWSTR;

pub unsafe fn child(clock: Clock, args: &[String]) -> Result<()> {
    let cfg = fast::Options::parse(args.get(1).ok_or("missing child configuration")?)?;
    let automatic = args.get(2).is_some_and(|arg| arg == "auto");
    let value = args.get(4).ok_or("missing child handshake data")?;
    let (route, stamp) = if args.get(3).is_some_and(|arg| arg == "pipe") {
        let wide: Vec<_> = value.encode_utf16().chain([0]).collect();
        let event = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide.as_ptr()))?;
        let signal = SetEvent(event);
        CloseHandle(event)?;
        signal?;
        let mut stamp = [0; 8];
        if let Err(error) = std::io::stdin().lock().read_exact(&mut stamp) {
            if error.kind() == ErrorKind::UnexpectedEof {
                return Ok(());
            }
            return Err(error.into());
        }
        ("standby", i64::from_le_bytes(stamp))
    } else {
        ("fallback", value.parse()?)
    };
    if automatic {
        return fast::automatic(clock, stamp, cfg, route);
    }
    interactive(clock, stamp, cfg, route)
}

unsafe fn interactive(clock: Clock, stamp: i64, cfg: fast::Options, route: &str) -> Result<()> {
    let _esc = Hotkey::register(ESC, MOD_NOREPEAT, "Esc", VK_ESCAPE)?;
    let _enter = Hotkey::register(ENTER, MOD_NOREPEAT, "Enter", VK_RETURN)?;
    let _full = Hotkey::register(FULL, MOD_NOREPEAT, "F", VK_F)?;
    let mut view = fast::open(clock, stamp, cfg, route, false)?;
    let (done, result) = std::sync::mpsc::channel();
    let owner = GetCurrentThreadId();
    const HDR_READY: u32 = WM_APP + 34;
    let worker = thread::spawn(move || unsafe {
        let outcome = hdr::grab_float(clock).map_err(|error| error.to_string());
        if done.send(outcome).is_ok() {
            let _ = PostThreadMessageW(owner, HDR_READY, WPARAM(0), LPARAM(0));
        }
    });
    let mut comparison = None;
    let mut selection = Selection::new();
    let mut msg = MSG::default();
    loop {
        let status = GetMessageW(&mut msg, None, 0, 0).0;
        if status <= 0 {
            break;
        }
        if msg.message == HDR_READY {
            match result.try_recv() {
                Ok(Ok(frame)) => {
                    let readback = if cfg.compatible {
                        Some(view.original.read_dib()?)
                    } else {
                        None
                    };
                    let original = readback.as_ref().unwrap_or(&view.original);
                    if let Err(error) = hdr::check(clock, stamp, original, &frame, &[]) {
                        eprintln!("HDR comparison: {error}");
                    } else {
                        comparison = Some(frame);
                    }
                }
                Ok(Err(error)) => eprintln!("HDR original unavailable: {error}"),
                Err(_) => {}
            }
        } else if msg.message == WM_HOTKEY {
            match msg.wParam.0 as i32 {
                ESC => break,
                FULL => {
                    selection.rect = view.original.rect;
                    view.hole(selection.rect)?;
                }
                ENTER if width(selection.rect) > 0 && height(selection.rect) > 0 => {
                    view.hide();
                    let readback = if cfg.compatible {
                        Some(view.original.read_dib()?)
                    } else {
                        None
                    };
                    let original = readback.as_ref().unwrap_or(&view.original);
                    save_png(selection.rect, &original.rgb(selection.rect))?;
                    if let Some(frame) = comparison {
                        hdr::check(
                            clock,
                            stamp,
                            original,
                            &frame,
                            &[("selected", selection.rect)],
                        )?;
                    }
                    break;
                }
                _ => {}
            }
        } else if msg.hwnd == view.hwnd()
            && matches!(msg.message, WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP)
        {
            let monitor = MonitorFromPoint(msg.pt, MONITOR_DEFAULTTONULL);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let at = GetMonitorInfoW(monitor, &mut info)
                .as_bool()
                .then_some(info.rcMonitor);
            if selection.mouse(at, &msg) {
                view.hole(selection.rect)?;
            }
        } else {
            DispatchMessageW(&msg);
        }
    }
    view.hide();
    drop(result);
    let _ = worker.join();
    Ok(())
}
