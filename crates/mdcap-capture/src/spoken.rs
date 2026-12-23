//! What a screen reader hears of windows that never take the focus.
//!
//! Such a window has no focused control a reader could follow, so it does two things. Its
//! **name** says what it is, how it stands and which controls it has; a reader finds it under
//! the pointer or a finger, or in its list of windows, and Windows itself reports each change
//! of the name. What has to be heard at once is **announced**: the window is marked as a live
//! region and Windows is told that it changed, whereupon a reader speaks the name.
//!
//! Names are set on the window's own thread and cost one call when nothing changed. The mark
//! is an annotation on the window (`IAccPropServices`), which needs COM, so it and the event are
//! left to a thread of their own: the overlay never waits for either. The thread starts with
//! the first announcement that somebody may listen for, and then sleeps in Windows. The marks are taken off before their window goes, as
//! Windows asks. The resident has none of this; what it says are Windows' own notifications and
//! menus.

use std::{
    iter::once,
    sync::{Mutex, OnceLock, PoisonError, mpsc},
    time::Duration,
};

use mdcap_model::geom::Rect;
use windows::Win32::{
    Foundation::{HWND, RECT},
    System::{
        Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx},
        Variant::VARIANT,
    },
    UI::{
        Accessibility::{
            CAccPropServices, IAccPropServices, IsWinEventHookInstalled, LiveSetting_Property_GUID,
            NotifyWinEvent, PROPID_ACC_ROLE, Polite, ROLE_SYSTEM_STATUSBAR,
        },
        WindowsAndMessaging::{
            CHILDID_SELF, EVENT_OBJECT_LIVEREGIONCHANGED, GetWindowRect, GetWindowTextLengthW,
            GetWindowTextW, IsWindowVisible, OBJID_CLIENT, SetWindowTextW,
        },
    },
};
use windows::core::PCWSTR;

use crate::overlay::{Notice, Overlay};
use crate::pins::PinWindow;

/// The most of a name that is given, in UTF-16 units. A page's text can be in it.
const LONGEST: usize = 600;

fn title(hwnd: HWND) -> String {
    // SAFETY: the buffer is as long as it says. The window belongs to this thread, so nothing
    // is waited for.
    unsafe {
        let mut text = vec![0u16; GetWindowTextLengthW(hwnd).max(0) as usize + 1];
        let length = GetWindowTextW(hwnd, &mut text).max(0) as usize;
        String::from_utf16_lossy(&text[..length])
    }
}

/// Gives a window of this thread its name. Whether it had another one.
fn name(hwnd: HWND, words: &str) -> bool {
    let words = words.replace(char::is_control, " ");
    let mut wide: Vec<u16> = words.encode_utf16().take(LONGEST).collect();
    // Not half of a pair.
    wide.pop_if(|unit| (0xd800..0xdc00).contains(unit));
    if title(hwnd).encode_utf16().eq(wide.iter().copied()) {
        return false;
    }
    wide.push(0);
    // SAFETY: the text ends with a zero and outlives the call.
    unsafe { SetWindowTextW(hwnd, PCWSTR(wide.as_ptr())) }.is_ok()
}

/// How a reader is to take an announcing window.
#[derive(Clone, Copy, PartialEq, Eq)]
enum As {
    /// Words and nothing else, as a notice is.
    Status,
    /// A panel whose state changed.
    Panel,
}

enum Order {
    Say(isize, As),
    /// Take the marks off, and then say so.
    Clear(isize, mpsc::Sender<()>),
}

static ANNOUNCER: OnceLock<Option<mpsc::Sender<Order>>> = OnceLock::new();
/// The windows of this process that may have marks.
static MARKED: Mutex<Vec<isize>> = Mutex::new(Vec::new());
/// How long the end of a window waits for its marks to go. It takes well under a millisecond;
/// this is for a thread that is not scheduled.
const CLEARED: Duration = Duration::from_millis(100);

/// Whether any program may want to hear of announcements. Every reader does it with a hook,
/// UI Automation's clients too, since these windows are no providers of their own; without one
/// Windows drops the event. It errs on the side of yes: Explorer's own hooks count, so on an
/// ordinary desktop this is true without a reader. `UiaClientsAreListening` says the same there,
/// and Narrator does not set the screen reader flag, so nothing better is known.
fn listened_to() -> bool {
    // SAFETY: a query without arguments to keep alive.
    unsafe { IsWinEventHookInstalled(EVENT_OBJECT_LIVEREGIONCHANGED) }.as_bool()
}

