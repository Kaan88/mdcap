//! Pins through the program itself, on a real desktop: the windows, the mouse, one key, what a
//! screen copy shows, and what comes back after a restart. The pictures are drawn by the test.
//! These tests move the pointer.
#![cfg(windows)]

use std::{
    fs,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use mdcap::sys::pins::{self as edge, Shown};
use mdcap_capture::{Capture, Clock, Snapshot, Window, elements::window_geometry, foreground};
use mdcap_library::{Shot, Stored};
use mdcap_model::{
    geom::{Pt, Rect},
    names::Fields,
    pins::{Tool, tools},
};
use mdcap_proto::pins::{Listed, Order};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{
        HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem,
            SetThreadDpiAwarenessContext,
        },
        Input::KeyboardAndMouse::{
            INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
            MOUSE_EVENT_FLAGS, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_RIGHTDOWN,
            MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput, VK_ESCAPE,
        },
        WindowsAndMessaging::{
            CallNextHookEx, CreateWindowExW, DestroyWindow, FindWindowExW, GWL_EXSTYLE,
            GetMessageW, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HC_ACTION,
            IsWindowVisible, KBDLLHOOKSTRUCT, MSG, PostThreadMessageW, SetCursorPos,
            SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
            WindowFromPoint,
        },
    },
};
use windows::core::{PCWSTR, w};

const TIMEOUT: Duration = Duration::from_secs(20);
const COLOUR: [u8; 3] = [201, 37, 143];

/// A library, an instance and the program's processes of one test.
struct Run {
    root: PathBuf,
    name: String,
}

