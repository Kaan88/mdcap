use super::*;
use mdcap_model::recording::ProcessIdentity;
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::{
            Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute},
            Gdi::{
                BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect,
                PAINTSTRUCT, UpdateWindow,
            },
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

const WIDTH: usize = 400;
const HEIGHT: usize = 300;
const RESIZE: u32 = WM_APP + 1;
const FLASH: u32 = WM_APP + 2;
const SHOW: u32 = WM_APP + 3;

pub(super) struct TestWindow {
    handle: usize,
    thread: Option<thread::JoinHandle<()>>,
}

impl TestWindow {
    fn spawn() -> Self {
        Self::open(100, 100, true)
    }

    pub(super) fn open(x: i32, y: i32, topmost: bool) -> Self {
        Self::open_as(x, y, topmost, w!("mdcap R14d recorder test"))
    }

    /// A window of another class than mdcap's own, which the recorder treats as an
    /// application's window (its own "mdcap ..." classes are passed over).
    pub(super) fn open_as(x: i32, y: i32, topmost: bool, class: windows::core::PCWSTR) -> Self {
        // The class name is a static literal: only its address crosses the thread.
        let class = class.0 as usize;
        let (send, ready) = mpsc::sync_channel(1);
        let thread = thread::spawn(move || {
            // SAFETY: This thread owns the test window and pumps its messages.
            unsafe {
                let previous =
                    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                assert!(!previous.0.is_null());
                let instance = GetModuleHandleW(None).unwrap().into();
                let class = windows::core::PCWSTR(class as *const u16);
                RegisterClassW(&WNDCLASSW {
                    style: CS_HREDRAW | CS_VREDRAW,
                    lpfnWndProc: Some(paint),
                    hInstance: instance,
                    lpszClassName: class,
                    ..Default::default()
                });
                let hwnd = CreateWindowExW(
                    WS_EX_NOACTIVATE
                        | if topmost {
                            WS_EX_TOPMOST
                        } else {
                            WINDOW_EX_STYLE(0)
                        },
                    class,
                    class,
                    WS_POPUP,
                    x,
                    y,
                    WIDTH as i32,
                    HEIGHT as i32,
                    None,
                    None,
                    Some(instance),
                    None,
                )
                .unwrap();
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                send.send(hwnd.0 as usize).unwrap();
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    DispatchMessageW(&msg);
                }
            }
        });
        Self {
            handle: ready.recv_timeout(TIMEOUT).unwrap(),
            thread: Some(thread),
        }
    }

    fn hwnd(&self) -> HWND {
        HWND(self.handle as *mut _)
    }

    pub(super) fn flash(&self, visible: bool) {
        let painted =
            unsafe { SendMessageW(self.hwnd(), FLASH, Some(WPARAM(visible.into())), None) };
        assert_eq!(painted.0, 1);
    }

    pub(super) fn minimize_from_another_process(&self) {
        let helper = Process::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "window::live_minimize_helper"])
            .env("MDCAP_TEST_MINIMIZE_HWND", self.handle.to_string())
            .output()
            .unwrap();
        assert!(
            helper.status.success(),
            "{}",
            String::from_utf8_lossy(&helper.stdout)
        );
        let deadline = Instant::now() + TIMEOUT;
        while !unsafe { IsIconic(self.hwnd()) }.as_bool() {
            assert!(
                Instant::now() < deadline,
                "cross-process minimize did not take effect"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub(super) fn restore(&self) {
        self.show(SW_RESTORE);
        assert!(!unsafe { IsIconic(self.hwnd()) }.as_bool());
    }

    fn show(&self, command: SHOW_WINDOW_CMD) {
        let changed =
            unsafe { SendMessageW(self.hwnd(), SHOW, Some(WPARAM(command.0 as usize)), None) };
        assert_eq!(changed.0, 1);
    }

    fn target(&self) -> Target {
        let pid = std::process::id();
        Target::Window {
            handle: self.handle as u64,
            process: ProcessIdentity {
                pid,
                created_at: mdcap_capture::window_process_created(self.handle, pid).unwrap(),
            },
        }
    }

    pub(super) fn arm(&self, recorder: &mut Recorder) -> Selection {
        let mut selection = recorder.arm(display_id(), None);
        selection.generation += 1;
        let status = recorder.request(Command::Retarget {
            selection,
            target: self.target(),
        });
        if status.phase != Phase::Armed {
            recorder.until(|s| s.selection == Some(selection) && s.phase == Phase::Armed);
        }
        selection
    }

    fn resize(&self, width: i32, height: i32) {
        // SAFETY: The owner thread is pumping and the window lives until Drop.
        let result = unsafe {
            SendMessageW(
                self.hwnd(),
                RESIZE,
                Some(WPARAM(width as usize)),
                Some(LPARAM(height as isize)),
            )
        };
        assert_eq!(result.0, 1);
    }
}

#[test]
#[ignore = "child of the cross-process minimize test"]
fn live_minimize_helper() {
    let hwnd = std::env::var("MDCAP_TEST_MINIMIZE_HWND")
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert!(unsafe { ShowWindowAsync(HWND(hwnd as *mut _), SW_MINIMIZE) }.as_bool());
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        let _ = unsafe { PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        self.thread.take().unwrap().join().unwrap();
    }
}

unsafe extern "system" fn paint(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == SHOW {
        let _ = unsafe { ShowWindow(hwnd, SHOW_WINDOW_CMD(w.0 as i32)) };
        return LRESULT(1);
    }
    // SAFETY: Runs on the test window thread, and pairs GDI paint and brush calls.
    unsafe {
        match msg {
            FLASH => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, w.0 as isize);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(isize::from(UpdateWindow(hwnd).as_bool()))
            }
            RESIZE => LRESULT(isize::from(
                SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    w.0 as i32,
                    l.0 as i32,
                    SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER,
                )
                .is_ok()
                    && InvalidateRect(Some(hwnd), None, false).as_bool()
                    && UpdateWindow(hwnd).as_bool(),
            )),
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut paint);
                let mut bounds = RECT::default();
                let _ = GetClientRect(hwnd, &mut bounds);
                let colours = if GetWindowLongPtrW(hwnd, GWLP_USERDATA) == 0 {
                    [0x0000ff, 0x00ff00, 0xff0000]
                } else {
                    [0xffffff; 3]
                };
                for (i, rgb) in colours.into_iter().enumerate() {
                    let rect = RECT {
                        left: bounds.right * i as i32 / 3,
                        right: bounds.right * (i as i32 + 1) / 3,
                        ..bounds
                    };
                    let brush = CreateSolidBrush(COLORREF(rgb));
                    FillRect(dc, &rect, brush);
                    let _ = DeleteObject(brush.into());
                }
                let _ = EndPaint(hwnd, &paint);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}