/// Has readers speak the window's name, if there are any. Does not wait.
fn announce(hwnd: HWND, how: As) {
    if !listened_to() {
        return;
    }
    let announcer = ANNOUNCER.get_or_init(|| {
        let (sender, orders) = mpsc::channel();
        std::thread::Builder::new()
            .name("announcer".into())
            .spawn(move || serve(&orders))
            .ok()
            .map(|_| sender)
    });
    if let Some(announcer) = announcer {
        let window = hwnd.0 as isize;
        let mut marked = MARKED.lock().unwrap_or_else(PoisonError::into_inner);
        if !marked.contains(&window) {
            marked.push(window);
        }
        let _ = announcer.send(Order::Say(window, how));
    }
}

/// Takes the marks off a window that is about to go. Costs nothing for one without any.
pub(crate) fn forget(hwnd: HWND) {
    let window = hwnd.0 as isize;
    {
        let mut marked = MARKED.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(at) = marked.iter().position(|marked| *marked == window) else {
            return;
        };
        marked.swap_remove(at);
    }
    if let Some(Some(announcer)) = ANNOUNCER.get() {
        let (done, cleared) = mpsc::channel();
        if announcer.send(Order::Clear(window, done)).is_ok() {
            let _ = cleared.recv_timeout(CLEARED);
        }
    }
}

fn serve(orders: &mpsc::Receiver<Order>) {
    // SAFETY: this thread's own apartment, for as long as the process lives. The calls accept
    // the handle of a window that has gone.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let marks: Option<IAccPropServices> =
            CoCreateInstance(&CAccPropServices, None, CLSCTX_INPROC_SERVER)
                .inspect_err(|error| eprintln!("Announcements: {error}"))
                .ok();
        let (object, child) = (OBJID_CLIENT.0, CHILDID_SELF);
        for order in orders {
            match order {
                Order::Say(window, how) => {
                    let hwnd = HWND(window as *mut _);
                    if let Some(marks) = &marks {
                        let mark = |what, value: i32| {
                            let value = VARIANT::from(value);
                            let _ = marks.SetHwndProp(hwnd, object as u32, child, what, &value);
                        };
                        mark(LiveSetting_Property_GUID, Polite.0);
                        if how == As::Status {
                            mark(PROPID_ACC_ROLE, ROLE_SYSTEM_STATUSBAR as i32);
                        }
                    }
                    NotifyWinEvent(EVENT_OBJECT_LIVEREGIONCHANGED, hwnd, object, child as i32);
                }
                Order::Clear(window, done) => {
                    if let Some(marks) = &marks {
                        let both = [LiveSetting_Property_GUID, PROPID_ACC_ROLE];
                        let hwnd = HWND(window as *mut _);
                        let _ = marks.ClearHwndProps(hwnd, object as u32, child, &both);
                    }
                    let _ = done.send(());
                }
            }
        }
    }
}

/// Names a window that is not one of this crate's, on its own thread. `aloud` gets the name it
/// had, when that was another one, and answers whether the new one is to be spoken.
pub fn window_says(hwnd: isize, words: &str, aloud: impl FnOnce(&str) -> bool) {
    let hwnd = HWND(hwnd as *mut _);
    let before = title(hwnd);
    if name(hwnd, words) && aloud(&before) {
        announce(hwnd, As::Panel);
    }
}

/// A window that [`window_says`] spoke for is about to be destroyed by its thread.
pub fn window_goes(hwnd: isize) {
    forget(HWND(hwnd as *mut _));
}

impl Notice {
    /// Names a window that is a panel, or marks beside one. `aloud` is as for [`window_says`].
    pub fn called(&self, words: &str, aloud: impl FnOnce(&str) -> bool) {
        window_says(self.0.0.0 as isize, words, aloud);
    }

    /// Names a window that is only words, and has them spoken when they are new.
    pub fn says(&self, words: &str) {
        if name(self.0.0, words) {
            announce(self.0.0, As::Status);
        }
    }
}

impl PinWindow {
    /// Names the pin.
    pub fn called(&self, words: &str) {
        name(self.0.0, words);
    }
}

