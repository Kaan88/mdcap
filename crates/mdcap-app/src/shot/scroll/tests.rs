use std::{cell::RefCell, path::Path, sync::Arc, time::Duration};

use mdcap_capture::{Clock, wait_for_composition};
use mdcap_library::{HistoryEntry, Output};
use mdcap_model::{
    join::{Joiner, Limits, Step},
    overlay::RegionDisplay,
};
use mdcap_proto::Outcome;
use mdshared_text::image::Image;

use super::{
    super::{
        Commit, Frozen, HeldStart, Options, Report, ShotPixels, Trace, Worker, hdr, page_pick,
        write_shot,
    },
    *,
};
use crate::annotation::TestDirectory;

/// A page of lines of words, no two of them alike, as XRGB rows.
fn page(width: usize, height: usize) -> Vec<u32> {
    let mut seed = 0x2545_f491_u32;
    let mut next = |below: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % below
    };
    let mut rows = vec![0x00fa_fafa; width * height];
    for line in 0..height / 22 {
        let mut x = 16;
        let end = width - 16 - next(width as u32 / 3) as usize;
        while x < end {
            let letters = 2 + next(8) as usize;
            for letter in 0..letters {
                let shape = next(1 << 15);
                for y in 0..15 {
                    for dot in 0..5 {
                        // Three by five cells, as a coarse letter.
                        let cell = y / 3 * 3 + dot / 2;
                        let at = x + letter * 7 + dot;
                        if shape >> cell & 1 == 1 && at < end {
                            rows[(line * 22 + 4 + y) * width + at] = 0x0028_2c34;
                        }
                    }
                }
            }
            x += letters * 7 + 8;
        }
    }
    rows
}

fn picture(width: usize, rows: &[u32]) -> Image {
    let rgba = rows
        .iter()
        .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255])
        .collect();
    Image::new(width as u32, (rows.len() / width) as u32, rgba).unwrap()
}

/// A capture of one display that was just stored, with the overlay still to come.
struct Shot {
    directory: TestDirectory,
    frozen: Frozen,
    commit: Commit,
}

impl Shot {
    fn new(display: Rect, dpi: u32) -> Self {
        let directory = TestDirectory::new("scrolling");
        let pixels = vec![0x0030_5070; display.w as usize * display.h as usize];
        let fields = mdcap_model::names::Fields {
            year: 2026,
            month: 12,
            day: 23,
            ..Default::default()
        };
        let stored = mdcap_library::store(
            &directory.path().join("library"),
            &mdcap_library::Shot {
                time_ms: 10,
                fields: fields.clone(),
                bounds: display,
                pointer: None,
                displays: "",
                coverage: &[display],
                cursor: None,
            },
            &pixels,
        )
        .unwrap();
        Self {
            directory,
            frozen: Frozen {
                pixels: ShotPixels::Fixture(pixels.into()),
                source: Default::default(),
                bounds: display,
                coverage: vec![display],
                region_displays: vec![RegionDisplay {
                    id: 7,
                    bounds: display,
                    dpi,
                }],
                pointer: None,
                displays: String::new(),
                cursor: None,
                windows: vec![],
            },
            commit: Commit {
                stored,
                fields,
                durable_at: Instant::now(),
                durable_ms: 0,
                coverage: vec![display],
                warnings: vec![],
            },
        }
    }

    fn root(&self) -> std::path::PathBuf {
        self.directory.path().join("library")
    }

    /// The library's thread of this capture, as the program runs it.
    fn write(
        &self,
        requests: mpsc::Receiver<Request>,
        delivery: mpsc::Sender<(String, Instant)>,
        wake: Wake,
        options: &Options,
        clipboard: impl Fn(
            &[(mdcap_clip::FormatId, Vec<u8>)],
        ) -> Result<(), mdcap_capture::ClipboardError>,
    ) -> Report {
        let clock = Clock::new().unwrap();
        let worker = Worker {
            requests,
            notify_requests: std::sync::Weak::new(),
            preview: mpsc::channel().0,
            delivery,
            wake,
            cancelled: Default::default(),
            run_gpu: false,
            initial_interest: hdr::Interest::Selection(vec![]),
            preview_cancel: Default::default(),
            confirm_state: Default::default(),
            gpu_flights: Default::default(),
            clock,
            key: clock.now(),
        };
        let held = HeldStart::Decided(Ok(None));
        write_shot(
            &self.root(),
            options,
            &self.frozen,
            worker,
            &self.commit,
            held,
            clipboard,
        )
        .unwrap()
    }