impl Run {
    fn new(name: &str) -> Self {
        // SAFETY: applies to this test's thread, which compares device pixels.
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let name = format!("pins-{name}-{}", std::process::id());
        let root = std::env::temp_dir().join(format!("mdcap-{name}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("settings")).unwrap();
        Self { root, name }
    }

    fn set(&self, settings: &str) {
        let path = self.root.join("settings").join("settings.txt");
        let new = path.with_extension("new");
        fs::write(&new, format!("version=1\n{settings}\n")).unwrap();
        fs::rename(new, path).unwrap();
    }

    /// Stores a capture of `rect` in one colour, as the overlay stores one.
    fn capture(&self, title: &str, rect: Rect) -> Stored {
        let [r, g, b] = COLOUR.map(u32::from);
        let pixels = vec![r << 16 | g << 8 | b; (rect.w * rect.h) as usize];
        let shot = Shot {
            time_ms: 1_700_000_000_000,
            fields: Fields {
                title: title.into(),
                ..Default::default()
            },
            bounds: rect,
            pointer: None,
            displays: "",
            coverage: &[rect],
            cursor: None,
        };
        let stored = mdcap_library::store(&self.root, &shot, &pixels).unwrap();
        let facts = ["picture_file=original.png", "selection_rounding=none"].map(String::from);
        let taken = "gdi";
        mdcap_library::finish(
            &self.root,
            &stored,
            Some(rect),
            "pinned",
            None,
            taken,
            &facts,
        )
        .unwrap();
        stored
    }

    fn start(&self, arguments: &[&str]) -> Child {
        Command::new(env!("CARGO_BIN_EXE_mdcap-app"))
            .arg("pin")
            .args(arguments)
            .arg("--library")
            .arg(&self.root)
            .args(["--instance", &self.name])
            .stdin(Stdio::null())
            .spawn()
            .unwrap()
    }

    fn list(&self) -> Vec<Listed> {
        match edge::listed(Some(&self.name)) {
            Shown::Pins(pins) => pins,
            Shown::None => Vec::new(),
            Shown::OtherBuild => panic!("another build"),
        }
    }

    fn order(&self, order: Order) {
        assert!(edge::order(Some(&self.name), order));
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        // Also after a failed test: no pin stays on the runner's screen.
        edge::close(Some(&self.name));
        for _ in 0..100 {
            if edge::window(Some(&self.name)).is_none() {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn wait<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out: {what}");
        thread::sleep(Duration::from_millis(25));
    }
}

fn ended(child: &mut Child) -> bool {
    wait("the process to end", || child.try_wait().unwrap()).success()
}

/// The pin windows of a process that are on the screen, front to back, with their rectangles.
fn windows(pid: u32) -> Vec<(HWND, Rect)> {
    of_class(pid, w!("mdcap pin"))
}

fn of_class(pid: u32, class: PCWSTR) -> Vec<(HWND, Rect)> {
    let mut found = Vec::new();
    let mut previous = None;
    // SAFETY: reads windows by class; nothing is sent to them.
    unsafe {
        while let Ok(hwnd) = FindWindowExW(None, previous, class, PCWSTR::null()) {
            previous = Some(hwnd);
            let mut owner = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
            let mut r = RECT::default();
            if owner == pid
                && IsWindowVisible(hwnd).as_bool()
                && GetWindowRect(hwnd, &mut r).is_ok()
                && r.right - r.left > 1
            {
                let rect = Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
                found.push((hwnd, rect));
            }
        }
    }
    found
}

/// Waits until the process shows this many pins.
fn pins(pid: u32, count: usize) -> Vec<(HWND, Rect)> {
    wait(&format!("{count} pins"), || {
        Some(windows(pid)).filter(|found| found.len() == count)
    })
}

fn margin() -> i32 {
    // SAFETY: no arguments.
    mdcap_draw::pin_margin(unsafe { GetDpiForSystem() })
}

/// The window's rectangle for a picture at `rect`.
fn framed(rect: Rect) -> Rect {
    let m = margin();
    Rect::new(rect.x - m, rect.y - m, rect.w + 2 * m, rect.h + 2 * m)
}

/// The colour a screen copy has at a point.
fn screen(at: Pt) -> [u8; 3] {
    // A fresh thread, as the capture asks for.
    thread::spawn(move || {
        let clock = Clock::new().unwrap();
        let capture = Capture::take(clock).unwrap();
        capture.flush(clock).unwrap();
        let r = capture.rect;
        let pixel = capture.pixels()[((at.y - r.y) * r.w + at.x - r.x) as usize];
        [16, 8, 0].map(|shift| (pixel >> shift) as u8)
    })
    .join()
    .unwrap()
}

fn hit(at: Pt) -> HWND {
    // SAFETY: a hit test.
    unsafe { WindowFromPoint(POINT { x: at.x, y: at.y }) }
}

fn point(at: Pt) {
    // SAFETY: moves the pointer of the test's desktop.
    unsafe { SetCursorPos(at.x, at.y) }.unwrap();
    // The window under it hears of it as soon as its thread runs.
    thread::sleep(Duration::from_millis(150));
}

fn send(input: INPUT) {
    // SAFETY: one whole input structure.
    let sent = unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    assert_eq!(sent, 1);
    thread::sleep(Duration::from_millis(60));
}

fn mouse(flags: MOUSE_EVENT_FLAGS, data: i32) {
    let mi = MOUSEINPUT {
        dwFlags: flags,
        mouseData: data as u32,
        ..Default::default()
    };
    send(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi },
    });
}

fn click(at: Pt) {
    point(at);
    mouse(MOUSEEVENTF_LEFTDOWN, 0);
    mouse(MOUSEEVENTF_LEFTUP, 0);
}

fn escape_key(down: bool) {
    let ki = KEYBDINPUT {
        wVk: VK_ESCAPE,
        dwFlags: if down {
            Default::default()
        } else {
            KEYEVENTF_KEYUP
        },
        ..Default::default()
    };
    send(INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki },
    });
}

fn escape() {
    escape_key(true);
    escape_key(false);
}

static SEEN_DOWN: AtomicU32 = AtomicU32::new(0);
static SEEN_UP: AtomicU32 = AtomicU32::new(0);

unsafe extern "system" fn count_escape(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: WH_KEYBOARD_LL supplies this structure with HC_ACTION.
    unsafe {
        if code == HC_ACTION as i32
            && (*(l.0 as *const KBDLLHOOKSTRUCT)).vkCode == u32::from(VK_ESCAPE.0)
        {
            let seen = if w.0 as u32 == WM_KEYDOWN {
                &SEEN_DOWN
            } else {
                &SEEN_UP
            };
            seen.fetch_add(1, Ordering::SeqCst);
        }
        CallNextHookEx(None, code, w, l)
    }
}

/// Counts what of the Escape key gets past the hooks that are installed after this one, as a
/// program would receive it.
struct Listener(u32, Option<thread::JoinHandle<()>>);

