//! What the pin process does off its interface thread. Every result comes back as a [`Done`]
//! and a wake of the interface.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use mdcap_capture::{ClipboardError, PinWaker};
use mdcap_draw::{PinLook, Sprite, pin_picture};
use mdcap_library::{Back, PinStore, Pinned};
use mdcap_model::{geom::Rect, ids::CaptureId, pins::Pin};
use mdshared_text::image::Image;

/// The two settings pins have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Options {
    /// Whether pins are left out of captures and recordings.
    pub exclude: bool,
    /// Whether they come back at the next start; `None` when the settings cannot be read, and
    /// then the saved state is neither written nor removed.
    pub restore: Option<bool>,
}

impl Options {
    /// Reads them. Unreadable settings leave pins out of captures.
    pub fn read(store: &mdcap_settings::Store) -> Self {
        store.load().map_or(
            Self {
                exclude: true,
                restore: None,
            },
            |loaded| Self::of(&loaded),
        )
    }

    fn of(loaded: &mdcap_settings::Loaded) -> Self {
        let settings = loaded.effective(None);
        Self {
            exclude: settings.exclude_pins || !loaded.trusted("exclude_pins"),
            restore: loaded
                .trusted("restore_pins")
                .then_some(settings.restore_pins),
        }
    }
}

pub(super) enum Done {
    Loaded(PathBuf, CaptureId, Result<Pinned, String>),
    Restored(Result<Back, String>),
    /// Something to tell the user.
    Said(String),
    /// A Copy or a Save as has ended, with what to say of it; the user may have cancelled it.
    Output(Option<Result<String, String>>),
    /// The saved state could not be changed. Said once until a change succeeds.
    NotKept(String),
    /// A pin's bitmap, without what needs a font; `None` when drawing failed.
    Drawn(Drawing, Option<Sprite>),
    Settings(Options),
    /// The notice with this number has been up long enough.
    NoticeOver(u32),
}

/// What a pin's bitmap is to be made of. Scaling a large picture takes hundreds of
/// milliseconds, and the interface thread also answers the keyboard hook: every key typed
/// anywhere waits for it.
pub(super) struct Drawing {
    pub serial: u32,
    /// The pin as it was when this was asked for.
    pub pin: Pin,
    pub image: Arc<Image>,
    /// Where the picture is to be shown, and at what size.
    pub rect: Rect,
    pub dpi: u32,
    pub look: PinLook,
}

/// A change of the saved state.
pub(super) enum Keep {
    Picture(Pin, Arc<Image>),
    State(Vec<Pin>),
    Clear,
}

enum Job {
    Load(CaptureId, PathBuf),
    Restore,
    Keep(Keep),
}

/// The workers, and how many of their results are still to come.
pub(super) struct Workers {
    jobs: mpsc::Sender<Job>,
    drawings: mpsc::Sender<Drawing>,
    library: Option<thread::JoinHandle<()>>,
    out: Out,
    results: mpsc::Receiver<Done>,
    pending: usize,
    /// How many of them are pictures on their way to the clipboard or to a file.
    outputs: usize,
}

#[derive(Clone)]
struct Out(mpsc::Sender<Done>, PinWaker);

impl Out {
    fn send(&self, done: Done) {
        if self.0.send(done).is_ok() {
            self.1.wake();
        }
    }
}

/// How long a line stays up: longer for more words.
pub(super) fn notice_time(text: &str) -> Duration {
    Duration::from_millis(1200 + 40 * text.chars().count().min(100) as u64)
}