    fn entry(&self) -> HistoryEntry {
        mdcap_library::history_entry(&self.root(), self.commit.stored.id, || Ok(()))
            .unwrap()
            .unwrap()
    }

    /// What the library shows for this capture.
    fn shown(&self) -> Image {
        let (image, source) = mdcap_library::load_screenshot(&self.entry(), &|| Ok(())).unwrap();
        assert_eq!(source.output(), Output::Allowed);
        image
    }

    fn meta(&self) -> String {
        std::fs::read_to_string(self.commit.stored.directory.join("meta.txt")).unwrap()
    }

    /// Everything that is written down about it.
    fn record(&self) -> String {
        self.meta() + &std::fs::read_to_string(self.root().join("journal.txt")).unwrap()
    }

    /// The rows of an unfinished page still in the capture's folder.
    fn partial(&self) -> usize {
        std::fs::read_dir(&self.commit.stored.directory)
            .unwrap()
            .filter(|file| {
                let name = file.as_ref().unwrap().file_name();
                name.to_string_lossy().ends_with(".tmp")
            })
            .count()
    }
}

fn options(folder: Option<&Path>) -> Options {
    Options {
        folder: folder.map(Into::into),
        folder_copy: folder.map(|folder| {
            crate::folder_copy::resolve(
                &crate::folder_copy::scripted(),
                false,
                Some(folder),
                mdcap_library::default_folder,
            )
            .map_err(|error| error.to_string())
        }),
        no_gpu: true,
        ..Options::default()
    }
}

/// Joins a page as the watcher does, without a screen.
fn joined(rows: Rows, page: &[u32], width: usize, height: usize) -> Page {
    let mut joiner = Joiner::new(width, height, Limits::PRODUCT).unwrap();
    let mut rows = rows;
    let last = page.len() / width - height;
    for top in (0..=last).step_by(height / 3).chain([last]) {
        let step = joiner.push(&page[top * width..][..height * width]);
        assert!(
            matches!(step, Step::Started | Step::Joined(_) | Step::Still),
            "{step:?} at {top}"
        );
        rows.append(joiner.settled()).unwrap();
        joiner.took_settled();
    }
    Page {
        joiner,
        rows,
        not_stored: None,
        missed_last: false,
    }
}