impl Listener {
    fn new() -> Self {
        let (ready, started) = mpsc::channel();
        let thread = thread::spawn(move || {
            // SAFETY: the hook runs on this thread, which pumps messages until told to end.
            unsafe {
                let module = GetModuleHandleW(None).unwrap();
                let hook =
                    SetWindowsHookExW(WH_KEYBOARD_LL, Some(count_escape), Some(module.into()), 0)
                        .unwrap();
                ready.send(GetCurrentThreadId()).unwrap();
                let mut message = MSG::default();
                while GetMessageW(&mut message, None, 0, 0).as_bool() {}
                UnhookWindowsHookEx(hook).unwrap();
            }
        });
        Self(started.recv().unwrap(), Some(thread))
    }

    fn seen(&self) -> (u32, u32) {
        (
            SEEN_DOWN.load(Ordering::SeqCst),
            SEEN_UP.load(Ordering::SeqCst),
        )
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // SAFETY: a message to the thread this value started.
        unsafe { PostThreadMessageW(self.0, WM_QUIT, WPARAM(0), LPARAM(0)) }.unwrap();
        self.1.take().unwrap().join().unwrap();
    }
}

const FIRST: Rect = Rect::new(120, 90, 260, 180);
const SECOND: Rect = Rect::new(460, 110, 220, 140);

#[test]
#[ignore = "shows pins on the desktop and moves the pointer"]
fn a_pin_lies_over_its_capture_and_answers_the_mouse_without_focus() {
    let run = Run::new("mouse");
    let (first, second) = (run.capture("Orders", FIRST), run.capture("Map", SECOND));
    point(Pt::new(5, 5));
    let active = foreground();
    let mut holder = run.start(&["--add", &first.id.to_text()]);
    let pid = holder.id();
    let window = pins(pid, 1)[0];
    assert_eq!(window.1, framed(FIRST));
    // SAFETY: reads a style.
    let style = unsafe { GetWindowLongPtrW(window.0, GWL_EXSTYLE) } as u32;
    let wanted = WS_EX_TOPMOST.0 | WS_EX_NOACTIVATE.0;
    assert_eq!(style & wanted, wanted);
    // A later command hands its capture over and ends; the pins stay in one process.
    assert!(ended(&mut run.start(&["--add", &second.id.to_text()])));
    pins(pid, 2);
    let list = wait("the tray's list", || {
        Some(run.list()).filter(|list| list.len() == 2)
    });
    assert_eq!(
        (list[0].title.as_str(), list[1].title.as_str()),
        ("Orders", "Map")
    );
    let place = |rect: Rect| windows(pid).iter().any(|(_, at)| *at == framed(rect));
    assert!(place(FIRST) && place(SECOND));

    // Dragging moves it.
    let middle = Pt::new(FIRST.x + 130, FIRST.y + 120);
    assert_eq!(hit(middle), window.0);
    point(middle);
    mouse(MOUSEEVENTF_LEFTDOWN, 0);
    point(Pt::new(middle.x + 20, middle.y + 15));
    point(Pt::new(middle.x + 40, middle.y + 30));
    mouse(MOUSEEVENTF_LEFTUP, 0);
    let moved = FIRST.translate(40, 30);
    wait("the pin to move", || place(moved).then_some(()));
    // One notch of the wheel is 110 %, with the point under the pointer kept, and one back.
    mouse(MOUSEEVENTF_WHEEL, 120);
    let zoomed = wait("the pin to grow", || {
        windows(pid)
            .into_iter()
            .map(|(_, at)| at)
            .find(|at| at.w == framed(Rect::new(0, 0, 286, 198)).w)
    });
    assert_eq!(zoomed.h, framed(Rect::new(0, 0, 286, 198)).h);
    mouse(MOUSEEVENTF_WHEEL, -120);
    wait("the pin to shrink", || place(moved).then_some(()));

    // The button lets the mouse through to what is under the pin; the tray takes that back.
    // SAFETY: no arguments.
    let dpi = unsafe { GetDpiForSystem() };
    let button = |tool: Tool| {
        let at = tools(FIRST.w, FIRST.h, dpi).unwrap()[mdcap_model::pins::TOOLS
            .iter()
            .position(|t| *t == tool)
            .unwrap()];
        Pt::new(moved.x + at.x + at.w / 2, moved.y + at.y + at.h / 2)
    };
    click(button(Tool::Through));
    wait("the pin to let the mouse through", || {
        run.list()[0].through.then_some(())
    });
    let inside = Pt::new(moved.x + 60, moved.y + 120);
    assert_ne!(hit(inside), window.0);
    run.order(Order::Show(run.list()[0].serial));
    wait("the pin to take the mouse", || {
        (hit(inside) == window.0).then_some(())
    });
    assert!(!run.list()[0].through);

    // Escape closes the pin under the pointer, and only that one.
    point(Pt::new(5, 5));
    escape();
    assert_eq!(windows(pid).len(), 2);
    point(inside);
    escape();
    pins(pid, 1);
    assert!(place(SECOND));
    // Nothing of all this took the focus.
    assert_eq!(foreground(), active);
    // A second press that moves on is a drag, as a tap and a drag on a touchpad are.
    let at = Pt::new(SECOND.x + 60, SECOND.y + 100);
    click(at);
    mouse(MOUSEEVENTF_LEFTDOWN, 0);
    let at = Pt::new(at.x + 30, at.y + 20);
    point(at);
    mouse(MOUSEEVENTF_LEFTUP, 0);
    wait("the pin to move", || {
        place(SECOND.translate(30, 20)).then_some(())
    });
    // Long enough for the next press not to count as another of these.
    thread::sleep(Duration::from_millis(700));
    // A double click closes the last one, and the process goes with it. The pin is there until
    // the button is up, so the release does not go to what is below.
    click(at);
    mouse(MOUSEEVENTF_LEFTDOWN, 0);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(windows(pid).len(), 1, "closed by the press");
    mouse(MOUSEEVENTF_LEFTUP, 0);
    assert!(ended(&mut holder));
    assert_eq!(edge::listed(Some(&run.name)), Shown::None);
}