/// How the overlay stands, in words.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Spoken {
    /// What it is: "mdcap screenshot".
    pub title: &'static str,
    /// What it waits for or shows. A new one is announced.
    pub stage: &'static str,
    /// What changes too often to be announced, such as the size.
    pub detail: String,
    /// A hint or a reason that is on the screen now. A new one is announced.
    pub said: Option<String>,
    /// Each panel's rectangle and its name.
    pub panels: Vec<(Rect, String)>,
}

impl Spoken {
    fn words(&self) -> String {
        let mut words = format!("{}: {}", self.title, self.stage);
        if !self.detail.is_empty() {
            words = format!("{words} {}", self.detail);
        }
        if let Some(said) = &self.said {
            words = format!("{words}. {said}");
        }
        words
    }

    /// Whether this is worth speaking after what the window was called before.
    fn aloud(&self, before: &str) -> bool {
        !before.starts_with(&format!("{}: {}", self.title, self.stage))
            || self
                .said
                .as_ref()
                .is_some_and(|said| !before.ends_with(&format!(". {said}")))
    }
}

/// Which window shows each panel: the smallest one that holds all of it, because a panel can
/// be drawn with a shadow round it.
fn holders(windows: &[Rect], panels: &[(Rect, String)]) -> Vec<Option<usize>> {
    let area = |r: &Rect| i64::from(r.w) * i64::from(r.h);
    panels
        .iter()
        .map(|(panel, _)| {
            windows
                .iter()
                .enumerate()
                .filter(|(_, window)| window.intersect(*panel) == Some(*panel))
                .min_by_key(|(_, window)| area(window))
                .map(|(index, _)| index)
        })
        .collect()
}

impl Overlay<'_> {
    /// Names the overlay and its panels as they are on the screen now, and announces what is
    /// new. Call after the controls were shown.
    pub fn spoken(&self, spoken: &Spoken) {
        let words = spoken.words();
        let mut heard = false;
        for surface in &self.surfaces {
            for window in once(&surface.image).chain(&surface.live_input) {
                let before = title(window.0);
                // SAFETY: a query about this thread's window.
                let visible = unsafe { IsWindowVisible(window.0) }.as_bool();
                if name(window.0, &words) && visible && !heard && spoken.aloud(&before) {
                    // One display says it for all.
                    heard = true;
                    announce(window.0, As::Panel);
                }
            }
        }
        let windows: Vec<(HWND, Rect)> = self
            .controls
            .iter()
            .filter_map(|window| {
                let mut r = RECT::default();
                // SAFETY: queries about this thread's windows.
                let shown = unsafe {
                    IsWindowVisible(window.0).as_bool() && GetWindowRect(window.0, &mut r).is_ok()
                };
                let rect = Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
                shown.then_some((window.0, rect))
            })
            .collect();
        let rects: Vec<Rect> = windows.iter().map(|(_, rect)| *rect).collect();
        let holders = holders(&rects, &spoken.panels);
        for (index, (hwnd, _)) in windows.iter().enumerate() {
            // The windows are handed out in drawing order, so one can show another thing now.
            let panel = holders.iter().position(|holder| *holder == Some(index));
            name(*hwnd, panel.map_or("", |panel| &spoken.panels[panel].1));
        }
    }
}