#[test]
fn a_page_is_in_the_library_before_it_goes_anywhere() {
    const WIDTH: usize = 200;
    const HEIGHT: usize = 160;
    let page = page(WIDTH, 900);
    let want = picture(WIDTH, &page);
    let region = Rect::new(-250, 40, WIDTH as i32, HEIGHT as i32);
    for action in [
        Action::Copy,
        Action::CopyFile,
        Action::Save,
        Action::Edit,
        Action::Pin,
        Action::Keep,
        // The overlay's side is gone, by a panic for one.
        Action::Cancel,
        Action::Discard,
    ] {
        let shot = Shot::new(Rect::new(-300, 0, 400, 300), 96);
        let folder = shot.directory.path().join("exports");
        let options = options(Some(&folder));
        let (send, requests) = mpsc::channel();
        let (delivery, _deliveries) = mpsc::channel();
        let wake = Wake::current();
        let sent = std::sync::Mutex::new(Vec::new());
        let report = std::thread::scope(|scope| {
            let (shot, sent, options) = (&shot, &sent, &options);
            let writer = scope.spawn(move || {
                shot.write(requests, delivery, wake, options, |formats| {
                    assert_eq!(shot.shown().height, 900, "on the clipboard before the disk");
                    sent.lock().unwrap().push(formats[0].clone());
                    Ok(())
                })
            });
            let (reply, answer) = mpsc::channel();
            send.send(Request::Scroll(Ask::Rows(WIDTH, reply))).unwrap();
            let rows = answer.recv().unwrap().unwrap();
            assert_eq!(shot.partial(), 1);
            let (reply, answer) = mpsc::channel();
            let finished = Finished {
                region,
                page: joined(rows, &page, WIDTH, HEIGHT),
                automatic: false,
                room: (300, 300),
            };
            send.send(Request::Scroll(Ask::Commit(Box::new(finished), reply)))
                .unwrap();
            let ready = answer.recv().unwrap().unwrap();
            // Before anything was chosen the page is the capture's picture.
            assert_eq!(shot.shown().rgba, want.rgba);
            assert_eq!(shot.partial(), 0);
            assert!(folder.read_dir().is_err());
            assert_eq!(ready.picture.rgba, want.rgba);
            assert_eq!(ready.small.height, 300);
            assert!(ready.small.width < 300 && ready.cut.is_none());
            send.send(Request::Pick(page_pick(action), Instant::now()))
                .unwrap();
            writer.join().unwrap()
        });
        assert_eq!(report.failure, None);
        let sent = sent.into_inner().unwrap();
        let png = mdcap_library::png(&want).unwrap();
        let (outcome, notice) = match action {
            Action::Copy => {
                assert_eq!(sent, [(mdcap_clip::FormatId::Png, png.clone())]);
                (Outcome::Copied, "Copied 200 × 900")
            }
            Action::CopyFile => {
                assert_eq!(sent[0].0, mdcap_clip::FormatId::HDrop);
                (Outcome::Copied, "Copied as file")
            }
            Action::Save => (Outcome::Saved, "Saved"),
            Action::Edit => (Outcome::OpenedInEditor, "Saved"),
            // The pin itself says it.
            Action::Pin => (Outcome::Pinned, ""),
            Action::Discard => (Outcome::Discarded, ""),
            _ => (Outcome::Saved, ""),
        };
        let files: Vec<_> = std::fs::read_dir(&folder)
            .into_iter()
            .flatten()
            .map(|file| file.unwrap().path())
            .collect();
        if action == Action::Discard {
            assert_eq!(report.outcome, outcome);
            assert!(!shot.commit.stored.directory.exists() && files.is_empty());
            continue;
        }
        // A folder named on the command line gets a copy of every capture.
        let [file] = files.as_slice() else {
            panic!("{action:?}: {files:?}")
        };
        assert_eq!(std::fs::read(file).unwrap(), png);
        let outcome = match outcome {
            Outcome::Copied => Outcome::CopiedAndSaved,
            other => other,
        };
        assert_eq!((report.outcome, &*report.notice), (outcome, notice));
        assert_eq!(shot.shown().rgba, want.rgba);
        let meta = shot.meta();
        for line in [
            "outcome=confirmed-live".to_owned(),
            format!("delivery={}", outcome.to_text()),
            "scrolled=v1;-250,40,200,160".into(),
        ] {
            assert!(meta.lines().any(|l| l == line), "{line} is not in {meta}");
        }
        // What a pin takes: the whole page, from the corner it was scrolled at.
        let pinned = mdcap_library::pinned_picture(&shot.root(), shot.commit.stored.id).unwrap();
        assert_eq!(pinned.image.rgba, want.rgba);
        assert_eq!(pinned.rect, Rect::new(-250, 40, 200, 900));
        // "Last region" is the region that was scrolled, not the height of its page.
        let last = mdcap_library::last_region(&shot.root(), &shot.frozen.region_displays);
        assert_eq!(last.unwrap().unwrap().pieces, [region]);
    }
}

