use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
    mem::size_of,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    time::{Duration, Instant},
};
use windows::Win32::Foundation::*;
use windows::Win32::System::{
    LibraryLoader::{GetModuleHandleW, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    Memory::*,
    ProcessStatus::*,
    RemoteDesktop::*,
    Threading::*,
};
use windows::Win32::UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*};
use windows::core::{BOOL, Error, w};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const CLASS: windows::core::PCWSTR = w!("mdcap S1 Tray Probe");
static TASKBAR: AtomicU32 = AtomicU32::new(0);
static ENTERED_MENU: AtomicBool = AtomicBool::new(false);
static CANCELLED_MENU: AtomicBool = AtomicBool::new(false);
static MENU_VISIBLE: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_ENTERMENULOOP => {
            ENTERED_MENU.store(true, Ordering::Relaxed);
        }
        WM_WTSSESSION_CHANGE | WM_POWERBROADCAST => {
            println!("NOTIFICATION message={msg} event={}", w.0)
        }
        _ if msg != 0 && msg == TASKBAR.load(Ordering::Relaxed) => {
            println!("NOTIFICATION TaskbarCreated");
            if GetWindowLongPtrW(hwnd, GWLP_USERDATA) == 1 {
                if let Ok(data) = icon_data(hwnd) {
                    let _ = Shell_NotifyIconW(NIM_ADD, &data);
                }
            }
        }
        msg if msg == WM_APP + 1
            && l.0 as u32 == WM_RBUTTONUP
            && GetWindowLongPtrW(hwnd, GWLP_USERDATA) == 1 =>
        {
            if let Ok(menu) = CreatePopupMenu() {
                let _ = AppendMenuW(menu, MF_STRING, 1, w!("Exit mdcap S1"));
                let mut point = POINT::default();
                if GetCursorPos(&mut point).is_ok()
                    && TrackPopupMenu(
                        menu,
                        TPM_RETURNCMD | TPM_NONOTIFY,
                        point.x,
                        point.y,
                        None,
                        hwnd,
                        None,
                    )
                    .0 == 1
                {
                    PostQuitMessage(0);
                }
                let _ = DestroyMenu(menu);
            }
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, w, l)
}

struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

struct Icon(NOTIFYICONDATAW);
impl Drop for Icon {
    fn drop(&mut self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.0);
        }
    }
}

struct Notifications(HWND);
impl Drop for Notifications {
    fn drop(&mut self) {
        unsafe {
            let _ = WTSUnRegisterSessionNotification(self.0);
            let _ = UnregisterHotKey(Some(self.0), 1);
        }
    }
}

pub struct ResidentTray {
    _icon: Icon,
    _notifications: Notifications,
    _window: Window,
}

unsafe fn icon_data(hwnd: HWND) -> Result<NOTIFYICONDATAW> {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_APP + 1,
        hIcon: LoadIconW(None, IDI_APPLICATION)?,
        ..Default::default()
    };
    for (out, unit) in data.szTip.iter_mut().zip("mdcap S1 capture".encode_utf16()) {
        *out = unit;
    }
    Ok(data)
}

pub unsafe fn own() -> Result<ResidentTray> {
    let instance = GetModuleHandleW(None)?.into();
    let class = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        lpszClassName: CLASS,
        ..Default::default()
    };
    if RegisterClassW(&class) == 0 {
        return Err(Error::from_thread().into());
    }
    let window = Window(CreateWindowExW(
        WINDOW_EX_STYLE(0),
        CLASS,
        w!("mdcap S1 resident"),
        WS_OVERLAPPED,
        0,
        0,
        0,
        0,
        None,
        None,
        Some(instance),
        None,
    )?);
    TASKBAR.store(
        RegisterWindowMessageW(w!("TaskbarCreated")),
        Ordering::Relaxed,
    );
    WTSRegisterSessionNotification(window.0, NOTIFY_FOR_THIS_SESSION)?;
    let notifications = Notifications(window.0);
    RegisterHotKey(
        Some(window.0),
        1,
        HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0),
        u32::from(VK_F9.0),
    )?;
    let data = icon_data(window.0)?;
    Shell_NotifyIconW(NIM_ADD, &data).ok()?;
    SetWindowLongPtrW(window.0, GWLP_USERDATA, 1);
    Ok(ResidentTray {
        _icon: Icon(data),
        _notifications: notifications,
        _window: window,
    })
}