impl Workers {
    pub fn start(root: &Path, store: mdcap_settings::Store, waker: PinWaker) -> Self {
        let (sender, results) = mpsc::channel();
        let out = Out(sender, waker);
        let (jobs, queue) = mpsc::channel();
        let (root, library_out) = (root.to_owned(), out.clone());
        let library = thread::spawn(move || library(&root, &queue, &library_out));
        let (drawings, orders) = mpsc::channel();
        let drawings_out = out.clone();
        // It ends with the process, which does not wait for a bitmap nobody will see.
        thread::spawn(move || draw(&orders, &drawings_out));
        let settings_out = out.clone();
        // It sleeps in Windows until the settings folder changes, and ends with the process.
        thread::spawn(move || watch(&store, &settings_out));
        Self {
            jobs,
            drawings,
            library: Some(library),
            out,
            results,
            pending: 0,
            outputs: 0,
        }
    }

    /// The next result, if there is one.
    pub fn done(&mut self) -> Option<Done> {
        let done = self.results.try_recv().ok()?;
        // Nothing waits for these.
        if !matches!(done, Done::Settings(_) | Done::NotKept(_) | Done::Drawn(..)) {
            self.pending = self.pending.saturating_sub(1);
        }
        if matches!(done, Done::Output(_)) {
            self.outputs = self.outputs.saturating_sub(1);
        }
        Some(done)
    }

    /// Whether a Copy or a Save as is under way, its question about the file included.
    pub fn giving_out(&self) -> bool {
        self.outputs != 0
    }

    /// Whether no result is awaited.
    pub fn quiet(&self) -> bool {
        self.pending == 0
    }

    pub fn load(&mut self, id: CaptureId, library: PathBuf) {
        self.ask(Job::Load(id, library));
    }

    pub fn restore(&mut self) {
        self.ask(Job::Restore);
    }

    fn ask(&mut self, job: Job) {
        if self.jobs.send(job).is_ok() {
            self.pending += 1;
        }
    }

    /// Has a bitmap made. One at a time: each can be 64 MB.
    pub fn draw(&self, drawing: Drawing) {
        let _ = self.drawings.send(drawing);
    }

    /// Changes the saved state, after what was asked before. Problems are reported; success
    /// has no result.
    pub fn keep(&self, keep: Keep) {
        let _ = self.jobs.send(Job::Keep(keep));
    }

    /// Waits until the saved state is on disk, or says why it is not.
    pub fn finish(mut self) -> Option<String> {
        drop(self.jobs);
        if let Some(library) = self.library.take() {
            let _ = library.join();
        }
        self.results.try_iter().find_map(|done| match done {
            Done::NotKept(text) => Some(text),
            _ => None,
        })
    }

    fn give_out(&mut self, work: impl FnOnce() -> Option<Result<String, String>> + Send + 'static) {
        self.outputs += 1;
        self.run(move || {
            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
            let wrong = |_| Some(Err("Something went wrong".into()));
            Some(Done::Output(ended.unwrap_or_else(wrong)))
        });
    }

    fn run(&mut self, work: impl FnOnce() -> Option<Done> + Send + 'static) {
        self.pending += 1;
        let out = self.out.clone();
        thread::spawn(move || {
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                .unwrap_or_else(|_| Some(Done::Said("Something went wrong".into())));
            // An end without words still has to be counted.
            out.send(done.unwrap_or(Done::NoticeOver(0)));
        });
    }

    /// Takes a line down again after a moment.
    pub fn notice(&mut self, number: u32, text: &str) {
        let time = notice_time(text);
        self.run(move || {
            thread::sleep(time);
            Some(Done::NoticeOver(number))
        });
    }

    pub fn copy(&mut self, image: Arc<Image>) {
        self.give_out(move || Some(copy(&image)));
    }

    pub fn save(&mut self, id: CaptureId, library: PathBuf, image: Arc<Image>) {
        self.give_out(move || {
            let saved = match crate::ui::choose_path_alone(id) {
                Ok(None) => return None,
                Ok(Some((path, replace))) => {
                    crate::ui::save_picture(&image, &path, &library, replace)
                        .map_err(|error| error.to_string())
                }
                Err(error) => Err(error.to_string()),
            };
            Some(match saved {
                Ok(()) => Ok("Saved".into()),
                Err(error) => Err(format!("Not saved: {error}")),
            })
        });
    }