#[test]
fn a_clipboard_that_refuses_the_page_leaves_it_in_the_library_and_is_said() {
    let page = page(120, 300);
    for (action, busy) in [
        (Action::Copy, false),
        (Action::Copy, true),
        (Action::CopyFile, false),
    ] {
        let shot = Shot::new(Rect::new(0, 0, 200, 200), 96);
        let stored = &shot.commit.stored;
        let rows = Rows::create(stored, 120).unwrap();
        let finished = Finished {
            region: Rect::new(10, 10, 120, 100),
            page: joined(rows, &page, 120, 100),
            automatic: true,
            room: (500, 500),
        };
        let displays = &shot.frozen.region_displays;
        let (committed, ready) = commit(&shot.root(), stored, displays, finished).unwrap();
        // It fits, so it is shown as large as it is.
        assert_eq!(ready.small.rgba, ready.picture.rgba);
        let blocked = shot.directory.path().join("file");
        std::fs::write(&blocked, b"not a folder").unwrap();
        let plan = options(Some(&blocked)).folder_copy;
        let refuse = |_: &[(mdcap_clip::FormatId, Vec<u8>)]| {
            let why = "refused by the test".to_owned();
            Err(if busy {
                mdcap_capture::ClipboardError::Busy(why)
            } else {
                mdcap_capture::ClipboardError::Failed(why)
            })
        };
        let done = deliver(
            &shot.root(),
            stored,
            &committed,
            action,
            plan.as_ref(),
            true,
            &shot.commit.fields,
            &refuse,
        )
        .unwrap();
        assert_eq!(done.outcome, Outcome::Saved);
        assert_eq!(
            done.notice,
            if busy {
                "Clipboard busy"
            } else {
                "Clipboard failed"
            }
        );
        let failure = done.failure.unwrap();
        assert!(failure.starts_with("Saved to the library. "), "{failure}");
        // The folder's own failure is not hidden by it.
        assert!(done.export.is_none() && done.log[0].starts_with("Folder copy: "));
        assert_eq!(shot.shown().rgba, picture(120, &page).rgba);
        assert!(shot.record().contains("wheel=automatic"));
    }
}

#[test]
fn a_page_that_cannot_be_stored_leaves_the_original() {
    let shot = Shot::new(Rect::new(0, 0, 200, 200), 96);
    let stored = &shot.commit.stored;
    let page = page(120, 300);
    let rows = Rows::create(stored, 120).unwrap();
    let finished = Finished {
        region: Rect::new(10, 10, 120, 100),
        page: joined(rows, &page, 120, 100),
        automatic: false,
        room: (500, 500),
    };
    // Something is in the way of the picture's file.
    std::fs::create_dir(stored.directory.join("exact.png")).unwrap();
    std::fs::write(stored.directory.join("exact.png/x"), b"x").unwrap();
    let displays = &shot.frozen.region_displays;
    assert!(commit(&shot.root(), stored, displays, finished).is_err());
    assert_eq!(shot.partial(), 0);
    assert!(!shot.meta().contains("scrolled="));
    assert!(stored.directory.join("original.png").is_file());
}

#[test]
fn a_page_ended_while_the_place_is_lost_says_that_its_end_is_missing() {
    let page = page(120, 300);
    let other = self::page(120, 900);
    let lost: Vec<u32> = other[700 * 120..800 * 120].iter().map(|p| !p).collect();
    for (last, missed_last, cut) in [
        (&page[100 * 120..200 * 120], false, None),
        (
            &page[100 * 120..200 * 120],
            true,
            Some(finish::Cut::MissedLast),
        ),
        (&lost[..], false, Some(finish::Cut::Lost)),
        (
            &vec![0x00fa_fafa; 100 * 120][..],
            false,
            Some(finish::Cut::Unsure),
        ),
    ] {
        let shot = Shot::new(Rect::new(0, 0, 200, 200), 96);
        let stored = &shot.commit.stored;
        let rows = Rows::create(stored, 120).unwrap();
        let mut joined = joined(rows, &page, 120, 100);
        joined.joiner.push(last);
        // Waiting at the end repeats the same picture. It cannot clear a lost join.
        joined.joiner.push(last);
        joined.missed_last = missed_last;
        let finished = Finished {
            region: Rect::new(10, 10, 120, 100),
            page: joined,
            automatic: false,
            room: (500, 500),
        };
        let displays = &shot.frozen.region_displays;
        let (_, ready) = commit(&shot.root(), stored, displays, finished).unwrap();
        assert_eq!(ready.cut, cut);
        if let Some(reason) = ready.cut {
            assert!(reason.words().contains("missing"));
        }
        // What was joined is kept as it was.
        assert_eq!(shot.shown().rgba, picture(120, &page).rgba);
    }
}