#[test]
#[ignore = "shows a pin on the desktop and moves the pointer"]
fn nothing_of_an_escape_that_closed_a_pin_reaches_a_program() {
    let run = Run::new("escape");
    let stored = run.capture("Orders", FIRST);
    point(Pt::new(5, 5));
    // Installed first, so the pin's hook is asked before it.
    let listener = Listener::new();
    let mut holder = run.start(&["--add", &stored.id.to_text()]);
    let pid = holder.id();
    pins(pid, 1);
    let inside = Pt::new(FIRST.x + 60, FIRST.y + 120);
    point(inside);
    escape_key(true);
    pins(pid, 0);
    // The key is held: the process stays for its repeats and its release.
    escape_key(true);
    thread::sleep(Duration::from_millis(300));
    assert!(
        holder.try_wait().unwrap().is_none(),
        "ended with the key down"
    );
    escape_key(true);
    assert_eq!(listener.seen(), (0, 0));
    escape_key(false);
    assert!(ended(&mut holder));
    assert_eq!(listener.seen(), (0, 0));
    escape();
    assert_eq!(listener.seen(), (1, 1));
}

#[test]
#[ignore = "shows a pin on the desktop and moves the pointer"]
fn the_menu_of_a_pin_closes_without_a_choice_and_acts_on_one() {
    let run = Run::new("menu");
    let stored = run.capture("Orders", FIRST);
    point(Pt::new(5, 5));
    let active = foreground();
    let mut holder = run.start(&["--add", &stored.id.to_text()]);
    let pid = holder.id();
    pins(pid, 1);
    let inside = Pt::new(FIRST.x + 40, FIRST.y + 60);
    let menu = || of_class(pid, w!("#32768")).first().copied();
    let open = || {
        point(inside);
        mouse(MOUSEEVENTF_RIGHTDOWN, 0);
        mouse(MOUSEEVENTF_RIGHTUP, 0);
        wait("the menu", menu).1
    };
    let gone = || wait("the menu to close", || menu().is_none().then_some(()));
    // The window is not active, so nothing but the pin's own hooks closes the menu.
    open();
    escape();
    gone();
    assert_eq!(windows(pid).len(), 1, "Escape was for the menu");
    open();
    click(Pt::new(5, 5));
    gone();
    assert_eq!(windows(pid).len(), 1);
    // The last item closes every pin.
    let at = open();
    click(Pt::new(at.x + at.w / 2, at.bottom() - at.h / 24 - 4));
    assert!(ended(&mut holder));
    assert_eq!(foreground(), active);
}