/// The names of this thread's visible windows, read back from Windows; those without one are
/// left out.
#[cfg(feature = "test-hooks")]
pub fn window_names() -> Vec<String> {
    use windows::Win32::{
        Foundation::LPARAM, System::Threading::GetCurrentThreadId,
        UI::WindowsAndMessaging::EnumThreadWindows,
    };
    use windows::core::BOOL;

    unsafe extern "system" fn each(hwnd: HWND, names: LPARAM) -> BOOL {
        // SAFETY: the list outlives the enumeration, which calls back on this thread.
        unsafe {
            if IsWindowVisible(hwnd).as_bool() {
                (*(names.0 as *mut Vec<String>)).push(title(hwnd));
            }
        }
        true.into()
    }
    let mut names: Vec<String> = Vec::new();
    // SAFETY: as above; the callback only reads windows of this thread.
    unsafe {
        let _ = EnumThreadWindows(
            GetCurrentThreadId(),
            Some(each),
            LPARAM(&raw mut names as isize),
        );
    }
    names.retain(|name| !name.is_empty());
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::Tile;

    fn tile(rect: Rect) -> Tile<'static> {
        const CLEAR: [u8; 40 * 20 * 4] = [0; 40 * 20 * 4];
        assert_eq!((rect.w, rect.h), (40, 20));
        Tile {
            rect,
            bgra: &CLEAR,
            serial: 0,
        }
    }

    #[test]
    fn a_window_is_named_once_and_whole() {
        let notice = Notice::new(&tile(Rect::new(-9000, -9000, 40, 20))).unwrap();
        let hwnd = notice.0.0;
        assert_eq!(title(hwnd), "");
        assert!(name(hwnd, "Copied 780 \u{d7} 352"));
        assert_eq!(title(hwnd), "Copied 780 \u{d7} 352");
        assert!(!name(hwnd, "Copied 780 \u{d7} 352"));
        // A name is one line, and a very long one is cut between characters.
        assert!(name(hwnd, "a\tb\r\nc"));
        assert_eq!(title(hwnd), "a b  c");
        assert!(!name(hwnd, "a\tb\r\nc"));
        let long = format!("x{}", "\u{1f4cc}".repeat(LONGEST));
        assert!(name(hwnd, &long));
        assert_eq!(title(hwnd).chars().count(), LONGEST / 2);
        assert!(!title(hwnd).contains('\u{fffd}'));
        assert!(!name(hwnd, &long));
        let mut before = String::new();
        notice.called("", |name| {
            before = name.into();
            false
        });
        assert_eq!(before.chars().count(), LONGEST / 2);
        assert_eq!(title(hwnd), "");
        notice.called("", |_| panic!("asked about a name that did not change"));
    }

    #[test]
    fn the_announcer_starts_only_where_something_listens() {
        // Whether anything does is the desktop's: Explorer alone is enough on an ordinary one.
        let listens = listened_to();
        let notice = Notice::new(&tile(Rect::new(-9000, -9000, 40, 20))).unwrap();
        let window = notice.0.0.0 as isize;
        let marked = || MARKED.lock().unwrap().contains(&window);
        notice.says("Copied");
        assert_eq!(title(notice.0.0), "Copied");
        assert_eq!((ANNOUNCER.get().is_some(), marked()), (listens, listens));
        drop(notice);
        assert!(!marked(), "the marks go with the window");
    }

    #[test]
    fn a_pin_answers_to_its_name() {
        let pin = PinWindow::open(3, "Orders").unwrap();
        pin.called("Pinned: Orders, 780 \u{d7} 352");
        assert_eq!(title(pin.0.0), "Pinned: Orders, 780 \u{d7} 352");
    }

    #[test]
    fn a_new_stage_or_hint_is_spoken_and_a_new_size_is_not() {
        let mut spoken = Spoken {
            title: "mdcap screenshot",
            stage: "select an area",
            ..Spoken::default()
        };
        assert!(spoken.aloud(""));
        let first = spoken.words();
        assert_eq!(first, "mdcap screenshot: select an area");
        assert!(!spoken.aloud(&first));
        spoken.stage = "selected";
        spoken.detail = "780 \u{d7} 352".into();
        assert!(spoken.aloud(&first));
        let second = spoken.words();
        spoken.detail = "781 \u{d7} 352".into();
        assert!(!spoken.aloud(&second));
        spoken.said = Some("Colour copied".into());
        assert!(spoken.aloud(&second));
        let third = spoken.words();
        assert!(third.ends_with("781 \u{d7} 352. Colour copied"));
        spoken.detail = "782 \u{d7} 352".into();
        assert!(!spoken.aloud(&third));
        // A hint that goes away is no news.
        spoken.said = None;
        assert!(!spoken.aloud(&third));
    }

    #[test]
    fn a_panel_is_the_smallest_window_that_holds_it() {
        let windows = [
            Rect::new(0, 0, 1920, 1080),
            Rect::new(90, 90, 220, 60),
            Rect::new(100, 100, 40, 40),
        ];
        let panel = |r| (r, String::new());
        let panels = [
            panel(Rect::new(100, 100, 200, 40)),
            panel(Rect::new(100, 100, 40, 40)),
            panel(Rect::new(1900, 0, 40, 40)),
        ];
        assert_eq!(holders(&windows, &panels), [Some(1), Some(2), None]);
    }

    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};
    use windows::Win32::UI::Accessibility::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    static RENAMED: AtomicU32 = AtomicU32::new(0);

    unsafe extern "system" fn renamed(
        _: HWINEVENTHOOK,
        _: u32,
        _: HWND,
        object: i32,
        _: i32,
        _: u32,
        _: u32,
    ) {
        if object == OBJID_WINDOW.0 {
            RENAMED.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[windows::core::implement(IUIAutomationEventHandler)]
    struct Heard(mpsc::Sender<String>);

    impl IUIAutomationEventHandler_Impl for Heard_Impl {
        fn HandleAutomationEvent(
            &self,
            sender: windows::core::Ref<'_, IUIAutomationElement>,
            event: UIA_EVENT_ID,
        ) -> windows::core::Result<()> {
            assert_eq!(event, UIA_LiveRegionChangedEventId);
            // SAFETY: the element is alive for the call.
            let name = unsafe { sender.ok()?.CurrentName()? };
            let _ = self.0.send(name.to_string());
            Ok(())
        }
    }

    /// What a screen reader does: it listens to UI Automation and asks the window that spoke.
    #[test]
    #[ignore = "opens a window on the desktop and asks UI Automation about it"]
    fn ui_automation_hears_a_notice_and_takes_it_for_a_status() {
        let (opened, window) = mpsc::channel();
        let (say, words) = mpsc::channel::<&str>();
        // The window's thread serves its messages, as the interface does.
        let owner = std::thread::spawn(move || {
            let notice = Notice::new(&tile(Rect::new(200, 200, 40, 20))).unwrap();
            // SAFETY: the hook reports to this thread, whose messages are served below.
            let hook = unsafe {
                SetWinEventHook(
                    EVENT_OBJECT_NAMECHANGE,
                    EVENT_OBJECT_NAMECHANGE,
                    None,
                    Some(renamed),
                    std::process::id(),
                    0,
                    WINEVENT_OUTOFCONTEXT,
                )
            };
            notice.says("Copied");
            opened.send(notice.0.0.0 as isize).unwrap();
            loop {
                match words.try_recv() {
                    Ok(words) => notice.says(words),
                    Err(mpsc::TryRecvError::Disconnected) => break,
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                crate::next_event(Some(10)).unwrap();
            }
            // SAFETY: this thread's own hook.
            unsafe {
                let _ = UnhookWinEvent(hook);
            }
        });
        let hwnd = HWND(window.recv().unwrap() as *mut _);
        // SAFETY: a client of UI Automation in this thread's apartment. The handler is removed
        // before the window goes.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).unwrap();
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).unwrap();
            let element = automation.ElementFromHandle(hwnd).unwrap();
            assert_eq!(element.CurrentName().unwrap().to_string(), "Copied");
            let live = || {
                let value = element.GetCurrentPropertyValue(UIA_LiveSettingPropertyId);
                value.ok().and_then(|value| i32::try_from(&value).ok())
            };
            println!("listened to before the client: {}", listened_to());
            let (send, heard) = mpsc::channel();
            let handler: IUIAutomationEventHandler = Heard(send).into();
            automation
                .AddAutomationEventHandler(
                    UIA_LiveRegionChangedEventId,
                    &element,
                    TreeScope_Element,
                    None,
                    &handler,
                )
                .unwrap();
            let until = Instant::now() + Duration::from_secs(10);
            while !listened_to() {
                assert!(Instant::now() < until, "a client listens and is not seen");
                std::thread::sleep(Duration::from_millis(20));
            }
            let renamed = RENAMED.load(Ordering::Relaxed);
            say.send("Colour copied").unwrap();
            let name = heard.recv_timeout(Duration::from_secs(20)).unwrap();
            assert_eq!(name, "Colour copied");
            assert!(RENAMED.load(Ordering::Relaxed) > renamed, "no name change");
            assert_eq!(live(), Some(Polite.0));
            let kind = element.CurrentControlType().unwrap();
            assert_eq!(kind, UIA_StatusBarControlTypeId);
            // The marks go before the window does.
            assert!(MARKED.lock().unwrap().contains(&(hwnd.0 as isize)));
            forget(hwnd);
            assert!(!MARKED.lock().unwrap().contains(&(hwnd.0 as isize)));
            assert_ne!(live(), Some(Polite.0));
            automation
                .RemoveAutomationEventHandler(UIA_LiveRegionChangedEventId, &element, &handler)
                .unwrap();
        }
        drop(say);
        owner.join().unwrap();
    }
}
