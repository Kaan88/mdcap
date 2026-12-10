//! Recording window shell. Indexing happens off the window thread; no media is decoded here.
use mdcap_model::{ids::CaptureId, journal::CaptureKind};
use mdcap_mux::movie::Movie;
use mdshared_app::backdrop::Backdrop;
use mdshared_ui::{
    chrome::{self, WinButton},
    gfx::{Face, Painter, Rect},
    host::{self, App, Button, Config, Cx, Event},
    keys::KeyName,
    platform,
    theme::{DARK, LIGHT, Palette},
    window,
};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
};

// Retained for R22/R25, which borrow the index and read samples from this path.
#[allow(dead_code)]
struct Clip {
    path: PathBuf,
    movie: Movie,
    fragmented: Option<FragmentInfo>,
    title: String,
}
#[allow(dead_code)]
struct FragmentInfo {
    problem: Option<&'static str>,
    lost_bytes: u64,
}
#[allow(dead_code)] // R22 supplies the decoder failure after attempting playback.
enum State {
    Loading,
    Ready(Clip),
    Unfinished,
    Screenshot,
    Error(String),
    DecoderMissing(String),
}
enum Msg {
    Loaded(State),
}
struct Shell {
    id: CaptureId,
    root: io::Result<PathBuf>,
    state: State,
    pal: Palette,
    hover: Option<WinButton>,
    pressed: Option<WinButton>,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

/// Checks cancellation before every bounded read and seek. An in-flight OS call cannot
/// be interrupted, but the next operation stops the walk.
struct CancelReader<R> {
    inner: R,
    cancel: Arc<AtomicBool>,
}
impl<R> CancelReader<R> {
    fn check(&self) -> io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            Err(io::Error::other("Indexing cancelled"))
        } else {
            Ok(())
        }
    }
}
impl<R: Read> Read for CancelReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.check()?;
        let len = buf.len().min(64 * 1024);
        self.inner.read(&mut buf[..len])
    }
}
impl<R: Seek> Seek for CancelReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.check()?;
        self.inner.seek(pos)
    }
}
fn read_movie<R: Read + Seek>(file: &mut R) -> io::Result<(Movie, Option<FragmentInfo>)> {
    match mdcap_mux::reader::read_index(file) {
        Ok(movie) => Ok((movie, None)),
        Err(original) if original.kind() == io::ErrorKind::InvalidData => {
            match mdcap_mux::reader_frag::read_fragmented_index(file) {
                Ok(f) => {
                    let info = FragmentInfo {
                        problem: f.problem,
                        lost_bytes: f.lost_bytes(),
                    };
                    Ok((f.movie, Some(info)))
                }
                Err(_) => Err(original),
            }
        }
        Err(e) => Err(e),
    }
}
fn load(root: &Path, id: CaptureId, cancel: Arc<AtomicBool>) -> State {
    let result = (|| -> io::Result<State> {
        let Some(capture) = mdcap_library::capture_by_id(root, id)? else {
            return Ok(State::Error("Recording not found in the library.".into()));
        };
        if capture.kind == CaptureKind::Screenshot {
            return Ok(State::Screenshot);
        }
        if capture.kind != CaptureKind::Recording {
            return Ok(State::Error("This capture is not a recording.".into()));
        }
        let path = mdcap_library::recording_clip(root, id)?;
        let Some(path) = path else {
            return Ok(if capture.finished.is_none() {
                State::Unfinished
            } else {
                State::Error("Recording clip is missing.".into())
            });
        };
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound && capture.finished.is_none() => {
                return Ok(State::Unfinished);
            }
            Err(e) => return Err(e),
        };
        let mut file = CancelReader {
            inner: file,
            cancel,
        };
        let (movie, fragmented) = read_movie(&mut file)?;
        let relative = path.strip_prefix(root).unwrap_or(&path);
        let parts: Vec<_> = relative
            .components()
            .filter_map(|p| p.as_os_str().to_str())
            .collect();
        let date = if parts.len() >= 4 && parts[3].len() >= 6 {
            format!(
                "{}-{}-{} {}:{}:{}",
                parts[0],
                parts[1],
                parts[2],
                &parts[3][..2],
                &parts[3][2..4],
                &parts[3][4..6]
            )
        } else {
            id.to_string()
        };
        let name = if capture.title.is_empty() {
            &capture.app
        } else {
            &capture.title
        };
        let title = if name.is_empty() {
            format!("Recording - {date}")
        } else {
            format!("{name} - {date}")
        };
        Ok(State::Ready(Clip {
            path,
            movie,
            fragmented,
            title,
        }))
    })();
    result.unwrap_or_else(|e| State::Error(format!("Cannot read this recording: {e}")))
}
fn guarded_load(f: impl FnOnce() -> State) -> State {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| {
        State::Error("The recording could not be opened because the indexing worker failed.".into())
    })
}
fn close(cx: &mut Cx<'_, Msg>) {
    cx.hide_window();
    cx.exit();
}
fn caption(w: f32, b: WinButton) -> Rect {
    chrome::win_button_rect(
        w,
        match b {
            WinButton::Close => 0,
            WinButton::Max => 1,
            WinButton::Min => 2,
        },
    )
}
impl App for Shell {
    type Message = Msg;
    fn start(&mut self, cx: &mut Cx<'_, Msg>) {
        cx.set_backdrop(Backdrop::Mica, &self.pal);
        let proxy = cx.proxy();
        let id = self.id;
        let root = self
            .root
            .as_ref()
            .map(Clone::clone)
            .map_err(|e| e.to_string());
        let cancel = Arc::clone(&self.cancel);
        self.worker = Some(std::thread::spawn(move || {
            let state = guarded_load(|| match root {
                Ok(root) => load(&root, id, cancel),
                Err(e) => State::Error(format!("Cannot open the library: {e}")),
            });
            proxy.send(Msg::Loaded(state));
        }));
    }
    fn message(&mut self, cx: &mut Cx<'_, Msg>, msg: Msg) {
        let Msg::Loaded(state) = msg;
        if matches!(state, State::Screenshot) {
            eprintln!("screenshot editor not built yet");
            close(cx);
            return;
        }
        if let State::Ready(clip) = &state {
            cx.set_title(&format!("{} - mdcap", clip.title));
        }
        self.state = state;
        cx.request_redraw_all();
    }
    fn event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        let w = cx.size().0;
        match event {
            Event::Theme { dark } => {
                self.pal = if dark { DARK } else { LIGHT };
                cx.set_dark(dark);
                cx.set_backdrop(Backdrop::Mica, &self.pal);
                cx.request_redraw_all();
            }
            Event::PointerMove { x, y } => {
                let next = [WinButton::Min, WinButton::Max, WinButton::Close]
                    .into_iter()
                    .find(|b| caption(w, *b).contains(x, y));
                if self.hover != next {
                    self.hover = next;
                    cx.request_redraw_all();
                }
            }
            Event::PointerLeave => {
                self.hover = None;
                cx.request_redraw_all();
            }
            Event::Press {
                x,
                y,
                button: Button::Left,
                clicks,
            } => {
                if let Some(b) = [WinButton::Min, WinButton::Max, WinButton::Close]
                    .into_iter()
                    .find(|b| caption(w, *b).contains(x, y))
                {
                    self.pressed = Some(b);
                    cx.request_redraw_all();
                } else if y < chrome::TITLE_H {
                    if clicks == 2 {
                        cx.title_double_click();
                    } else {
                        cx.drag_window();
                    }
                }
            }
            Event::Release {
                x,
                y,
                button: Button::Left,
                ..
            } => {
                if let Some(b) = self.pressed.take() {
                    if caption(w, b).contains(x, y) {
                        match b {
                            WinButton::Close => close(cx),
                            WinButton::Max => cx.toggle_maximize(),
                            WinButton::Min => cx.minimize(),
                        }
                    }
                    cx.request_redraw_all();
                }
            }
            Event::CloseRequested => close(cx),
            Event::Key(k)
                if k.name == Some(KeyName::Escape)
                    || (k.name == Some(KeyName::Char('w'))
                        && k.mods.ctrl
                        && !k.mods.shift
                        && !k.mods.alt) =>
            {
                close(cx)
            }
            Event::PressLost {
                button: Button::Left,
            } => {
                self.pressed = None;
                cx.request_redraw_all();
            }
            _ => {}
        }
    }
    fn draw(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, _: Rect) {
        let (w, h) = cx.size();
        let pal = self.pal;
        p.fill(Rect::new(0., 0., w, h), pal.pane);
        let title = Rect::new(0., 0., w, chrome::TITLE_H);
        p.fill(title, pal.title);
        cx.frost(p, title);
        p.text(
            Face::Semibold,
            13.,
            16.,
            title.cy(),
            "mdcap",
            pal.text,
            150.,
        );
        for b in [WinButton::Min, WinButton::Max, WinButton::Close] {
            chrome::draw_win_button(
                p,
                &pal,
                b,
                caption(w, b),
                cx.maximized(),
                self.hover == Some(b),
                self.pressed == Some(b),
            );
        }
        let mut max = caption(w, WinButton::Max);
        if !cx.maximized() {
            max.y += window::EDGE;
            max.h -= window::EDGE;
        }
        cx.set_maximize_button(Some(max));
        let row = Rect::new(0., chrome::TITLE_H, w, 44.);
        p.fill(row, pal.bar);
        p.text(
            Face::Semibold,
            13.,
            20.,
            row.cy(),
            "Recording",
            pal.text,
            120.,
        );
        p.text(
            Face::Ui,
            12.,
            125.,
            row.cy(),
            match &self.state {
                State::Ready(clip) => &clip.title,
                _ => "Recording",
            },
            pal.muted,
            w - 140.,
        );
        let preview = Rect::new(
            24.,
            row.bottom() + 24.,
            (w - 48.).max(0.),
            (h - row.bottom() - 110.).max(0.),
        );
        draw_preview(p, &pal, preview, &self.state);
        p.text(
            Face::Ui,
            12.,
            24.,
            h - 30.,
            "The original recording is kept in the library",
            pal.muted,
            (w - 48.).max(0.),
        );
    }
}
fn draw_preview(p: &mut Painter, pal: &Palette, preview: Rect, state: &State) {
    p.fill(preview, pal.page);
    let (message, detail) = match state {
        State::Loading => ("Opening recording".to_string(), String::new()),
        State::Unfinished => (
            "Recording unavailable".to_string(),
            "This recording is still being recorded or waiting for recovery.".to_string(),
        ),
        State::Screenshot => ("Screenshot editor not built yet".to_string(), String::new()),
        State::Error(e) => ("Recording unavailable".to_string(), e.clone()),
        State::DecoderMissing(e) => ("Playback unavailable".to_string(), e.clone()),
        State::Ready(clip) => {
            let v = clip.movie.video().expect("validated video");
            (
                "Preview is not available yet".to_string(),
                format!(
                    "{} × {}  ·  {:.2} s",
                    v.width,
                    v.height,
                    v.presentation_end_100ns() as f64 / 10_000_000.
                ),
            )
        }
    };
    p.text_center(
        Face::Semibold,
        16.,
        Rect::new(preview.x, preview.cy() - 24., preview.w, 24.),
        &message,
        pal.text,
    );
    p.text_center(
        Face::Ui,
        13.,
        Rect::new(
            preview.x + 12.,
            preview.cy() + 4.,
            (preview.w - 24.).max(0.),
            30.,
        ),
        &detail,
        pal.muted,
    );
}
impl Drop for Shell {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
fn is_screenshot(root: &Path, id: CaptureId) -> bool {
    matches!(mdcap_library::capture_by_id(root, id), Ok(Some(c)) if c.kind == CaptureKind::Screenshot)
}
pub fn run(args: Vec<OsString>) -> i32 {
    let (flag, id, root) = match args.as_slice() {
        [flag, id] => (flag, id, mdcap_library::default_root()),
        [flag, id, library, path] if library == "--library" => (flag, id, Ok(PathBuf::from(path))),
        _ => return mdcap_proto::exit::BAD_ARGUMENTS,
    };
    let Some(id) = id.to_str().and_then(CaptureId::parse) else {
        return mdcap_proto::exit::BAD_ARGUMENTS;
    };
    if flag != "--open" {
        return mdcap_proto::exit::BAD_ARGUMENTS;
    }
    if root.as_ref().is_ok_and(|root| is_screenshot(root, id)) {
        eprintln!("screenshot editor not built yet");
        return mdcap_proto::exit::OK;
    }
    let dark = platform::system_is_dark();
    let shell = Shell {
        id,
        root,
        state: State::Loading,
        cancel: Arc::new(AtomicBool::new(false)),
        pal: if dark { DARK } else { LIGHT },
        hover: None,
        pressed: None,
        worker: None,
    };
    match host::run(
        Config::new("mdcap")
            .size(1000., 700.)
            .min_size(480., 320.)
            .dark(dark)
            .background_from_env(),
        shell,
    ) {
        Ok(()) => mdcap_proto::exit::OK,
        Err(e) => {
            eprintln!("Window: {e}");
            mdcap_proto::exit::FAILED
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::journal::{self, CaptureKind, Record};
    use std::fs;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "mdcap-ui-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn add(&self, id: CaptureId, bytes: &[u8]) {
            self.add_kind(id, bytes, CaptureKind::Recording);
        }
        fn add_kind(&self, id: CaptureId, bytes: &[u8], kind: CaptureKind) {
            let dir = self.0.join("2026/12/10").join(format!("120000-{id}"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("clip.mp4"), bytes).unwrap();
            let record = Record::Created {
                id,
                time_ms: id.time_ms(),
                kind,
                width: 1280,
                height: 720,
                app: String::new(),
                title: String::new(),
                taken: String::new(),
                extra: vec![],
            };
            use std::io::Write;
            let mut journal = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.0.join("journal.txt"))
                .unwrap();
            writeln!(journal, "{}", journal::encode(&record)).unwrap();
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn opens_two_ids_and_fragmented_clip() {
        let f = Fixture::new();
        let a = CaptureId::new(1, 0);
        let b = CaptureId::new(2, 0);
        f.add(
            a,
            include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4"),
        );
        f.add(
            b,
            include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-56930bc.fragmented.mp4"),
        );
        for id in [a, b, a] {
            assert!(matches!(
                load(&f.0, id, Arc::new(AtomicBool::new(false))),
                State::Ready(_)
            ));
        }
    }
    #[test]
    fn missing_and_unreadable_are_errors() {
        let f = Fixture::new();
        let id = CaptureId::new(3, 0);
        assert!(matches!(
            load(&f.0, id, Arc::new(AtomicBool::new(false))),
            State::Error(_)
        ));
        f.add(id, b"broken");
        assert!(matches!(
            load(&f.0, id, Arc::new(AtomicBool::new(false))),
            State::Error(_)
        ));
    }
    #[test]
    fn closing_joins_the_index_worker() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let finished = Arc::new(AtomicBool::new(false));
        let done = finished.clone();
        let worker = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            done.store(true, Ordering::SeqCst);
        });
        let shell = Shell {
            id: CaptureId::new(0, 0),
            root: Ok(PathBuf::new()),
            cancel: Arc::new(AtomicBool::new(false)),
            state: State::Loading,
            pal: LIGHT,
            hover: None,
            pressed: None,
            worker: Some(worker),
        };
        drop(shell);
        assert!(finished.load(Ordering::SeqCst));
    }
    #[test]
    fn errors_render_in_both_palettes() {
        use mdshared_text::bitmap::Bitmap;
        use mdshared_ui::gfx::Gfx;
        for pal in [LIGHT, DARK] {
            for state in [
                State::Error("Recording not found".into()),
                State::Error("Unreadable clip".into()),
                State::DecoderMissing("Decoder unavailable".into()),
            ] {
                let mut bitmap = Bitmap::new(640, 400);
                let mut gfx = Gfx::new();
                let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.0);
                draw_preview(&mut painter, &pal, Rect::new(0., 0., 640., 400.), &state);
                let bgra = [pal.page[2], pal.page[1], pal.page[0], 255];
                assert!(
                    bitmap
                        .pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|pixel| *pixel != bgra)
                );
            }
        }
    }
    #[test]
    fn opens_clip_published_by_crash_recovery() {
        use mdcap_library::{FreeSpace, RecordingStart, SCRATCH_MARGIN};
        use mdcap_model::{geom::Rect as Region, names::Fields};
        struct Low;
        impl FreeSpace for Low {
            fn free_bytes(&self, _: &std::path::Path) -> std::io::Result<u64> {
                Ok(SCRATCH_MARGIN)
            }
        }
        let f = Fixture::new();
        let start = RecordingStart {
            time_ms: 10,
            fields: Fields {
                year: 2026,
                month: 12,
                day: 10,
                ..Fields::default()
            },
            region: Region::new(0, 0, 1280, 720),
            source: "wgc",
            extra_meta: "codec=h264\n",
        };
        let lease = mdcap_library::start_recording(&f.0, &start).unwrap();
        let id = lease.id;
        fs::write(
            lease.part_path(),
            include_bytes!(
                "../../mdcap-mux/tests/fixtures/no-pause-phase-521-56930bc.fragmented.mp4"
            ),
        )
        .unwrap();
        lease.release();
        let result = mdcap_library::recover_recordings(
            &f.0,
            &Low,
            std::time::Instant::now() + std::time::Duration::from_secs(20),
        )
        .unwrap();
        assert_eq!(result.recovered.len(), 1, "{:?}", result.unrecoverable);
        let path = mdcap_library::recording_clip(&f.0, id).unwrap().unwrap();
        let mut file = File::open(path).unwrap();
        assert!(mdcap_mux::reader::read_index(&mut file).is_err());
        assert!(mdcap_mux::reader_frag::read_fragmented_index(&mut file).is_ok());
        match load(&f.0, id, Arc::new(AtomicBool::new(false))) {
            State::Ready(clip) => {
                let info = clip.fragmented.expect("fragmented metadata");
                assert_eq!(info.lost_bytes, 0);
                assert_eq!(info.problem, None);
            }
            _ => panic!("recovered clip did not open"),
        }
    }
    #[test]
    fn screenshot_unfinished_and_deleted_are_distinct() {
        use std::io::Write;
        let f = Fixture::new();
        let shot = CaptureId::new(40, 0);
        f.add_kind(shot, b"", CaptureKind::Screenshot);
        assert!(is_screenshot(&f.0, shot));
        assert!(mdcap_library::recording_clip(&f.0, shot).unwrap().is_none());
        assert!(matches!(
            load(&f.0, shot, Arc::new(AtomicBool::new(false))),
            State::Screenshot
        ));
        let recording = CaptureId::new(41, 0);
        f.add(recording, b"");
        fs::remove_file(
            f.0.join("2026/12/10")
                .join(format!("120000-{recording}"))
                .join("clip.mp4"),
        )
        .unwrap();
        assert!(matches!(
            load(&f.0, recording, Arc::new(AtomicBool::new(false))),
            State::Unfinished
        ));
        let mut journal = fs::OpenOptions::new()
            .append(true)
            .open(f.0.join("journal.txt"))
            .unwrap();
        writeln!(
            journal,
            "{}",
            journal::encode(&Record::Deleted {
                id: recording,
                extra: vec![]
            })
        )
        .unwrap();
        assert!(matches!(
            load(&f.0, recording, Arc::new(AtomicBool::new(false))),
            State::Error(_)
        ));
        assert!(
            mdcap_library::recording_clip(&f.0, recording)
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn cancellation_stops_reads_and_seeks_and_drop_signals_worker() {
        let cancel = Arc::new(AtomicBool::new(false));
        let mut reader = CancelReader {
            inner: std::io::Cursor::new(vec![1; 100]),
            cancel: cancel.clone(),
        };
        assert_eq!(reader.read(&mut [0; 1]).unwrap(), 1);
        cancel.store(true, Ordering::Relaxed);
        assert!(reader.read(&mut [0; 1]).is_err());
        assert!(reader.seek(SeekFrom::Start(0)).is_err());
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let worker = std::thread::spawn(move || {
            let mut reader = CancelReader {
                inner: std::io::Cursor::new(vec![0; 64]),
                cancel: worker_cancel,
            };
            while reader.seek(SeekFrom::Start(0)).is_ok() {
                std::thread::yield_now();
            }
        });
        let shell = Shell {
            id: CaptureId::new(0, 0),
            root: Ok(PathBuf::new()),
            state: State::Loading,
            pal: LIGHT,
            hover: None,
            pressed: None,
            cancel: cancel.clone(),
            worker: Some(worker),
        };
        drop(shell);
        assert!(cancel.load(Ordering::Relaxed));
    }
    #[test]
    fn worker_panic_becomes_error() {
        assert!(matches!(
            guarded_load(|| panic!("test panic")),
            State::Error(_)
        ));
    }
    #[test]
    fn non_format_io_error_is_not_retried_as_fragmented() {
        struct Fail {
            seeks: usize,
        }
        impl Seek for Fail {
            fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
                self.seeks += 1;
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "original"))
            }
        }
        impl Read for Fail {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                unreachable!()
            }
        }
        let mut file = Fail { seeks: 0 };
        let error = match read_movie(&mut file) {
            Err(e) => e,
            Ok(_) => panic!("expected failure"),
        };
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(error.to_string(), "original");
        assert_eq!(file.seeks, 1);
    }
    #[test]
    fn malformed_format_preserves_the_ordinary_reader_error() {
        let data = b"not an mp4";
        let original = mdcap_mux::reader::read_index(&mut std::io::Cursor::new(data)).unwrap_err();
        let error = match read_movie(&mut std::io::Cursor::new(data)) {
            Err(e) => e,
            Ok(_) => panic!("expected error"),
        };
        assert_eq!(error.kind(), original.kind());
        assert_eq!(error.to_string(), original.to_string());
    }
    #[test]
    fn fragmented_tail_diagnostics_are_retained() {
        let mut data =
            include_bytes!("../../mdcap-mux/tests/fixtures/no-pause-56930bc.fragmented.mp4")
                .to_vec();
        data.extend_from_slice(b"torn");
        let (_, info) = read_movie(&mut std::io::Cursor::new(data)).unwrap();
        let info = info.unwrap();
        assert!(info.lost_bytes > 0);
    }
    #[test]
    fn failed_fragment_retry_keeps_the_original_format_error() {
        struct FailsOnRetry {
            inner: std::io::Cursor<&'static [u8]>,
            seeks: usize,
        }
        impl Seek for FailsOnRetry {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                self.seeks += 1;
                if self.seeks > 2 {
                    Err(io::Error::new(io::ErrorKind::PermissionDenied, "retry"))
                } else {
                    self.inner.seek(pos)
                }
            }
        }
        impl Read for FailsOnRetry {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.inner.read(buf)
            }
        }
        let mut file = FailsOnRetry {
            inner: std::io::Cursor::new(b"not an mp4"),
            seeks: 0,
        };
        let expected =
            mdcap_mux::reader::read_index(&mut std::io::Cursor::new(b"not an mp4")).unwrap_err();
        let actual = match read_movie(&mut file) {
            Err(e) => e,
            Ok(_) => panic!("expected failure"),
        };
        assert_eq!(actual.to_string(), expected.to_string());
        assert_eq!(actual.kind(), expected.kind());
        assert_eq!(file.seeks, 3);
    }
}