#[test]
#[ignore = "requires a Windows desktop and a hardware H.264 MFT"]
fn live_window_accept_resize_and_close_keeps_the_clip() {
    let window = TestWindow::spawn();
    let mut recorder = Recorder::spawn();
    let selection = window.arm(&mut recorder);
    recorder.accept_with(
        selection,
        Options {
            frame_rate: FrameRate::Display,
            countdown: false,
            cursor: false,
            ..Options::default()
        },
    );
    let initial = recorder.until(|s| s.durable.fragments >= 2);
    window.resize(800, 300);
    // Let DWM resize the redirection surface, then paint into the new surface.
    thread::sleep(Duration::from_millis(80));
    window.flash(false);
    let grown = recorder.until(|s| s.durable.end_100ns >= initial.elapsed_100ns + 15_000_000);
    window.resize(200, 100);
    thread::sleep(Duration::from_millis(80));
    window.flash(false);
    let shrunk = recorder.until(|s| s.durable.end_100ns >= grown.elapsed_100ns + 15_000_000);
    drop(window);

    let done = recorder.until(|s| s.phase == Phase::Finished);
    assert_eq!(done.reason, Some(Reason::TargetClosed));
    assert_eq!(done.capture_id, initial.capture_id);
    assert!(done.durable.end_100ns >= shrunk.durable.end_100ns);
    assert!(find_file(&recorder.root, PART_FILE).is_none());
    let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
    let index = read_index(&mut File::open(&clip).unwrap()).unwrap();
    let track = index.video().unwrap();
    assert_eq!((track.width, track.height), (WIDTH as u32, HEIGHT as u32));
    assert_eq!(done.durable.end_100ns, track.end_100ns() as u64);
    assert!(
        recorder
            .records()
            .iter()
            .any(|r| matches!(r, Record::Finished { id, .. } if Some(*id) == done.capture_id))
    );
    if Path::new(media_tool("ffprobe.exe").get_program()).is_file() {
        check_packets(&clip, track);
    } else {
        println!("ffprobe unavailable; verified the clip with the MP4 index reader");
    }
    if Path::new(media_tool("ffmpeg.exe").get_program()).is_file() {
        let grown_frame = frame_at(&clip, initial.elapsed_100ns + 9_000_000);
        let shrunk_frame = frame_at(&clip, grown.elapsed_100ns + 9_000_000);
        // The left and right source edges survive downscaling, and the bars are black.
        assert_pixel(&grown_frame, 10, 150, [255, 0, 0]);
        assert_pixel(&grown_frame, 390, 150, [0, 0, 255]);
        assert_pixel(&grown_frame, 200, 10, [0, 0, 0]);
        assert_pixel(&grown_frame, 200, 290, [0, 0, 0]);
        // Shrink keeps the native pixels within a centered 200x100 rectangle.
        assert_pixel(&shrunk_frame, 110, 150, [255, 0, 0]);
        assert_pixel(&shrunk_frame, 290, 150, [0, 0, 255]);
        assert_pixel(&shrunk_frame, 90, 150, [0, 0, 0]);
        assert_pixel(&shrunk_frame, 310, 150, [0, 0, 0]);
    } else {
        println!("ffmpeg unavailable; decoded resize pixels were not checked");
    }
    println!(
        "closed window: {}x{}, {:.3} s, {} frames, {} durable fragments",
        track.width,
        track.height,
        track.end_100ns() as f64 / 10_000_000.0,
        track.samples.len(),
        done.durable.fragments,
    );
    recorder.disconnect_and_wait();
}