/// What a hand would do during the test of the real path. Answers events in place of the
/// system's queue, whose wakes are served meanwhile.
struct Hand<'a> {
    window: &'a mdcap_capture::ScrollingWindow,
    /// The page's last place.
    last: usize,
    region: Rect,
    began: Instant,
    /// When the page stopped moving, and what was done since.
    rested: Option<Instant>,
    steps: usize,
}

impl Hand<'_> {
    fn pump(&self, ms: u32) -> Event {
        assert!(
            self.began.elapsed() < Duration::from_secs(60),
            "the page never ended, at {} of {}: {:?}",
            self.window.top(),
            self.last,
            mdcap_capture::window_names()
        );
        let until = Instant::now() + Duration::from_millis(ms.into());
        while Instant::now() < until {
            next_event(Some(10)).unwrap();
        }
        Event::Wake
    }

    /// Scrolls down by hand and ends the capture at the page's end.
    fn scrolls(&mut self) -> Event {
        // Do not outscroll the watcher on a busy runner. Wait for the real size tag,
        // including the first frame. pump still bounds the whole run.
        self.pump(30);
        let size = mdcap_draw::scroll::size(
            self.region.w.into(),
            i64::from(self.region.h) + self.window.top() as i64,
        );
        let tag = format!("mdcap: the page so far is {size}");
        if !mdcap_capture::window_names().contains(&tag) {
            return Event::Wake;
        }
        if self.window.top() == self.last {
            return Event::Key(Key::Enter);
        }
        self.window.scroll_to(self.window.top() + 60);
        Event::Wake
    }

    /// Starts the automatic mode and does nothing until the page has long stopped.
    fn watches(&mut self) -> Event {
        self.steps += 1;
        if self.steps == 1 {
            self.pump(300);
            return Event::Key(Key::Unavailable(HINT_ARROW));
        }
        if self.window.top() == self.last {
            let rested = *self.rested.get_or_insert_with(Instant::now);
            if rested.elapsed() > Duration::from_secs(3) {
                return Event::Key(Key::Enter);
            }
        }
        // Not `pump`: the mode asks for the time it needs from one turn to the next.
        next_event(Some(10)).unwrap();
        Event::Wake
    }
}