#[test]
#[ignore = "shows a pin on the desktop and copies the screen"]
fn a_pin_is_left_out_of_a_screen_copy_until_the_setting_says_otherwise() {
    let run = Run::new("exclude");
    let stored = run.capture("Orders", FIRST);
    point(Pt::new(5, 5));
    let mut holder = run.start(&["--add", &stored.id.to_text()]);
    pins(holder.id(), 1);
    let inside = Pt::new(FIRST.x + 20, FIRST.y + 150);
    thread::sleep(Duration::from_millis(400));
    assert_ne!(screen(inside), COLOUR, "the pin is in the copy");
    run.set("exclude_pins=false");
    wait("the pin to be in a copy", || {
        (screen(inside) == COLOUR).then_some(())
    });
    run.set("exclude_pins=true");
    wait("the pin to leave the copies", || {
        (screen(inside) != COLOUR).then_some(())
    });
    run.order(Order::CloseAll);
    assert!(ended(&mut holder));
}

/// Where a drag at `at` snaps to with only this window's edges on offer, as the overlay works
/// it out from the windows in front.
fn snapped(at: Pt, hwnd: HWND, rect: Rect) -> Pt {
    let displays: Vec<_> = mdcap_capture::displays()
        .unwrap()
        .into_iter()
        .map(|display| display.rect)
        .collect();
    let bounds = displays.iter().copied().reduce(Rect::union).unwrap();
    let desktop = Snapshot::sample()
        .unwrap()
        .read(Clock::new().unwrap(), bounds)
        .unwrap();
    let window = Window {
        identity: (hwnd.0 as usize, std::process::id()),
        rect,
        rounded: None,
        pass_through: None,
    };
    let limit = Duration::from_secs(5);
    window_geometry(&[window], &desktop.stacking, &displays, limit)
        .unwrap()
        .snap(at, 8, None)
}

#[test]
#[ignore = "shows a pin and a window on the desktop"]
fn a_pin_left_out_of_captures_hides_nothing_under_it_from_the_overlay() {
    let run = Run::new("under");
    let stored = run.capture("Orders", FIRST);
    point(Pt::new(5, 5));
    // The pin covers this window's left edge.
    let rect = Rect::new(FIRST.x + 60, FIRST.y + 30, 300, 100);
    // SAFETY: a plain window of this thread.
    let below = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("under a pin"),
            WS_POPUP | WS_VISIBLE,
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            None,
            None,
            None,
            None,
        )
    }
    .unwrap();
    let near = Pt::new(rect.x + 3, rect.y + 50);
    let edge = Pt::new(rect.x, near.y);
    assert_eq!(snapped(near, below, rect), edge, "without a pin");
    let mut holder = run.start(&["--add", &stored.id.to_text()]);
    pins(holder.id(), 1);
    assert_eq!(snapped(near, below, rect), edge, "the pin hides the edge");
    // One that is in the captures does hide it.
    run.set("exclude_pins=false");
    wait("the pin to cover the edge", || {
        (snapped(near, below, rect) == near).then_some(())
    });
    run.order(Order::CloseAll);
    assert!(ended(&mut holder));
    // SAFETY: this thread's window.
    unsafe { DestroyWindow(below) }.unwrap();
}

#[test]
#[ignore = "shows pins on the desktop"]
fn saved_pins_outlive_a_run_that_did_not_know_whether_to_bring_them_back() {
    let run = Run::new("unknown");
    run.set("restore_pins=true");
    let (first, second) = (run.capture("Orders", FIRST), run.capture("Map", SECOND));
    point(Pt::new(5, 5));
    let mut holder = run.start(&["--add", &first.id.to_text()]);
    pins(holder.id(), 1);
    assert!(edge::close(Some(&run.name)));
    assert!(ended(&mut holder));
    // The setting cannot be read, so nothing is brought back and nothing is forgotten.
    run.set("restore_pins=perhaps");
    let mut holder = run.start(&["--add", &second.id.to_text()]);
    assert_eq!(pins(holder.id(), 1)[0].1, framed(SECOND));
    thread::sleep(Duration::from_millis(300));
    assert_eq!(windows(holder.id()).len(), 1);
    // Now it can: the old one comes back beside the new one, and both are saved.
    run.set("restore_pins=true");
    pins(holder.id(), 2);
    assert!(edge::close(Some(&run.name)));
    assert!(ended(&mut holder));
    let mut holder = run.start(&["--restore"]);
    let back = pins(holder.id(), 2);
    for rect in [FIRST, SECOND] {
        assert!(back.iter().any(|(_, at)| *at == framed(rect)));
    }
    // Turned off, nothing is kept.
    run.set("restore_pins=false");
    wait("the saved pins to go", || {
        (!run.root.join("pins").exists()).then_some(())
    });
    run.order(Order::CloseAll);
    assert!(ended(&mut holder));
}