    pub fn open(&mut self, id: CaptureId, library: PathBuf, instance: Option<String>) {
        self.run(move || {
            open(id, &library, instance)
                .err()
                .map(|error| Done::Said(format!("Not opened: {error}")))
        });
    }
}

fn copy(image: &Image) -> Result<String, String> {
    let copied = mdcap_library::png(image)
        .map_err(|error| error.to_string())
        .and_then(|png| crate::annotation::picture_formats(image, png))
        .and_then(|formats| {
            mdcap_capture::publish_clipboard(&formats).map_err(|error| match error {
                ClipboardError::Busy(_) => "the clipboard is in use".into(),
                error => error.to_string(),
            })
        });
    match copied {
        Ok(()) => Ok(format!("Copied {} \u{d7} {}", image.width, image.height)),
        Err(error) => Err(format!("Not copied: {error}")),
    }
}

fn open(id: CaptureId, library: &Path, instance: Option<String>) -> Result<(), String> {
    if mdcap_library::capture_by_id(library, id)
        .map_err(|error| error.to_string())?
        .is_none()
    {
        return Err("the capture was deleted".into());
    }
    let role = mdcap::standby::Role::LibraryEditor(id.to_text(), library.to_owned());
    let mut args = role.args();
    if let Some(instance) = instance {
        args.extend(["--instance".into(), instance]);
    }
    let app = std::env::current_exe().map_err(|error| error.to_string())?;
    mdcap::sys::child::start_role(&app, &args).map(|_| ())
}

fn library(root: &Path, queue: &mpsc::Receiver<Job>, out: &Out) {
    let mut store = PinStore::new(root);
    let mut told = false;
    while let Ok(job) = queue.recv() {
        match job {
            Job::Load(id, library) => {
                let loaded = mdcap_library::pinned_picture(&library, id);
                out.send(Done::Loaded(
                    library,
                    id,
                    loaded.map_err(|error| error.to_string()),
                ));
            }
            Job::Restore => {
                let back = store.restore().map_err(|error| error.to_string());
                out.send(Done::Restored(back));
            }
            Job::Keep(keep) => {
                if let Some(text) = change(&mut store, &keep, &mut told) {
                    out.send(Done::NotKept(text));
                }
            }
        }
    }
}

/// Changes the saved state. The pins on the screen are not touched by a failure; what is lost
/// is their coming back. It is said once, and again only after a change that succeeded.
fn change(store: &mut PinStore, keep: &Keep, told: &mut bool) -> Option<String> {
    let kept = match keep {
        Keep::Picture(pin, image) => store.keep(pin, image),
        Keep::State(pins) => store.write(pins),
        Keep::Clear => store.clear(),
    };
    let text = match (kept, keep) {
        // The state is what counts: it follows every picture.
        (Ok(()), Keep::Picture(..)) => return None,
        (Ok(()), _) => {
            *told = false;
            return None;
        }
        (Err(error), Keep::Clear) => format!("The saved pins were not removed: {error}"),
        (Err(error), _) => format!("Pins may not come back at the next start: {error}"),
    };
    eprintln!("{text}");
    (!std::mem::replace(told, true)).then_some(text)
}

fn draw(orders: &mpsc::Receiver<Drawing>, out: &Out) {
    while let Ok(order) = orders.recv() {
        let r = order.rect;
        let sprite = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            pin_picture(&order.image, r.w, r.h, order.dpi, order.look)
        }));
        out.send(Done::Drawn(order, sprite.ok()));
    }
}