/// The whole path on a real desktop: the overlay goes away, the screen is copied while a
/// window of ours scrolls, the page is joined, stored, shown and copied. No system input,
/// hotkey or clipboard is involved, and no window of ours may be activated.
#[test]
#[ignore = "needs a desktop"]
fn live_scrolling_joins_the_screen_without_taking_focus() {
    use mdcap_capture::{Capture, EarlyKeys, ScrollingWindow, activation_count, work_area};
    use mdcap_model::keytable::Mode;

    let clock = Clock::new().unwrap();
    let displays = [mdcap_capture::displays().unwrap()[0]];
    let display = displays[0];
    let area = work_area(display.rect);
    let small = Rect::new(area.x + 40, area.y + 60, 480, 300);
    // So high that the bar lies over it: what the page shows proves that no window of mdcap
    // is in the copies.
    let high = Rect::new(area.x + 40, area.y + 60, 480, area.h - 60);
    for (region, automatic) in [(small, false), (high, true)] {
        let (width, height) = (region.w as usize, region.h as usize);
        let rows = height + 1500;
        let page = page(width, rows);
        let window = ScrollingWindow::show(region, page.clone());
        wait_for_composition();
        let capture = Capture::take(clock).unwrap();
        capture.flush(clock).unwrap();
        let mut overlay =
            Overlay::open(&capture, &[display.rect], clock, EarlyKeys::register(false)).unwrap();
        let mut aim = Aim::new(
            display.rect,
            Pt::new(region.x, region.y),
            &[],
            &displays,
            &Mode::Select,
        );
        aim.selection.set_rect(Some(region));
        let mut draw = Draw::new(true);
        let activations = activation_count();

        // Cancelled first, after some of the page: the overlay is back and nothing is left.
        // Then to the end, and copied from the picture that is shown.
        let shot = Shot::new(display.rect, display.dpi);
        let options = options(None);
        let (send, requests) = mpsc::channel();
        let (delivery, deliveries) = mpsc::channel();
        let wake = Wake::current();
        let copied = std::sync::Mutex::new(Vec::new());
        let report = std::thread::scope(|scope| {
            let (shot, copied, options) = (&shot, &copied, &options);
            let writer = scope.spawn(move || {
                shot.write(requests, delivery, wake, options, |formats| {
                    copied.lock().unwrap().push(formats[0].clone());
                    Ok(())
                })
            });
            let trace = Trace {
                before: 0,
                messages: 0,
                pixels_ms: 0,
            };
            let request = Requests {
                sender: Arc::new(send),
                trace: &trace,
                submitted: false,
            };
            let host = Host {
                request: &request,
                deliveries: &deliveries,
                open_editor: false,
                keys: false,
            };
            let hand = RefCell::new(Hand {
                window: &window,
                last: rows - height,
                region,
                began: Instant::now(),
                rested: None,
                steps: 0,
            });
            let mut cancels = |_: Option<u32>| -> ResultBox<Event> {
                let mut hand = hand.borrow_mut();
                hand.scrolls();
                Ok(if hand.window.top() >= 240 {
                    let names = mdcap_capture::window_names();
                    let bar = "mdcap scrolling capture controls: Let mdcap turn the wheel: Auto, Done, \
                               Cancel. ";
                    assert!(names.iter().any(|name| name.starts_with(bar)), "{names:?}");
                    let size = format!("mdcap: the page so far is {width} \u{d7} ");
                    assert!(
                        names.iter().any(|name| name.starts_with(&size)),
                        "{names:?}"
                    );
                    Event::Key(Key::Escape)
                } else {
                    Event::Wake
                })
            };
            let left = run(&mut overlay, &mut aim, &mut draw, &host, &mut cancels).unwrap();
            assert!(matches!(left, Left::Back(None)));
            assert_eq!(shot.partial(), 0);
            assert!(!shot.meta().contains("scrolled="));

            window.scroll_to(0);
            wait_for_composition();
            let mut ended = false;
            let mut ends = |_: Option<u32>| -> ResultBox<Event> {
                if ended {
                    // The finished page is up. It is in the library already.
                    let names = mdcap_capture::window_names();
                    let height = shot.shown().height as usize;
                    if height < rows {
                        assert!(
                            names.iter().any(|name| name.contains("missing")),
                            "short page without warning: {height}/{rows}, {names:?}"
                        );
                    }
                    assert_eq!(height, rows, "{names:?}");
                    for name in [
                        &format!(
                            "mdcap scrolled page: ready {}. In the library",
                            mdcap_draw::scroll::size(width as i64, rows as i64)
                        ),
                        "mdcap scrolled page actions: Edit in the main window, Copy text, Save, Copy, \
                         More, Close",
                    ] {
                        assert!(
                            names.iter().any(|shown| shown == name),
                            "{name} in {names:?}"
                        );
                    }
                    return Ok(Event::Key(Key::Copy));
                }
                let mut hand = hand.borrow_mut();
                let event = if automatic {
                    hand.watches()
                } else {
                    hand.scrolls()
                };
                ended = matches!(event, Event::Key(Key::Enter));
                Ok(event)
            };
            let left = run(&mut overlay, &mut aim, &mut draw, &host, &mut ends).unwrap();
            let Left::Page(action) = left else {
                panic!("the page was not offered")
            };
            assert_eq!(action, Action::Copy);
            request.submit(page_pick(action));
            writer.join().unwrap()
        });
        assert_eq!((report.outcome, report.failure), (Outcome::Copied, None));
        let want = picture(width, &page);
        let got = shot.shown();
        assert_eq!((got.width, got.height), (want.width, want.height));
        let wrong = got
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(want.rgba.as_chunks::<4>().0)
            .position(|(got, want)| got != want)
            .map(|at| (at % width, at / width));
        assert_eq!(wrong, None, "the first wrong pixel, automatic={automatic}");
        assert_eq!(shot.record().contains("wheel=automatic"), automatic);
        let png = mdcap_library::png(&want).unwrap();
        assert_eq!(
            copied.into_inner().unwrap(),
            [(mdcap_clip::FormatId::Png, png)]
        );
        assert_eq!(activation_count(), activations);
    }
}