#[test]
#[ignore = "shows pins on the desktop"]
fn pins_come_back_after_a_restart_unless_closed_or_deleted() {
    let run = Run::new("restore");
    run.set("restore_pins=true");
    let (first, second) = (run.capture("Orders", FIRST), run.capture("Map", SECOND));
    point(Pt::new(5, 5));
    let mut holder = run.start(&["--add", &first.id.to_text()]);
    pins(holder.id(), 1);
    assert!(ended(&mut run.start(&["--add", &second.id.to_text()])));
    pins(holder.id(), 2);
    // The tray program ends: so do the pins, and they are kept.
    assert!(edge::close(Some(&run.name)));
    assert!(ended(&mut holder));
    let saved = run.root.join("pins");
    assert_eq!(fs::read_dir(&saved).unwrap().count(), 3);
    let mut holder = run.start(&["--restore"]);
    let back = pins(holder.id(), 2);
    for rect in [FIRST, SECOND] {
        assert!(back.iter().any(|(_, at)| *at == framed(rect)));
    }
    // Deleting a capture leaves its pin on the screen, and it does not come back.
    mdcap_library::discard(&run.root, &first).unwrap();
    thread::sleep(Duration::from_millis(300));
    assert_eq!(windows(holder.id()).len(), 2);
    edge::close(Some(&run.name));
    assert!(ended(&mut holder));
    let mut holder = run.start(&["--restore"]);
    assert_eq!(pins(holder.id(), 1)[0].1, framed(SECOND));
    // Closing forgets it, picture included.
    run.order(Order::CloseAll);
    assert!(ended(&mut holder));
    assert!(!saved.exists());
    // With nothing to bring back the process ends by itself.
    assert!(ended(&mut run.start(&["--restore"])));
}

#[test]
#[ignore = "shows the overlay and a pin on the desktop"]
fn ctrl_p_on_the_overlay_pins_the_selection_where_it_was() {
    let run = Run::new("overlay");
    let script = run.root.join("script.txt");
    // The keys come from a script; none is registered.
    fs::write(
        &script,
        "0 move 210 200\n40 down 210 200\n80 drag 400 330\n120 up 400 330\n200 key pin\n",
    )
    .unwrap();
    let mut shot = Command::new(env!("CARGO_BIN_EXE_mdcap-app"));
    shot.args(["shot", "--no-clipboard", "--no-gpu", "--mode", "select"])
        .arg("--library")
        .arg(&run.root)
        .args(["--recorder-instance", &run.name])
        .arg("--folder")
        .arg(run.root.join("exports"))
        .arg("--script")
        .arg(&script)
        .stdin(Stdio::null());
    assert!(ended(&mut shot.spawn().unwrap()));
    let entries = mdcap_library::history(&run.root).unwrap().entries;
    assert_eq!(entries.len(), 1, "captures in the library");
    assert!(entries[0].capture.used);
    let pinned = mdcap_library::pinned_picture(&run.root, entries[0].capture.id).unwrap();
    let list = wait("the pin", || {
        Some(run.list()).filter(|list| !list.is_empty())
    });
    // The window's title can be longer than the tray shows.
    let title = &list[0].title;
    assert!(
        !title.is_empty() && pinned.title.starts_with(title.as_str()),
        "{title:?} for {:?}",
        pinned.title
    );
    let hwnd = edge::window(Some(&run.name)).unwrap();
    let mut pid = 0;
    // SAFETY: reads the owner of a window.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    assert_eq!(pins(pid, 1)[0].1, framed(pinned.rect), "the pin's place");
    run.order(Order::CloseAll);
}