fn frame_at(clip: &Path, time_100ns: u64) -> Vec<u8> {
    let time = format!("{:.6}", time_100ns as f64 / 10_000_000.0);
    let output = media_tool("ffmpeg.exe")
        .args(["-v", "error", "-ss", &time, "-i"])
        .arg(clip)
        .args(["-frames:v", "1", "-pix_fmt", "rgb24", "-f", "rawvideo", "-"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.len(), WIDTH * HEIGHT * 3, "frame at {time} s");
    output.stdout
}

fn assert_pixel(frame: &[u8], x: usize, y: usize, expected: [u8; 3]) {
    let offset = (WIDTH * y + x) * 3;
    let actual = &frame[offset..offset + 3];
    assert!(
        actual.iter().zip(expected).all(|(a, b)| a.abs_diff(b) < 45),
        "pixel ({x}, {y}) is {actual:?}, expected {expected:?}"
    );
}

#[test]
#[ignore = "requires a Windows desktop and a hardware H.264 MFT"]
fn live_resize_before_accept_uses_the_same_canvas_in_media_and_journal() {
    let window = TestWindow::spawn();
    let mut recorder = Recorder::spawn();
    let selection = window.arm(&mut recorder);
    window.resize(620, 270);
    recorder.accept(selection);
    recorder.until(|status| status.durable.fragments >= 2);
    drop(window);
    let done = recorder.until(|status| status.phase == Phase::Finished);
    let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
    let movie = read_index(&mut File::open(clip).unwrap()).unwrap();
    let video = movie.video().unwrap();
    assert_eq!((video.width, video.height), (620, 270));
    assert!(recorder.records().iter().any(|record| matches!(
        record, Record::Created { id, width: 620, height: 270, .. } if Some(*id) == done.capture_id
    )));
    recorder.disconnect_and_wait();
}

#[test]
#[ignore = "requires a Windows desktop"]
fn live_window_closed_before_accept_discards_empty() {
    let window = TestWindow::spawn();
    let mut recorder = Recorder::spawn();
    let selection = window.arm(&mut recorder);
    drop(window);
    recorder.accept(selection);
    let done = recorder.until(|s| s.phase == Phase::Discarded);
    assert_eq!(done.reason, Some(Reason::TargetClosed));
    assert!(find_file(&recorder.root, CLIP_FILE).is_none());
    assert!(find_file(&recorder.root, PART_FILE).is_none());
    assert!(unfinished_recordings(&recorder.root).unwrap().is_empty());
    recorder.disconnect_and_wait();
}

#[test]
#[ignore = "requires a Windows desktop and a hardware H.264 MFT"]
fn live_window_hidden_before_accept_waits_for_resume() {
    check_window_unavailable_before_accept(SW_HIDE, SW_SHOWNOACTIVATE);
}

#[test]
#[ignore = "requires a Windows desktop and a hardware H.264 MFT"]
fn live_window_minimized_before_accept_waits_for_resume() {
    check_window_unavailable_before_accept(SW_MINIMIZE, SW_RESTORE);
}

fn check_window_unavailable_before_accept(unavailable: SHOW_WINDOW_CMD, restore: SHOW_WINDOW_CMD) {
    const AUDIO_PREPARED: &str = "AAC ready, first loopback open";
    let window = TestWindow::spawn();
    let mut recorder = Recorder::spawn_logged();
    let selection = window.arm(&mut recorder);
    window.show(unavailable);
    recorder.accept_with(
        selection,
        Options {
            sound: mdcap_model::recording::Sound::System,
            countdown: false,
            ..Options::default()
        },
    );
    let paused = recorder.until(|s| s.phase == Phase::Paused);
    assert_eq!(paused.reason, Some(Reason::TargetMinimized));
    assert_eq!(paused.elapsed_100ns, 0);
    assert!(find_file(&recorder.root, PART_FILE).is_none());
    assert!(!recorder.log().contains(AUDIO_PREPARED));
    desire(&mut recorder, selection, DesiredState::Running);
    recorder.until(|s| s.phase == Phase::Paused && s.sequence > paused.sequence);
    window.show(restore);
    thread::sleep(Duration::from_secs(1));
    assert_eq!(recorder.request(Command::Snapshot).phase, Phase::Paused);
    assert!(find_file(&recorder.root, PART_FILE).is_none());
    let log = recorder.log();
    assert!(!log.contains(AUDIO_PREPARED), "{log}");
    desire(&mut recorder, selection, DesiredState::Running);
    let running = recorder
        .until(|s| s.phase == Phase::Running && s.durable.fragments > 0 && s.sound_level.is_some());
    let log = recorder.log();
    assert!(log.contains(AUDIO_PREPARED), "{log}");
    assert_eq!(running.reason, None);
    window.show(SW_HIDE);
    let paused = recorder
        .until(|s| s.phase == Phase::Paused && s.durable.end_100ns > running.durable.end_100ns);
    assert_eq!(paused.reason, Some(Reason::TargetMinimized));
    drop(window);
    let done = recorder.until(|s| s.phase == Phase::Finished);
    assert_eq!(done.reason, Some(Reason::TargetClosed));
    assert!(done.durable.end_100ns >= paused.durable.end_100ns);
    let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
    let movie = read_index(&mut File::open(clip).unwrap()).unwrap();
    assert_eq!(
        movie.video().unwrap().end_100ns() as u64,
        done.durable.end_100ns
    );
    let sound = movie
        .tracks
        .iter()
        .find(|track| track.kind == mdcap_mux::movie::Kind::Audio)
        .unwrap();
    assert_eq!(sound.end_100ns() as u64, done.durable.end_100ns);
    recorder.disconnect_and_wait();
}

#[test]
#[ignore = "requires a Windows desktop"]
fn live_window_closed_before_retarget_reports_closed() {
    let window = TestWindow::spawn();
    let target = window.target();
    let mut recorder = Recorder::spawn();
    let mut selection = recorder.arm(display_id(), None);
    selection.generation += 1;
    drop(window);
    recorder.request(Command::Retarget { selection, target });
    let failed = recorder.until(|s| s.phase == Phase::Failed);
    assert_eq!(failed.reason, Some(Reason::TargetClosed));
    assert_eq!(failed.capture_id, None);
    recorder.disconnect_and_wait();
}

#[test]
#[ignore = "requires a Windows desktop and a hardware H.264 MFT"]
fn live_window_dwm_cloak_auto_pauses_and_waits_for_resume() {
    let window = TestWindow::spawn();
    let mut recorder = Recorder::spawn();
    let selection = window.arm(&mut recorder);
    recorder.accept(selection);
    let before = recorder.until(|s| s.phase == Phase::Running && s.durable.fragments > 0);
    let cloak = |value: u32| {
        // SAFETY: DWM reads one BOOL and the test owns this live window.
        unsafe {
            DwmSetWindowAttribute(window.hwnd(), DWMWA_CLOAK, (&value as *const u32).cast(), 4)
        }
        .unwrap();
    };
    cloak(1);
    let paused = recorder
        .until(|s| s.phase == Phase::Paused && s.durable.end_100ns > before.durable.end_100ns);
    assert_eq!(paused.reason, Some(Reason::TargetMinimized));
    cloak(0);
    thread::sleep(Duration::from_secs(1));
    assert_eq!(recorder.request(Command::Snapshot).phase, Phase::Paused);
    desire(&mut recorder, selection, DesiredState::Running);
    recorder.until(|s| s.phase == Phase::Running && s.durable.end_100ns > paused.durable.end_100ns);
    desire(&mut recorder, selection, DesiredState::Stopped);
    recorder.until(|s| s.phase == Phase::Finished);
    recorder.disconnect_and_wait();
}

#[test]
#[ignore = "requires Windows Graphics Capture and a Windows desktop"]
fn live_window_destroyed_while_deferred_discards_empty() {
    let window = TestWindow::spawn();
    let mut recorder = Recorder::spawn();
    let selection = window.arm(&mut recorder);
    window.show(SW_HIDE);
    recorder.accept(selection);
    let paused = recorder.until(|s| s.phase == Phase::Paused);
    assert_eq!(paused.reason, Some(Reason::TargetMinimized));
    assert!(find_file(&recorder.root, PART_FILE).is_none());
    drop(window);
    let terminal = recorder.until(|s| s.phase == Phase::Discarded);
    assert_eq!(terminal.reason, Some(Reason::TargetClosed));
    assert_eq!(terminal.durable.end_100ns, 0);
    recorder.disconnect_and_wait();
}