pub unsafe fn run(mode: &str) -> Result<()> {
    let load = match mode {
        "load-d3d11" => Some(w!("d3d11.dll")),
        "load-dxgi" => Some(w!("dxgi.dll")),
        "load-dcomp" => Some(w!("dcomp.dll")),
        "load-dwmapi" => Some(w!("dwmapi.dll")),
        _ => None,
    };
    if load.is_none()
        && !matches!(
            mode,
            "message"
                | "popup"
                | "shown"
                | "tool"
                | "s3"
                | "cursor"
                | "tray-message"
                | "tray-top"
                | "menu"
        )
    {
        return Err(
            "expected message, popup, shown, tool, s3, cursor, tray-message, tray-top or menu"
                .into(),
        );
    }
    let before = sample("before")?;
    for path in &before.modules {
        if [
            "d3d11", "dxgi", "dcomp", "dwmapi", "WarpPal", "nvspcap", "nvppex", "RTSS",
        ]
        .iter()
        .any(|name| path.contains(name))
        {
            println!("DLL baseline {path}");
        }
    }
    if let Some(dll) = load {
        let _driver_module = LoadLibraryExW(dll, None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        let loaded = sample("after-library")?;
        diff("library", &before, &loaded);
    }
    let module = GetModuleHandleW(None)?.into();
    let cursor = if mode == "cursor" {
        LoadCursorW(None, IDC_CROSS)?
    } else {
        Default::default()
    };
    let after_cursor = sample("after-cursor")?;
    if RegisterClassW(&WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: module,
        hCursor: cursor,
        lpszClassName: CLASS,
        ..Default::default()
    }) == 0
    {
        return Err(Error::from_thread().into());
    }
    let after_class = sample("after-class")?;
    let message = matches!(mode, "message" | "tray-message");
    let tool = matches!(mode, "tool" | "cursor" | "shown");
    let s3 = matches!(mode, "s3" | "tray-top" | "tray-message" | "menu");
    let side = if mode == "shown" {
        32
    } else if s3 {
        0
    } else {
        1
    };
    let window = Window(CreateWindowExW(
        if tool {
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
        } else {
            WINDOW_EX_STYLE(0)
        },
        CLASS,
        w!("mdcap S1 tray trial"),
        if s3 { WS_OVERLAPPED } else { WS_POPUP },
        16,
        16,
        side,
        side,
        message.then_some(HWND_MESSAGE),
        None,
        Some(module),
        None,
    )?);
    let after_window = sample("after-window")?;
    let mut notifications = None;
    let mut icon = None;
    let start_cpu = cpu(GetCurrentProcess())?;
    let start = Instant::now();
    if mode == "shown" {
        let foreground = GetForegroundWindow();
        let _ = ShowWindow(window.0, SW_SHOWNOACTIVATE);
        pump_until(start + Duration::from_millis(300))?;
        let _ = ShowWindow(window.0, SW_HIDE);
        println!(
            "SHOW duration_ms={:.2} foreground_same={}",
            start.elapsed().as_secs_f64() * 1000.0,
            foreground == GetForegroundWindow()
        );
    }
    if matches!(mode, "s3" | "tray-message" | "tray-top" | "menu") {
        TASKBAR.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::Relaxed,
        );
        WTSRegisterSessionNotification(window.0, NOTIFY_FOR_THIS_SESSION)?;
        notifications = Some(Notifications(window.0));
        RegisterHotKey(
            Some(window.0),
            1,
            HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0),
            u32::from(VK_F9.0),
        )?;
        println!(
            "REGISTER tray_hotkey=ok session=ok top_level_broadcasts={}",
            !message
        );
        sample("after-notifications")?;
    }
    if matches!(mode, "tray-message" | "tray-top" | "menu") {
        let hicon = LoadIconW(None, IDI_APPLICATION)?;
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window.0,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_APP + 1,
            hIcon: hicon,
            ..Default::default()
        };
        for (out, unit) in data
            .szTip
            .iter_mut()
            .zip("mdcap S1 tray trial".encode_utf16())
        {
            *out = unit;
        }
        Shell_NotifyIconW(NIM_ADD, &data).ok()?;
        icon = Some(Icon(data));
        println!("TRAY added=true message_only={message}");
        sample("icon-added")?;
    }
    if mode == "menu" {
        menu(window.0)?;
        sample("menu-dismissed")?;
    }
    if icon.is_some() {
        pump_until(start + Duration::from_secs(3))?;
        drop(icon.take());
        println!("TRAY removed=true");
    }
    let after = sample("after")?;
    diff("cursor", &before, &after_cursor);
    diff("class", &after_cursor, &after_class);
    diff("window", &after_class, &after_window);
    diff("operation", &after_window, &after);
    if load.is_some() {
        return Ok(());
    }
    let settle = Instant::now();
    pump_until(settle + Duration::from_secs(30))?;
    let later = sample("after30")?;
    diff("persistent", &before, &later);
    if mode == "tray-top" {
        let idle_cpu = cpu(GetCurrentProcess())?;
        let idle = Instant::now();
        pump_until(idle + Duration::from_secs(60))?;
        println!(
            "CPU quiet_after_icon_removed own_ms={:.4}",
            (cpu(GetCurrentProcess())? - idle_cpu) as f64 / 10000.0
        );
    }
    println!(
        "CPU total wall_s={:.3} own_ms={:.4}",
        start.elapsed().as_secs_f64(),
        (cpu(GetCurrentProcess())? - start_cpu) as f64 / 10000.0
    );
    drop(notifications);
    drop(window);
    Ok(())
}