/// What an update does to pins: Setup asks for this quit before it replaces anything, and goes
/// on only when it can hold the launch gate alone. It names every mdcap process of the account,
/// so it runs on a machine that has no other.
#[test]
#[ignore = "ends every mdcap of this account; only for a hosted runner"]
fn setup_ends_the_pins_and_they_come_back_only_with_the_setting() {
    if std::env::var_os("GITHUB_ACTIONS").is_none() {
        println!("SKIP: this would close the pins and the tray program of the person working here");
        return;
    }
    let run = Run::new("setup");
    let first = run.capture("Orders", FIRST);
    let local = run.root.join("local");
    let settings = local.join("mdcap").join("settings.txt");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    // The ordinary mdcap, whose files are this test's own.
    let start = |arguments: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_mdcap-app"))
            .arg("pin")
            .args(arguments)
            .arg("--library")
            .arg(&run.root)
            .env("LOCALAPPDATA", &local)
            .env("APPDATA", &local)
            .stdin(Stdio::null())
            .spawn()
            .unwrap()
    };
    let gate_is_free = || {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(local.join("mdcap").join("setup.lock"))
            .is_ok()
    };
    let mdcap = || {
        let program = PathBuf::from(env!("CARGO_BIN_EXE_mdcap-app")).with_file_name("mdcap.exe");
        let mut command = Command::new(program);
        command.env("LOCALAPPDATA", &local).env("APPDATA", &local);
        command
    };
    let quit = || mdcap().args(["--quit", "--wait"]).status().unwrap().code();
    let add = || {
        let holder = start(&["--add", &first.id.to_text()]);
        pins(holder.id(), 1);
        holder
    };
    // Stands for an open window: a program of mdcap that a quit does not end.
    let window = || {
        Command::new(env!("CARGO_BIN_EXE_mdcap-app"))
            .args(["codec", "--worker"])
            .env("LOCALAPPDATA", &local)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    };
    let refused = |holder: &mut Child| {
        let mut window = window();
        assert_eq!(quit(), Some(1), "Setup is told that mdcap is busy");
        assert!(window.try_wait().unwrap().is_none());
        assert!(holder.try_wait().unwrap().is_none());
        assert_eq!(
            windows(holder.id()).len(),
            1,
            "a refused Setup costs no pin"
        );
        window.kill().unwrap();
        window.wait().unwrap();
    };
    point(Pt::new(5, 5));
    fs::write(&settings, "version=1\nrestore_pins=false\n").unwrap();
    // Without a tray program.
    let mut holder = add();
    refused(&mut holder);
    assert_eq!(quit(), Some(0));
    assert!(ended(&mut holder));
    // With one, whose standby child is not in the way.
    let mut tray = mdcap().stdin(Stdio::null()).spawn().unwrap();
    let file = run.root.join("status.txt");
    wait("the standby child", || {
        let asked = mdcap().arg("--status").arg(&file).status().unwrap();
        let text = fs::read_to_string(&file).unwrap_or_default();
        let status = mdcap::status::Status::parse(&text);
        (asked.success() && status.standby == "ready").then_some(())
    });
    let mut holder = add();
    refused(&mut holder);
    assert!(tray.try_wait().unwrap().is_none(), "nor the tray program");
    assert_eq!(quit(), Some(0));
    assert!(ended(&mut holder) && ended(&mut tray));
    for (restore, back) in [("false", 0), ("true", 1)] {
        fs::write(&settings, format!("version=1\nrestore_pins={restore}\n")).unwrap();
        let mut holder = add();
        // The list follows the window by a moment. The page with the updates reads this one.
        wait("the pin in the list", || {
            matches!(edge::listed(None), Shown::Pins(pins) if pins.len() == 1).then_some(())
        });
        assert!(!gate_is_free(), "a pin's process holds the gate");
        assert_eq!(quit(), Some(0), "restore_pins={restore}");
        assert!(ended(&mut holder));
        assert_eq!(edge::listed(None), Shown::None);
        assert!(gate_is_free());
        // What the tray program starts when it is up again.
        let mut holder = start(&["--restore"]);
        if back == 1 {
            assert_eq!(pins(holder.id(), 1)[0].1, framed(FIRST));
            edge::order(None, Order::CloseAll);
        }
        assert!(ended(&mut holder));
    }
}