fn watch(store: &mdcap_settings::Store, out: &Out) {
    let watched = (|| -> std::io::Result<()> {
        let (watcher, first) = store.subscribe()?;
        out.send(Done::Settings(Options::of(&first.finish()?)));
        loop {
            watcher.wait(u32::MAX)?;
            watcher.rearm()?;
            out.send(Done::Settings(Options::read(store)));
        }
    })();
    if let Err(error) = watched {
        eprintln!("Pins keep the settings they started with: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_settings_leave_pins_out_of_captures_and_decide_nothing_else() {
        let root = std::env::temp_dir().join(format!("mdcap-pin-options-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("settings")).unwrap();
        let store = mdcap_settings::Store::for_run(Some(&root), Some("t")).unwrap();
        let read = |text: Option<&str>| {
            if let Some(text) = text {
                std::fs::write(store.path(), text).unwrap();
            }
            Options::read(&store)
        };
        let options = |exclude, restore| Options { exclude, restore };
        assert_eq!(read(None), options(true, Some(false)));
        assert_eq!(
            read(Some("version=1\nexclude_pins=false\nrestore_pins=true\n")),
            options(false, Some(true))
        );
        assert_eq!(
            read(Some("version=1\nexclude_pins=no\nrestore_pins=perhaps\n")),
            options(true, None)
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_state_that_cannot_be_saved_is_told_once_until_one_can() {
        let root = std::env::temp_dir().join(format!("mdcap-pin-told-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // A file is where the folder should be.
        std::fs::write(root.join("pins"), b"").unwrap();
        let mut store = PinStore::new(&root);
        let mut told = false;
        let id = mdcap_model::ids::Ids::default().next(1_700_000_000_000);
        let pin = Pin::new(1, id, Rect::new(0, 0, 1, 1));
        let image = Arc::new(Image::new(1, 1, vec![9, 9, 9, 255]).unwrap());
        let picture = Keep::Picture(pin.clone(), image);
        let state = Keep::State(vec![pin]);
        let text = change(&mut store, &picture, &mut told).unwrap();
        assert!(text.starts_with("Pins may not come back"), "{text}");
        assert_eq!(change(&mut store, &state, &mut told), None);
        std::fs::remove_file(root.join("pins")).unwrap();
        assert_eq!(change(&mut store, &picture, &mut told), None);
        assert_eq!(change(&mut store, &state, &mut told), None);
        assert!(root.join("pins").join("pins.txt").exists());
        assert_eq!(change(&mut store, &Keep::Clear, &mut told), None);
        std::fs::write(root.join("pins"), b"").unwrap();
        assert!(change(&mut store, &Keep::Clear, &mut told).is_some());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_output_counts_until_its_end_was_heard_also_when_it_breaks() {
        let root = std::env::temp_dir().join(format!("mdcap-pin-output-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("settings")).unwrap();
        let class = format!("mdcap pin output test {}", std::process::id());
        let host = mdcap_capture::PinHost::open(&class, "output", 0x8050, 64, |_, _| 0).unwrap();
        let store = mdcap_settings::Store::for_run(Some(&root), Some("t")).unwrap();
        let mut workers = Workers::start(&root, store, host.waker());
        let (go, wait) = mpsc::channel::<()>();
        workers.give_out(move || {
            wait.recv().unwrap();
            None
        });
        workers.give_out(|| panic!("a save that breaks"));
        let until = std::time::Instant::now() + Duration::from_secs(20);
        let next = |workers: &mut Workers| {
            loop {
                assert!(std::time::Instant::now() < until);
                if let Some(Done::Output(said)) = workers.done() {
                    return said;
                }
                thread::sleep(Duration::from_millis(5));
            }
        };
        assert!(matches!(next(&mut workers), Some(Err(_))));
        assert!(workers.giving_out() && !workers.quiet());
        go.send(()).unwrap();
        assert!(next(&mut workers).is_none());
        assert!(!workers.giving_out() && workers.quiet());
        assert_eq!(workers.finish(), None);
        // The folder stays: its settings are watched until the process ends.
    }

    #[test]
    fn a_longer_line_stays_longer() {
        assert!(notice_time("Copied") < notice_time("Not pinned: the capture was deleted"));
        assert!(notice_time(&"x".repeat(5000)) < Duration::from_secs(6));
    }
}