unsafe fn pump_until(deadline: Instant) -> Result<()> {
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        let wait = MsgWaitForMultipleObjectsEx(
            None,
            remaining.as_millis().clamp(1, u32::MAX as u128) as u32,
            QS_ALLINPUT,
            MWMO_INPUTAVAILABLE,
        );
        if wait == WAIT_FAILED {
            return Err(Error::from_thread().into());
        }
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

unsafe extern "system" fn find_menu(hwnd: HWND, _: LPARAM) -> BOOL {
    let mut title = [0; 16];
    let len = GetClassNameW(hwnd, &mut title);
    if len > 0
        && String::from_utf16_lossy(&title[..len as usize]) == "#32768"
        && IsWindowVisible(hwnd).as_bool()
    {
        MENU_VISIBLE.store(true, Ordering::Relaxed);
        return BOOL(0);
    }
    BOOL(1)
}

unsafe extern "system" fn cancel_menu(hwnd: HWND, _: u32, timer: usize, _: u32) {
    let _ = KillTimer(Some(hwnd), timer);
    let _ = EnumThreadWindows(GetCurrentThreadId(), Some(find_menu), LPARAM(0));
    CANCELLED_MENU.store(EndMenu().is_ok(), Ordering::Relaxed);
}

unsafe fn menu(owner: HWND) -> Result<()> {
    let hmenu = CreatePopupMenu()?;
    let result = (|| {
        AppendMenuW(
            hmenu,
            MF_STRING | MF_DISABLED,
            1,
            w!("mdcap S1 tray menu trial"),
        )?;
        sample("menu-before")?;
        let timer = SetTimer(Some(owner), 1, 330, Some(cancel_menu));
        if timer == 0 {
            return Err(Error::from_thread().into());
        }
        let foreground = GetForegroundWindow();
        let start = Instant::now();
        let command = TrackPopupMenu(
            hmenu,
            TPM_RETURNCMD | TPM_NONOTIFY,
            32,
            32,
            None,
            owner,
            None,
        );
        let _ = KillTimer(Some(owner), timer);
        println!(
            "MENU entered={} visible={} end_menu={} result={} duration_ms={:.2} foreground_same={}",
            ENTERED_MENU.load(Ordering::Relaxed),
            MENU_VISIBLE.load(Ordering::Relaxed),
            CANCELLED_MENU.load(Ordering::Relaxed),
            command.0,
            start.elapsed().as_secs_f64() * 1000.0,
            foreground == GetForegroundWindow()
        );
        Ok(())
    })();
    let _ = DestroyMenu(hmenu);
    result
}

pub unsafe fn cpu(process: HANDLE) -> Result<u64> {
    let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    GetProcessTimes(process, &mut created, &mut exit, &mut kernel, &mut user)?;
    let value = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Ok(value(kernel) + value(user))
}

pub unsafe fn memory(process: HANDLE) -> Result<(usize, usize)> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    K32GetProcessMemoryInfo(process, (&raw mut counters).cast(), counters.cb).ok()?;
    Ok((counters.PrivateUsage, counters.WorkingSetSize))
}

struct Sample {
    modules: BTreeSet<String>,
    regions: BTreeMap<usize, (usize, u32)>,
}

unsafe fn sample(label: &str) -> Result<Sample> {
    let process = GetCurrentProcess();
    let (private, ws) = memory(process)?;
    println!("MEM {label} private={private} ws={ws}");
    let mut loaded = [HMODULE::default(); 256];
    let mut needed = 0;
    K32EnumProcessModules(
        process,
        loaded.as_mut_ptr(),
        size_of::<[HMODULE; 256]>() as u32,
        &mut needed,
    )
    .ok()?;
    let mut modules = BTreeSet::new();
    for module in loaded.iter().take(needed as usize / size_of::<HMODULE>()) {
        let mut path = [0u16; 1024];
        let len = K32GetModuleFileNameExW(Some(process), Some(*module), &mut path);
        if len > 0 {
            modules.insert(String::from_utf16_lossy(&path[..len as usize]));
        }
    }
    let mut regions = BTreeMap::<usize, (usize, u32)>::new();
    let mut addr = 0;
    loop {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        if VirtualQueryEx(
            process,
            Some(addr as *const c_void),
            &mut info,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        ) == 0
        {
            break;
        }
        if info.State == MEM_COMMIT && info.Type == MEM_PRIVATE {
            regions
                .entry(info.AllocationBase as usize)
                .or_insert((0, info.AllocationProtect.0))
                .0 += info.RegionSize;
        }
        let next = info.BaseAddress as usize + info.RegionSize;
        if next <= addr {
            break;
        }
        addr = next;
    }
    Ok(Sample { modules, regions })
}

unsafe fn diff(label: &str, before: &Sample, after: &Sample) {
    for path in after.modules.difference(&before.modules) {
        println!("DLL {label} {path}");
    }
    for (&base, &(size, protect)) in &after.regions {
        let before = before.regions.get(&base).map_or(0, |r| r.0);
        if size.saturating_sub(before) >= 1024 * 1024 {
            let mut name = [0u16; 1024];
            let len = GetMappedFileNameW(GetCurrentProcess(), base as *const c_void, &mut name);
            println!(
                "VM {label} base=0x{base:x} committed={size} prior={before} type=MEM_PRIVATE protect=0x{protect:x} file={}",
                String::from_utf16_lossy(&name[..len as usize])
            );
        }
    }
}
