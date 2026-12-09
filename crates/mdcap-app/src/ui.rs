//! Recording window shell. Indexing happens off the window thread; no media is decoded here.
use mdcap_model::ids::CaptureId;
use mdcap_mux::movie::Movie;
use mdshared_app::backdrop::Backdrop;
use mdshared_ui::{
    chrome::{self, WinButton},
    gfx::{Face, Painter, Rect},
    host::{self, App, Button, Config, Cx, Event},
    platform,
    theme::{DARK, LIGHT, Palette},
    window,
};
use std::{ffi::OsString, fs::File, path::PathBuf, thread::JoinHandle};

struct Clip {
    path: PathBuf,
    movie: Movie,
}
#[allow(dead_code)] // R22 supplies the decoder failure after attempting playback.
enum State {
    Loading,
    Ready(Clip),
    Error(String),
    DecoderMissing(String),
}
struct Shell {
    id: CaptureId,
    state: State,
    pal: Palette,
    hover: Option<WinButton>,
    pressed: Option<WinButton>,
    worker: Option<JoinHandle<()>>,
}

fn load(root: &std::path::Path, id: CaptureId) -> State {
    let result = (|| -> std::io::Result<Option<Clip>> {
        let Some(path) = mdcap_library::recording_clip(root, id)? else {
            return Ok(None);
        };
        let mut file = File::open(&path)?;
        let movie = match mdcap_mux::reader::read_index(&mut file) {
            Ok(movie) => movie,
            Err(_) => mdcap_mux::reader_frag::read_fragmented_index(&mut file)?.movie,
        };
        if movie.video().is_none() {
            return Err(std::io::Error::other("No video track"));
        }
        Ok(Some(Clip { path, movie }))
    })();
    match result {
        Ok(Some(clip)) => State::Ready(clip),
        Ok(None) => State::Error("Recording not found in the library.".into()),
        Err(e) => State::Error(format!("Cannot read this recording: {e}")),
    }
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
    type Message = State;
    fn start(&mut self, cx: &mut Cx<'_, State>) {
        cx.set_backdrop(Backdrop::Mica, &self.pal);
        let proxy = cx.proxy();
        let id = self.id;
        self.worker = Some(std::thread::spawn(move || {
            let state = match mdcap_library::default_root() {
                Ok(root) => load(&root, id),
                Err(e) => State::Error(format!("Cannot open the library: {e}")),
            };
            proxy.send(state);
        }));
    }
    fn message(&mut self, cx: &mut Cx<'_, State>, state: State) {
        self.state = state;
        cx.request_redraw_all();
    }
    fn event(&mut self, cx: &mut Cx<'_, State>, event: Event) {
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
                            WinButton::Close => cx.exit(),
                            WinButton::Max => cx.toggle_maximize(),
                            WinButton::Min => cx.minimize(),
                        }
                    }
                    cx.request_redraw_all();
                }
            }
            Event::CloseRequested => cx.exit(),
            _ => {}
        }
    }
    fn draw(&mut self, cx: &mut Cx<'_, State>, p: &mut Painter, _: Rect) {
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
            &self.id.to_string(),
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
        State::Error(e) => ("Recording unavailable".to_string(), e.clone()),
        State::DecoderMissing(e) => ("Playback unavailable".to_string(), e.clone()),
        State::Ready(clip) => {
            let v = clip.movie.video().expect("validated video");
            let _ = &clip.path;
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
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
pub fn run(args: Vec<OsString>) -> i32 {
    let [flag, id] = args.as_slice() else {
        return mdcap_proto::exit::BAD_ARGUMENTS;
    };
    let Some(id) = id.to_str().and_then(CaptureId::parse) else {
        return mdcap_proto::exit::BAD_ARGUMENTS;
    };
    if flag != "--open" {
        return mdcap_proto::exit::BAD_ARGUMENTS;
    }
    let dark = platform::system_is_dark();
    let shell = Shell {
        id,
        state: State::Loading,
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
            mdcap_proto::exit::BAD_ARGUMENTS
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
            let dir = self.0.join("2026/12/10").join(format!("120000-{id}"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("clip.mp4"), bytes).unwrap();
            let record = Record::Created {
                id,
                time_ms: id.time_ms(),
                kind: CaptureKind::Recording,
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
            assert!(matches!(load(&f.0, id), State::Ready(_)));
        }
    }
    #[test]
    fn missing_and_unreadable_are_errors() {
        let f = Fixture::new();
        let id = CaptureId::new(3, 0);
        assert!(matches!(load(&f.0, id), State::Error(_)));
        f.add(id, b"broken");
        assert!(matches!(load(&f.0, id), State::Error(_)));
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
                assert!(bitmap.pixels.iter().any(|&b| b != 0));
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
        assert!(matches!(load(&f.0, id), State::Ready(_)));
    }
}
