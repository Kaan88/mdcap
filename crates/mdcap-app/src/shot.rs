//! The single-shot process. It keeps the interface and file work on separate threads.

mod aim;
mod annotate;
mod chrome;
mod delay;
mod hdr;
mod live;
mod notice;
mod pick;
pub(crate) mod recorder_client;
mod scene;
mod script;
mod scroll;
mod staying;
mod warm_start;

use mdcap_capture::{
    BackgroundThread, Capture, ClipboardError, Clock, Display, EarlyKeys, Event, FrozenPixels,
    HiddenSurfaces, KeyFrameError, LiveFrame, Overlay, Snapshot, Wake, Warm, activation_count,
    display_bounds,
    elements::{ElementFreeze, GEOMETRY_BUDGET, ScanLimits, window_geometry},
    foreground, input_tick, next_event, publish_clipboard, tick_now,
};
use mdcap_clip::formats::Formats;
use mdcap_draw::{Draw, modes::Mode as Aiming};
use mdcap_model::{
    geom::{Pt, Rect},
    keytable::{After, Mode},
    overlay::{RegionDisplay, RepeatRegion},
};
use mdcap_proto::{FromChild, Outcome, ToChild, exit};
use std::{
    ffi::OsString,
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use aim::{Action, Aim, Follow, Shown};
use chrome::{Answer, Asked, Chrome, Control, Host, Row};
use mdshared_ui::platform::motion_reduced;
use notice::{CardEnd, Ended, LiveNotice};
use staying::Staying;

#[derive(Default)]
struct Options {
    library: Option<PathBuf>,
    folder: Option<PathBuf>,
    folder_copy: Option<Result<crate::folder_copy::Plan, String>>,
    presets: Option<Vec<mdcap_model::settings::Preset>>,
    mode: Option<Mode>,
    after: Option<After>,
    script: Option<PathBuf>,
    recorder_instance: Option<String>,
    headless: bool,
    no_clipboard: bool,
    no_gpu: bool,
    hdr_copy_test: bool,
    light: bool,
    theme: Option<mdcap_model::settings::Theme>,
    standby: bool,
    low_memory: bool,
    precreate_overlay: bool,
    standby_recording_override: bool,
    inject: Option<Injection>,
}

impl Options {
    /// Whether somebody is there to read what went wrong.
    fn shows_problems(&self) -> bool {
        !self.headless && self.script.is_none() && self.inject.is_none()
    }

    /// The renderer of everything this capture shows, in the theme the settings ask for. The
    /// first frame needs neither, so the file is read when the settings are.
    fn draw(&self) -> Draw {
        renderer(self.light, self.theme)
    }
}

/// A renderer in a theme of the settings, with the system's contrast theme where one is on.
fn renderer(light: bool, theme: Option<mdcap_model::settings::Theme>) -> Draw {
    use mdcap_model::settings::Theme;
    let dark = match theme {
        _ if light => false,
        Some(Theme::Light) => false,
        Some(Theme::Dark) => true,
        Some(Theme::System) | None => mdshared_ui::platform::system_is_dark(),
    };
    Draw::system(dark, mdshared_ui::platform::system_high_contrast())
}

#[derive(Clone, Copy)]
enum Injection {
    /// A pointer of a known look where the system's is, for a machine that shows none.
    Pointer,
    WorkerPanic,
    Metadata,
    RebuildPanic,
    PreviewPanic,
    Repaint,
    Panic,
    Error,
    NoHeldFrame,
    LostHeldDuplication,
}

impl Options {
    fn hold_gpu(&self) -> bool {
        self.standby
            && !self.low_memory
            && !self.no_gpu
            && !self.headless
            && !self.precreate_overlay
            && self.inject.is_none()
    }
}

fn test_args(text: &str) -> Result<Vec<OsString>, String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for ch in text.chars() {
        if ch == '"' {
            quoted = !quoted;
        } else if ch.is_whitespace() && !quoted {
            if !current.is_empty() {
                args.push(std::mem::take(&mut current).into());
            }
        } else {
            current.push(ch);
        }
    }
    if quoted {
        return Err("Unclosed quote in MDCAP_TEST_ARGS".into());
    }
    if !current.is_empty() {
        args.push(current.into());
    }
    Ok(args)
}

fn parse(args: Vec<OsString>) -> Result<Options, String> {
    let mut options = Options::default();
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("Missing value for {}", flag.to_string_lossy()))
        };
        match flag.to_str() {
            Some("--library") => options.library = Some(value()?.into()),
            Some("--folder") => options.folder = Some(value()?.into()),
            Some("--mode") => {
                options.mode = Some(Mode::parse_available(&value()?.to_string_lossy())?)
            }
            Some("--after") => options.after = Some(After::parse(&value()?.to_string_lossy())?),
            Some("--presets") => {
                options.presets = Some(mdcap_model::presets::parse_list(
                    &value()?.to_string_lossy(),
                )?)
            }
            Some("--script") => options.script = Some(value()?.into()),
            Some("--recorder-instance") => {
                let instance = value()?.to_string_lossy().into_owned();
                if !mdcap::args::valid_instance(&instance) {
                    return Err("Invalid recorder instance".into());
                }
                options.recorder_instance = Some(instance);
            }
            Some("--inject") => {
                options.inject = Some(match value()?.to_str() {
                    Some("stand-in-pointer") => Injection::Pointer,
                    Some("panic-in-interact") => Injection::Panic,
                    Some("panic-in-library") => Injection::WorkerPanic,
                    Some("metadata-failure") => Injection::Metadata,
                    Some("panic-in-rebuild") => Injection::RebuildPanic,
                    Some("panic-in-preview") => Injection::PreviewPanic,
                    Some("repaint-failure") => Injection::Repaint,
                    Some("error-in-interact") => Injection::Error,
                    Some("no-held-frame") => Injection::NoHeldFrame,
                    Some("lost-held-duplication") => Injection::LostHeldDuplication,
                    _ => return Err("Unrecognised injection".into()),
                })
            }
            Some("--headless") => options.headless = true,
            Some("--no-clipboard") => options.no_clipboard = true,
            Some("--no-gpu") => options.no_gpu = true,
            Some("--hdr-copy-test") => options.hdr_copy_test = true,
            Some("--light") => options.light = true,
            Some("--standby") => options.standby = true,
            Some("--low-memory") => options.low_memory = true,
            Some("--precreate-overlay") => options.precreate_overlay = true,
            _ => return Err(format!("Unknown argument {}", flag.to_string_lossy())),
        }
    }
    if (options.headless || options.script.is_some() || options.inject.is_some())
        && (!options.no_clipboard || options.library.is_none() || options.folder.is_none())
    {
        return Err("Test runs require --no-clipboard and explicit test directories".into());
    }
    if options.presets.is_some() && options.script.is_none() {
        return Err("The presets come from the settings file except in a script".into());
    }
    if options.hdr_copy_test && (options.script.is_none() || !options.no_clipboard) {
        return Err("The HDR copy test requires --script and --no-clipboard".into());
    }
    if options.recorder_instance.is_some()
        && options.script.is_none()
        && !(options.standby
            && options.no_clipboard
            && options.library.is_some()
            && options.folder.is_some())
    {
        return Err("A recorder instance requires scripted or isolated standby arguments".into());
    }
    if options.precreate_overlay
        && (!options.standby
            || !options.no_clipboard
            || options.library.is_none()
            || options.folder.is_none())
    {
        return Err("The hidden-window experiment requires isolated standby test arguments".into());
    }
    Ok(options)
}

fn send(message: FromChild) -> io::Result<()> {
    send_line(&message.encode())
}

fn send_line(line: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(line.as_bytes())?;
    stdout.flush()
}

fn with_test_args(args: Vec<OsString>, env: &str) -> Result<Options, String> {
    let mut opts = parse(
        test_args(env)?
            .into_iter()
            .chain(args.iter().cloned())
            .collect(),
    )?;
    if !opts.no_clipboard || opts.library.is_none() || opts.folder.is_none() {
        return Err("MDCAP_TEST_ARGS requires --no-clipboard and explicit test directories".into());
    }
    if opts.standby {
        opts.standby_recording_override = parse(args).map_or(true, |cli| {
            !cli.standby
                || opts.library != cli.library
                || opts.recorder_instance != cli.recorder_instance
                || opts.folder != cli.folder
                || opts.no_clipboard != cli.no_clipboard
                || opts.script != cli.script
        });
    }
    Ok(opts)
}

pub(crate) fn run(args: Vec<OsString>) -> i32 {
    if args == [OsString::from("--selftest")] {
        return crate::selftest::run(None);
    }
    let options = match std::env::var("MDCAP_TEST_ARGS") {
        Ok(env) => with_test_args(args, &env),
        Err(std::env::VarError::NotPresent) => parse(args),
        Err(error) => Err(error.to_string()),
    };
    let mut options = match options {
        Ok(options) => options,
        Err(reason) => {
            let _ = send(FromChild::Failed { reason });
            return exit::BAD_ARGUMENTS;
        }
    };
    options.low_memory |= std::env::var_os("MDCAP_LOW_MEMORY").as_deref() == Some("1".as_ref());
    // The library cleaner yields to a capture from its first moment. A standby child idles
    // for hours and is foreground work only from its capture line on, so it announces there.
    let foreground = (!options.standby).then(mdcap_library::presence::announce);
    let hidden = if options.precreate_overlay {
        match display_bounds().and_then(|displays| HiddenSurfaces::prepare(&displays)) {
            Ok(windows) => Some(windows),
            Err(error) => {
                let _ = send(FromChild::Failed {
                    reason: format!("Pre-create hidden overlay: {error}"),
                });
                return exit::FAILED;
            }
        }
    } else {
        None
    };
    // The standby GPU starts only after Ready, on its own thread. See warm_start.rs.
    let mut warm = Ok(None);
    let mut received = None;
    let mut parsed = None;
    let stamp = if options.standby {
        let request = (|| -> ResultBox<Option<ToChild>> {
            warm = warm_start::announce_then(|| send(FromChild::Ready), || start_warm(&options))?;
            let mut line = String::new();
            if io::stdin().lock().take(64 * 1024).read_line(&mut line)? == 0 {
                return Ok(None);
            }
            received = Clock::new().ok().map(Clock::now);
            if !line.ends_with('\n') {
                return Err("Incomplete standby command".into());
            }
            let decoded = ToChild::decode(&line)?;
            parsed = Clock::new().ok().map(Clock::now);
            Ok(Some(decoded))
        })();
        match request {
            Ok(Some(ToChild::Shot {
                mode,
                after,
                hotkey_qpc,
            })) => {
                options.mode = Some(mode);
                options.after = Some(after);
                Some(hotkey_qpc)
            }
            // A cancel with no pick to cancel leaves, like quit: the resident sends it only
            // after a record line.
            Ok(None | Some(ToChild::Quit | ToChild::Cancel)) => {
                drop(warm);
                warm_start::remove_live_markers();
                return exit::OK;
            }
            Err(error) => {
                let _ = send(FromChild::Failed {
                    reason: error.to_string(),
                });
                drop(warm);
                warm_start::remove_live_markers();
                return exit::PROTOCOL;
            }
        }
    } else {
        None
    };
    // A standby child reaches this line only with its capture line.
    let foreground = foreground.unwrap_or_else(mdcap_library::presence::announce);
    let mut staying = Staying::new(options.standby && options.script.is_none(), foreground);
    let stored = Mutex::new(None);
    let live_workers = LiveWorkers::default();
    let recovery_root = options.library.clone();
    // The role owns this process. Report panics after windows and workers have unwound.
    std::panic::set_hook(Box::new(|_| {}));
    // After a panic `staying` is only dropped.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        take(
            options,
            stamp,
            (received, parsed),
            &stored,
            hidden,
            warm,
            (&live_workers, &mut staying),
        )
    }));
    let told = matches!(&result, Ok(Err(error)) if error.is::<Told>());
    let reason = match result {
        Ok(Ok(())) => None,
        Ok(Err(error)) => Some(error.to_string()),
        Err(panic) => Some(format!(
            "Capture interrupted: {}",
            panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unexpected panic")
        )),
    };
    let stored = stored.into_inner().unwrap_or_else(|e| e.into_inner());
    let status = if let Some(reason) = reason {
        if !told {
            let _ = send_line(&failed_line(reason, stored.as_deref()));
        }
        exit::FAILED
    } else {
        exit::OK
    };
    let joined = join_live_workers(
        &mut live_workers.lock().unwrap_or_else(|e| e.into_inner()),
        Instant::now() + LIVE_EXIT_GRACE,
    );
    if !joined {
        let message =
            "Live capture worker missed the 500 ms shutdown deadline; terminating capture child";
        eprintln!("{message}");
        if let (Some(id), Ok(root)) = (
            stored,
            recovery_root.map_or_else(mdcap_library::default_root, Ok),
        ) && let Ok(mut log) = std::fs::OpenOptions::new()
            .append(true)
            .open(root.join("log").join(format!("shot-{id}.log")))
        {
            let _ = writeln!(log, "\n{message}");
        }
        warm_start::remove_live_markers();
        mdcap_capture::terminate_shot_process(status as u32);
    }
    warm_start::remove_live_markers();
    crate::recognise::finish_opening();
    status
}

type LiveWorkers = Arc<Mutex<Vec<thread::JoinHandle<()>>>>;

/// The standby build: `None` inside means no HDR output, so nothing is held.
type WarmSlot =
    Result<Option<warm_start::WarmStart<Option<warm_start::Background<Warm>>>>, HeldMiss>;

/// Starts the standby GPU in the background, unless this child must not hold it or earlier
/// children died in driver work. See warm_start.rs for the marker policy.
fn start_warm(options: &Options) -> WarmSlot {
    if !options.hold_gpu() {
        return Ok(None);
    }
    let markers = options
        .library
        .clone()
        .map_or_else(mdcap_library::default_root, Ok)
        .ok()
        .map(|root| root.join("standby"));
    Ok(Some(warm_start::WarmStart::spawn_classified(
        markers.as_deref(),
        Warm::hdr_present,
        |abandoned, phase| {
            // On an SDR-only system nothing is held: the GDI copy is already exact.
            Warm::hdr_only_unless(abandoned, phase)
        },
    )))
}

/// How long the key may wait for the held frame to be acquired and staged.
const FREEZE_LIMIT: Duration = Duration::from_millis(60);

/// Why the held GPU frame was not used, as a short countable kind and a detail.
#[derive(Clone, Debug)]
struct HeldMiss {
    kind: &'static str,
    detail: String,
    late: Option<Arc<Mutex<Option<LateAcquire>>>>,
}

type LateAcquire = mpsc::Receiver<(Instant, Result<HeldLease, KeyFrameError>)>;

impl HeldMiss {
    fn new(kind: &'static str, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
            late: None,
        }
    }

    fn fallback_ready(&self) -> bool {
        let Some(late) = &self.late else { return true };
        let mut late = late.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rx) = late.as_ref() else { return true };
        match rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => false,
            Ok(_) | Err(mpsc::TryRecvError::Disconnected) => {
                *late = None;
                true
            }
        }
    }

    fn notify_late(&self, sender: std::sync::Weak<mpsc::Sender<Request>>) {
        let Some(late) = &self.late else { return };
        let mut slot = late.lock().unwrap_or_else(|e| e.into_inner());
        let Some(original) = slot.take() else { return };
        let (forward, receive) = mpsc::channel();
        *slot = Some(receive);
        thread::spawn(move || {
            if let Ok(result) = original.recv() {
                let _ = forward.send(result);
            }
            drop(forward);
            if let Some(sender) = sender.upgrade() {
                let _ = sender.send(Request::GpuReady);
            }
        });
    }

    fn key_frame(error: &KeyFrameError) -> Self {
        let kind = match error {
            KeyFrameError::NoFrame => "no-frame",
            KeyFrameError::Lost | KeyFrameError::LostDetail(_) => "lost",
            KeyFrameError::Failed(_) => "failed",
        };
        Self::new(kind, error.to_string())
    }
}

impl std::fmt::Display for HeldMiss {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.detail)
    }
}

type ReadResult = (Instant, Result<Vec<LiveFrame>, String>);
type ReadRequest = (Vec<Rect>, Arc<AtomicBool>, mpsc::Sender<ReadResult>);

/// A staged frame remains on the GPU worker until read or abandoned.
#[derive(Clone)]
struct HeldLease {
    bounds: Vec<Rect>,
    acquired: u64,
    read: mpsc::Sender<ReadRequest>,
    failures: Vec<(Rect, bool, KeyFrameError)>,
    /// Where each HDR output's key image came from and the standby start's copy cost.
    source: String,
    /// Every HDR output whose key image is not a frame acquired at the key, and whether the
    /// key's GDI original matched its startup copy's tiles.
    copies: Vec<CopyCheck>,
}

/// A startup copy and its verdict: `None` until [`HeldLease::verify_copies`] has run.
#[derive(Clone)]
struct CopyCheck {
    copy: mdcap_capture::Unproven,
    verdict: Option<Result<(), String>>,
}

impl HeldLease {
    fn matches(&self, displays: &[Rect]) -> bool {
        self.bounds.len() == displays.len() && displays.iter().all(|r| self.bounds.contains(r))
    }

    /// Decides every startup copy from the GDI original, before any GPU read: the copy stands
    /// for the key only if the original's tiles hash exactly like the GDI copies taken around
    /// it at standby start. Both are GDI, so tonal differences between HDR and GDI composition
    /// do not matter, and a mismatch starts the rebuild at once, as `no-frame` did before the
    /// copy. The selection is not known yet, so the whole output is compared.
    fn verify_copies(&mut self, gdi: &[u32], bounds: Rect) {
        for check in &mut self.copies {
            let copy = &check.copy;
            let name = &copy.name;
            let now = mdcap_capture::tile_hashes(copy.display, bounds, gdi);
            check.verdict = Some(match (&copy.tiles, now) {
                (None, _) => Err(format!("no tile record for the startup copy of {name}")),
                (_, None) => Err(format!("the GDI original does not cover {name}")),
                (Some(then), Some(now)) => match then.differing(&now) {
                    Some((0, _)) => Ok(()),
                    Some((changed, tiles)) => Err(format!(
                        "{name} changed since the standby start in {changed} of {tiles} tiles"
                    )),
                    None => Err(format!("{name} changed shape since the standby start")),
                },
            });
        }
    }

    /// Why a read of `displays` may not use the held frame: a selected startup copy that did
    /// not match, or that was never checked (fail closed).
    fn copy_miss(&self, displays: &[Rect]) -> Option<HeldMiss> {
        self.copies
            .iter()
            .filter(|check| displays.contains(&check.copy.display))
            .find_map(|check| match &check.verdict {
                Some(Ok(())) => None,
                Some(Err(reason)) => Some(HeldMiss::new("copy-mismatch", reason.clone())),
                None => Some(HeldMiss::new(
                    "copy-mismatch",
                    format!(
                        "the startup copy of {} was not checked against the GDI original",
                        check.copy.name
                    ),
                )),
            })
    }
}

type HeldFrame = Result<Option<HeldLease>, HeldMiss>;

/// The key's held-frame acquire: decided at once, or running on a helper thread.
enum HeldStart {
    Decided(HeldFrame),
    Acquiring(warm_start::Bounded<Result<HeldLease, KeyFrameError>>),
}

impl HeldStart {
    /// Starts the acquire without waiting. Warm moves to the helper thread with its held marker,
    /// which is released when the acquire returns.
    fn start(warm: WarmSlot, clock: Clock, key: u64) -> Self {
        let start = match warm {
            Ok(Some(start)) => start,
            Ok(None) => return Self::Decided(Ok(None)),
            Err(miss) => return Self::Decided(Err(miss)),
        };
        let taken = start.take();
        drop(start);
        match taken {
            Err(detail) => {
                let kind = if detail.starts_with("degraded:") {
                    "degraded"
                } else if detail.contains("still starting") {
                    "starting"
                } else {
                    "failed"
                };
                Self::Decided(Err(HeldMiss::new(kind, detail)))
            }
            Ok((None, _)) => Self::Decided(Err(HeldMiss::new(
                "sdr",
                "no HDR output; the GDI copy is exact",
            ))),
            Ok((Some(warm), _)) => {
                Self::Acquiring(warm_start::Bounded::spawn(FREEZE_LIMIT, move |cancel| {
                    let (send, receive) = mpsc::channel();
                    // The builder owns Warm and every native object until its final release.
                    let flag = Arc::clone(&cancel);
                    warm.run(move |warm, mut marker| {
                        if let Some(marker) = &mut marker {
                            marker.phase("acquire");
                        }
                        let frame = warm.freeze(clock, key, &flag);
                        match frame {
                            Ok(frame) => {
                                let (read, requests) = mpsc::channel::<ReadRequest>();
                                let lease = HeldLease {
                                    bounds: frame.bounds(),
                                    acquired: frame.acquired,
                                    read,
                                    failures: frame.failures(),
                                    source: frame.describe(),
                                    copies: frame
                                        .unproven()
                                        .into_iter()
                                        .map(|copy| CopyCheck {
                                            copy,
                                            verdict: None,
                                        })
                                        .collect(),
                                };
                                let sent = send.send(Ok(lease)).is_ok();
                                if let Some(marker) = &mut marker {
                                    marker.phase("");
                                }
                                while sent && let Ok((displays, cancel, result)) = requests.recv() {
                                    if let Some(marker) = &mut marker {
                                        marker.phase("read");
                                    }
                                    let frames = frame.read_selected(&displays, &cancel);
                                    let completed = Instant::now();
                                    warm_start::send_then(result, (completed, frames), || {
                                        if let Some(marker) = &mut marker {
                                            marker.phase("");
                                        }
                                    });
                                }
                                if let Some(marker) = &mut marker {
                                    marker.phase("release");
                                }
                                drop(frame);
                            }
                            Err(error) => {
                                warm_start::failed_attempt(send, Err(error), &mut marker);
                            }
                        }
                        drop(marker);
                    })
                    .map_err(KeyFrameError::Failed)?;
                    receive
                        .recv()
                        .map_err(|_| KeyFrameError::Failed("standby GPU worker stopped".into()))?
                }))
            }
        }
    }

    /// Collects the acquire, waiting at most until [`FREEZE_LIMIT`] after it started.
    fn collect(self) -> HeldFrame {
        match self {
            Self::Decided(held) => held,
            Self::Acquiring(pending) => {
                let frame = pending.collect_keep().map_err(|(detail, late)| {
                    let kind = if detail.starts_with("exceeded") {
                        "timeout"
                    } else {
                        "failed"
                    };
                    let mut miss = HeldMiss::new(kind, format!("held frame acquire {detail}"));
                    miss.late = late.map(|rx| Arc::new(Mutex::new(Some(rx))));
                    miss
                })?;
                frame.map(Some).map_err(|error| HeldMiss::key_frame(&error))
            }
        }
    }
}

const LIVE_EXIT_GRACE: Duration = Duration::from_millis(500);

fn join_live_workers(workers: &mut Vec<thread::JoinHandle<()>>, deadline: Instant) -> bool {
    while let Some(worker) = workers.last() {
        match mdcap_capture::wait_for_live_worker(
            worker,
            deadline.saturating_duration_since(Instant::now()),
        ) {
            Ok(true) => {
                if workers.pop().unwrap().join().is_err() {
                    eprintln!("Live capture worker panicked before shutdown");
                }
            }
            Ok(false) => return false,
            Err(error) => {
                eprintln!("Could not wait for live capture worker: {error}");
                return false;
            }
        }
    }
    true
}

fn failed_line(reason: String, id: Option<&str>) -> String {
    let mut line = FromChild::Failed { reason }.encode();
    if let Some(id) = id {
        line.pop();
        line.push('\t');
        line.push_str(id);
        line.push('\n');
    }
    line
}

/// A failure the resident has been told of. It is told before the user reads about it, because a
/// notice can stay for as long as they like and the next key must not wait for that.
#[derive(Debug)]
struct Told(String);

impl Told {
    /// Tells the resident, and gives back what ends the capture as a failed one.
    fn tell(reason: String, id: Option<&str>) -> Box<dyn std::error::Error> {
        match send_line(&failed_line(reason.clone(), id)) {
            Ok(()) => Self(reason).into(),
            Err(error) => error.into(),
        }
    }
}

/// Waits until `visible` was written, so that how the capture ended is said after it.
fn said_visible(written: Option<Receiver<io::Result<()>>>) {
    if let Some(written) = written {
        let _ = written.recv();
    }
}

impl std::fmt::Display for Told {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Told {}

/// What the worker answers about recognised text it was given for the clipboard.
const TEXT_COPIED: &str = "Text copied";
const TEXT_NOT_COPIED: &str = "The text could not be copied: the clipboard is in use";

type ResultBox<T> = Result<T, Box<dyn std::error::Error>>;

struct Pick {
    action: Action,
    /// Whether the user themselves closed the overlay (Esc, right click, the close button,
    /// Alt+F4). False for every pick the program made up: a lost overlay or input channel, a
    /// display change, a quiet or headless capture.
    user_cancel: bool,
    rect: Option<Rect>,
    rounded: Option<mdcap_model::overlay::Rounded>,
    /// The line a freeform selection keeps the inside of.
    outline: Option<mdcap_model::outline::Outline>,
    window: Option<(usize, u32)>,
    repeat: Option<RepeatRegion>,
    picture: live::PickedPicture,
    objects: mdcap_library::annotations::Document,
    snapshot: Option<Box<annotate::Snapshot>>,
}

impl Pick {
    fn freeze(&mut self, snapshot: annotate::Snapshot) {
        self.rect = Some(snapshot.rect);
        self.rounded = snapshot.rounded;
        self.outline.clone_from(&snapshot.outline);
        self.repeat.clone_from(&snapshot.repeat);
        self.snapshot = Some(Box::new(snapshot));
    }
}

enum Request {
    Log(String),
    Interest(hdr::Interest),
    Colour(String),
    /// Recognised text the user copied. It goes to the clipboard and nowhere else.
    Text(String),
    /// A scrolling capture's file for its rows, or its finished page.
    Scroll(scroll::Ask),
    GpuReady,
    Pick(Pick, Instant),
}

struct Requests<'a> {
    sender: Arc<mpsc::Sender<Request>>,
    trace: &'a Trace,
    submitted: bool,
}

impl Requests<'_> {
    fn log(&self, line: String) {
        let _ = self.sender.send(Request::Log(line));
    }
    fn submit(mut self, pick: Pick) {
        let confirmed = Instant::now();
        self.log(self.trace.line());
        self.submitted = true;
        let _ = self.sender.send(Request::Pick(pick, confirmed));
    }
}

impl Drop for Requests<'_> {
    fn drop(&mut self) {
        if !self.submitted {
            self.log(self.trace.line());
        }
    }
}

/// Whether this action is the user closing the overlay with this input of theirs.
fn user_cancel(action: Action, event: Event) -> bool {
    action == Action::Cancel
        && matches!(
            event,
            Event::Right
                | Event::Up(..)
                | Event::Key(mdcap_capture::Key::Escape | mdcap_capture::Key::Close)
        )
}

/// Whether an event may count as the user's own input. A scripted event stands in for the
/// user only in a test build; a release build never gives a capture the shorter life on a
/// script's word.
fn speaks_for_the_user(from_script: bool, test_build: bool) -> bool {
    !from_script || test_build
}

/// How the overlay closes: a cancel keeps a selection the user drew on. The captured pointer
/// alone is no such work, whatever it took to show it.
fn closing(action: Action, objects: &mdcap_library::annotations::Document) -> Action {
    if action == Action::Cancel && crate::annotation::pointer::marked(objects) {
        Action::Keep
    } else {
        action
    }
}

impl Options {
    fn immediate(&self) -> bool {
        matches!(self.after, Some(After::Quiet | After::AutoCopy))
    }
}

/// Whether an event ends a quiet capture that has a selection now. Enter does when it was what
/// `placed` the preset in hand, as the click that places one does; it also takes a typed size,
/// which can still be moved.
fn finishes_quiet(event: Event, placed: bool) -> bool {
    // Both immediate modes use the same confirmation events.
    use mdcap_capture::Key;
    match event {
        Event::Up(..) | Event::Key(Key::Window | Key::Full) => true,
        Event::Key(Key::Enter) => placed,
        _ => false,
    }
}

/// The pick that stands in when the overlay's side is gone without having picked. It ends
/// the capture like a cancel but is not the user's: nothing here says they meant to.
fn lost_pick() -> Pick {
    Pick {
        action: Action::Cancel,
        user_cancel: false,
        rect: None,
        rounded: None,
        outline: None,
        window: None,
        repeat: None,
        picture: live::PickedPicture::Key,
        objects: Default::default(),
        snapshot: None,
    }
}

/// What ends the overlay after a scrolling capture: the page is the capture's picture already,
/// and only the action is left to be done.
fn page_pick(action: Action) -> Pick {
    Pick {
        action,
        ..lost_pick()
    }
}

/// The line that gives a screenshot the shorter "not used" lifetime, for an explicit cancel
/// by the user that left no selection and for nothing else.
fn user_cancel_mark(
    action: Action,
    by_user: bool,
    final_rect: Option<Rect>,
) -> Option<&'static str> {
    (by_user && action == Action::Cancel && final_rect.is_none())
        .then_some(mdcap_library::USER_CANCEL)
}

fn quiet_pick(rect: Option<Rect>) -> Pick {
    Pick {
        action: if rect.is_some() {
            Action::Quiet
        } else {
            Action::NoWindow
        },
        user_cancel: false,
        rect,
        rounded: None,
        outline: None,
        window: None,
        repeat: None,
        picture: live::PickedPicture::Key,
        objects: Default::default(),
        snapshot: None,
    }
}

struct Report {
    id: String,
    confirmed: Instant,
    outcome: Outcome,
    notice: String,
    failure: Option<String>,
    /// The capture is in the library with a selection, so there is something to open.
    opens: bool,
    thumbnail: Option<ShotThumbnail>,
    drag: Option<mdcap_library::annotations::VerifiedOutput>,
}

struct ShotThumbnail {
    image: mdshared_text::image::Image,
    prepared: mdcap_library::annotations::VerifiedOutput,
}

struct Trace {
    before: usize,
    messages: u32,
    pixels_ms: u32,
}

impl Trace {
    fn line(&self) -> String {
        format!(
            "pixels_ms={} foreground_before={} foreground_after={} activation_messages={}",
            self.pixels_ms,
            self.before,
            foreground(),
            activation_count().saturating_sub(self.messages)
        )
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        eprintln!("{}", self.line());
    }
}

struct RunTime {
    clock: Clock,
    visible: u64,
    quiet: bool,
    scripted: bool,
}

struct Frozen {
    pixels: ShotPixels,
    source: mdcap_capture::Source,
    bounds: Rect,
    coverage: Vec<Rect>,
    region_displays: Vec<RegionDisplay>,
    pointer: Option<Pt>,
    displays: String,
    cursor: Option<mdshared_text::image::Image>,
    windows: Vec<Rect>,
}

#[derive(Clone)]
enum ShotPixels {
    Capture(FrozenPixels),
    #[cfg(test)]
    Fixture(Arc<[u32]>),
}

impl AsRef<[u32]> for ShotPixels {
    fn as_ref(&self) -> &[u32] {
        match self {
            Self::Capture(pixels) => pixels.as_ref(),
            #[cfg(test)]
            Self::Fixture(pixels) => pixels,
        }
    }
}

/// The recording picker hands the accepted take to the independent recorder.
fn record_library(options: &Options) -> ResultBox<PathBuf> {
    if options.standby_recording_override {
        return Err(
            "MDCAP_TEST_ARGS cannot override the resident's standby recording arguments".into(),
        );
    }
    match (&options.library, &options.recorder_instance) {
        (Some(root), Some(_)) => Ok(root.clone()),
        (None, None) if !options.no_clipboard => Ok(mdcap_library::default_root()?),
        _ => Err("Isolated recording requires both --library and --recorder-instance".into()),
    }
}

#[derive(Clone)]
struct RecordingOutput(mpsc::Sender<(FromChild, Option<mpsc::SyncSender<()>>)>);

impl RecordingOutput {
    fn send(&self, message: FromChild) -> io::Result<()> {
        self.enqueue(message, None)
    }

    fn enqueue(&self, message: FromChild, flushed: Option<mpsc::SyncSender<()>>) -> io::Result<()> {
        self.0
            .send((message, flushed))
            .map_err(|_| io::ErrorKind::BrokenPipe.into())
    }

    fn publish(&self, message: FromChild, deadline: std::time::Instant) -> io::Result<()> {
        let (flushed, written) = mpsc::sync_channel(1);
        self.enqueue(message, Some(flushed))?;
        written
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => io::ErrorKind::TimedOut.into(),
                mpsc::RecvTimeoutError::Disconnected => io::ErrorKind::BrokenPipe.into(),
            })
    }
}

fn recording_output(
    mut write: impl FnMut(FromChild) -> io::Result<()> + Send + 'static,
) -> (RecordingOutput, mpsc::Receiver<io::Result<()>>) {
    let (sender, receiver) = mpsc::channel();
    let (finished, done) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let result = receiver.into_iter().try_for_each(
            |(message, flushed): (_, Option<mpsc::SyncSender<()>>)| {
                write(message)?;
                if let Some(flushed) = flushed {
                    let _ = flushed.send(());
                }
                Ok(())
            },
        );
        let _ = finished.send(result);
    });
    (RecordingOutput(sender), done)
}

/// How long the picker waits at its end for the resident to take its last lines. The resident
/// reads within 50 ms even with its menu open, so only a resident that has stopped reading
/// altogether runs this out.
const OUTPUT_DRAIN: Duration = Duration::from_secs(10);

/// Read the resident's lines while the picker runs, and report each cancel request. Ends at
/// end of input, at `quit`, at a line that is not the resident's, or when nobody listens.
fn cancel_requests(input: impl io::BufRead, asked: &mpsc::Sender<()>) {
    for line in input.lines() {
        match line.as_deref().map(mdcap_proto::ToChild::decode) {
            Ok(Ok(mdcap_proto::ToChild::Cancel)) => {
                if asked.send(()).is_err() {
                    return;
                }
            }
            // A second capture line cannot be served by this child; it is ignored.
            Ok(Ok(mdcap_proto::ToChild::Shot { .. })) => {}
            _ => return,
        }
    }
}

fn record(options: &Options, stamp: Option<u64>, staying: &mut Staying) -> ResultBox<()> {
    let root = record_library(options)?;
    let (output, written) = recording_output(send);
    let mut recorder = recorder_client::Client::new(
        root.clone(),
        options.recorder_instance.clone(),
        output.clone(),
    );
    // The resident can ask a standby picker to cancel. Standard input is read for that only
    // in standby: a direct start has no resident on the other end.
    let cancel = options.standby.then(|| {
        let (asked, requests) = mpsc::channel();
        thread::spawn(move || cancel_requests(io::stdin().lock(), &asked));
        requests
    });
    let mut left = pick::Left::default();
    let outcome = pick::run(
        pick::RunOptions {
            mode: options.mode.clone().unwrap_or(Mode::Record),
            library: root,
            light: options.light,
            script: options.script.clone(),
            stamp,
            cancel,
            instance: options.recorder_instance.clone(),
        },
        &mut recorder,
        &mut left,
    );
    let result: ResultBox<()> = match outcome {
        Ok(pick::Outcome::Cancelled) => output
            .send(FromChild::record_cancelled())
            .map_err(|e| e.to_string().into()),
        Ok(pick::Outcome::Decision(_)) => match recorder.capture_id() {
            Some(id) => output
                .send(FromChild::Done {
                    id: id.to_text(),
                    outcome: Outcome::RecordingStarted,
                })
                .map_err(|e| e.to_string().into()),
            None => Err("Recorder did not confirm its reservation".into()),
        },
        Err(error) => Err(error),
    };
    drop(recorder);
    drop(output);
    if let Some(follow) = left.follow
        && let Err(error) = follow_up(follow, options)
    {
        eprintln!("record picker: {error}");
    }
    match written.recv_timeout(OUTPUT_DRAIN) {
        Ok(Err(error)) => return Err(error.into()),
        Ok(Ok(())) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
        // The resident has not taken the picker's last lines. Nothing more can be told to it
        // through the pipe, so leave: the exit is what frees Record again. The recorder, if
        // it took the Accept, owns its take and the resident already holds its identity.
        Err(mpsc::RecvTimeoutError::Timeout) => {
            eprintln!(
                "record picker: the resident did not read the last lines within {} s \
                 (the pick {}); exiting",
                OUTPUT_DRAIN.as_secs(),
                if result.is_ok() {
                    "had ended normally"
                } else {
                    "had failed"
                }
            );
            warm_start::remove_live_markers();
            std::process::exit(mdcap_proto::exit::FAILED);
        }
    }
    match (result, left.problem) {
        (Err(error), Some(problem)) => {
            let told = Told::tell(error.to_string(), None);
            problem.hold(staying, || true)?;
            Err(told)
        }
        (result, _) => result,
    }
}

/// What this capture takes from the settings.
struct CaptureSettings {
    theme: mdcap_model::settings::Theme,
    after: After,
    copy: Result<crate::folder_copy::Plan, String>,
    presets: Vec<mdcap_model::settings::Preset>,
}

/// This capture's after-action, folder-copy plan and size presets, read once from the settings.
///
/// A scripted or headless run reads no settings: it names its folder on the command line.
/// Otherwise the plan exists only when the settings file decides it beyond doubt
/// ([`crate::folder_copy::plan`]); the error is why the capture stays in the library only.
fn capture_settings(options: &Options) -> CaptureSettings {
    let only = |copy| CaptureSettings {
        theme: mdcap_model::settings::Theme::System,
        after: After::Annotate,
        copy,
        presets: Vec::new(),
    };
    if options.script.is_some() || options.headless {
        let plan = crate::folder_copy::resolve(
            &crate::folder_copy::scripted(),
            false,
            options.folder.as_deref(),
            mdcap_library::default_folder,
        )
        .map_err(|error| error.to_string());
        return only(plan);
    }
    let store = match mdcap_settings::Store::for_run(
        options.library.as_deref(),
        options.recorder_instance.as_deref(),
    ) {
        Ok(store) => store,
        Err(error) => return only(Err(error.to_string())),
    };
    let (theme, after, presets) = store.load().map(|loaded| loaded.effective(None)).map_or(
        (
            mdcap_model::settings::Theme::System,
            After::Annotate,
            Vec::new(),
        ),
        |settings| {
            let after = settings.resolve_after(After::AsSetting);
            (settings.theme, after, settings.presets)
        },
    );
    let copy = crate::folder_copy::plan(&store, false, options.folder.as_deref(), || {
        // A named run keeps its copies inside its own library.
        match (&options.library, store.contained()) {
            (Some(root), true) => Ok(root.join("exports")),
            _ => mdcap_library::default_folder(),
        }
    });
    CaptureSettings {
        theme,
        after,
        copy,
        presets,
    }
}

fn take(
    mut options: Options,
    mut stamp: Option<u64>,
    (received, parsed): (Option<u64>, Option<u64>),
    stored_id: &Mutex<Option<String>>,
    mut hidden: Option<HiddenSurfaces>,
    warm: WarmSlot,
    (live_workers, staying): (&LiveWorkers, &mut Staying),
) -> ResultBox<()> {
    if matches!(options.mode, Some(Mode::Record | Mode::RecordLastRegion)) {
        return record(&options, stamp, staying);
    }
    let mut delayed = None;
    if let Some(Mode::SelectAfterDelay(seconds)) = options.mode {
        delayed = Some(seconds);
        let clock = Clock::new()?;
        let order = delay::run(
            seconds,
            stamp.unwrap_or_else(|| clock.now()),
            clock,
            delay::Setup {
                light: options.light,
                visible: !options.headless,
                keys: !options.headless && options.script.is_none() && options.inject.is_none(),
                standby: options.standby,
            },
        )?;
        let Some(order) = order else {
            // No picture was taken, so there is no capture to name or to keep.
            return Ok(send(FromChild::record_cancelled())?);
        };
        options.mode = Some(order.mode);
        if order.after.is_some() {
            options.after = order.after;
        }
        stamp = Some(order.stamp);
    }
    if matches!(options.after, None | Some(After::AsSetting)) {
        let settings = capture_settings(&options);
        options.theme = Some(settings.theme);
        options.after = Some(settings.after);
        options.folder_copy = Some(settings.copy);
        options.presets.get_or_insert(settings.presets);
    }
    let mode = options.mode.as_ref().unwrap_or(&Mode::Select);
    if !matches!(
        mode,
        Mode::Select
            | Mode::Preset(_)
            | Mode::Scroll
            | Mode::Window
            | Mode::Display
            | Mode::AllDisplays
            | Mode::LastRegion
    ) || options.headless && matches!(mode, Mode::Preset(_) | Mode::Scroll)
    {
        return Err(format!("Mode {} cannot be taken here", mode.to_text()).into());
    }
    let clock = Clock::new()?;
    let start = stamp.unwrap_or_else(|| clock.now());
    let open_editor = options.after == Some(After::OpenEditor);
    // A scrolled page is offered when it is there, whatever a selection is used for.
    let mut quiet = options.immediate() && *mode != Mode::Scroll;
    let mut needs_overlay = !options.headless && (!(quiet || open_editor) || mode.aims());
    let profile = std::env::var_os("MDCAP_PROFILE").is_some() && options.script.is_some();
    let begin_keys = clock.now();
    let early =
        EarlyKeys::register(needs_overlay && options.script.is_none() && options.inject.is_none());
    if profile {
        EarlyKeys::measure_spare_keys();
    }
    let capture_started = clock.now();
    let early_keys_us = clock.us(begin_keys, capture_started);
    let root = options
        .library
        .clone()
        .map_or_else(mdcap_library::default_root, Ok)?;
    // The GDI copy is the durable original: take it before any held GPU work. See NOTES.md.
    let capture = Capture::take(clock)?;
    // Resident commands already carry the resolved after-action. Read this take's
    // output settings only after freezing the key-time desktop.
    if options.folder_copy.is_none() {
        let settings = capture_settings(&options);
        options.theme = Some(settings.theme);
        options.folder_copy = Some(settings.copy);
        options.presets.get_or_insert(settings.presets);
    }
    let presets = options.presets.take().unwrap_or_default();
    let cleanup_root = root.clone();
    let cleanup_folder = options
        .folder_copy
        .as_ref()
        .and_then(|copy| copy.as_ref().ok())
        .and_then(|copy| copy.target.as_ref().map(|target| target.folder.clone()));
    let gpu_flights = Arc::new(Mutex::new(Vec::<hdr::Flight>::new()));
    let cleanup_flights = Arc::clone(&gpu_flights);
    let cleanup_live = Arc::clone(live_workers);
    // Declared outside the writer and input scopes so their work has unwound before recovery.
    let mut recovery = RecoverOnExit {
        stored_id,
        recover: Some(move || {
            bounded_recovery(
                move || {
                    cleanup_flights
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .iter()
                        .all(hdr::Flight::is_finished)
                        && cleanup_live
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .iter()
                            .all(thread::JoinHandle::is_finished)
                },
                move |deadline| {
                    if let Err(error) = mdcap_library::recover_until(
                        &cleanup_root,
                        cleanup_folder.as_deref(),
                        deadline,
                    ) {
                        eprintln!("Library recovery: {error}");
                    }
                },
            )
        }),
    };
    let bounds = capture.rect;
    let mut warnings = Vec::new();
    let flushed = capture.flush(clock);
    let flushed = if matches!(options.inject, Some(Injection::Metadata)) {
        Err("injected GDI flush failure".into())
    } else {
        flushed.map_err(|e| e.to_string())
    };
    let flush_us = best_effort(flushed, "GDI flush", 0, &mut warnings);
    let pixels = capture.share();
    let wake = Wake::current();
    let origin = (!matches!(options.inject, Some(Injection::Metadata)))
        .then(|| (foreground(), mdcap_capture::pointer_position()));
    thread::scope(|early_scope| -> ResultBox<()> {
        let (stored_tx, stored_rx) = mpsc::channel();
        let (start_pixels, start_root) = (pixels.clone(), root.clone());
        let inject_metadata = matches!(options.inject, Some(Injection::Metadata));
        let ((), held) = warm_start::writer_then_held(
            || {
                early_scope.spawn(move || {
                    let result = durable_original(
                        &start_root,
                        start_pixels.as_ref(),
                        bounds,
                        clock,
                        start,
                        inject_metadata,
                        origin,
                    )
                    .map_err(|error| error.to_string());
                    if let Ok(commit) = &result {
                        *stored_id.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(commit.stored.id.to_text());
                    }
                    let _ = stored_tx.send(result);
                    wake.post();
                });
            },
            // Only now, with the original on its way to disk, touch the held GPU frame. The
            // acquire runs beside the overlay and is collected after it is shown.
            || match options.inject {
                Some(Injection::NoHeldFrame) => {
                    HeldStart::Decided(Err(HeldMiss::key_frame(&KeyFrameError::NoFrame)))
                }
                Some(Injection::LostHeldDuplication) => {
                    HeldStart::Decided(Err(HeldMiss::key_frame(&KeyFrameError::Lost)))
                }
                _ => HeldStart::start(warm, clock, start),
            },
        );
        let captured = if inject_metadata {
            Err("injected snapshot failure".to_owned())
        } else {
            // The original is stored with the pointer read above. The overlay, the pointer's
            // picture and the window under it go by the same place, however far a hand has
            // moved since.
            Snapshot::sample_at(origin.and_then(|(_, pointer)| pointer)).map_err(|e| e.to_string())
        };
        let captured = best_effort(captured.map(Some), "snapshot", None, &mut warnings);

        let sampled_pointer = origin
            .and_then(|(_, pointer)| pointer)
            .or_else(|| captured.as_ref().map(Snapshot::pointer));
        let trace = Trace {
            before: captured
                .as_ref()
                .map_or_else(foreground, |snapshot| snapshot.foreground),
            messages: activation_count(),
            pixels_ms: clock.ms(start, capture.held),
        };
        let layouts_begin = clock.now();
        let layouts = if needs_overlay {
            let result = if inject_metadata {
                Err("injected layout failure".to_owned())
            } else {
                display_bounds().map_err(|e| e.to_string())
            };
            best_effort(result, "display bounds", vec![bounds], &mut warnings)
        } else {
            Vec::new()
        };
        let preparing = clock.now();
        let mut prepared = if needs_overlay {
            Overlay::open_with_hidden(&capture, &layouts, clock, early, hidden.take()).map(Some)
        } else {
            Ok(None)
        };
        let mut visible = clock.now();
        let mut timings = None;
        let mut key_gap_us = 0;
        if let Ok(Some(overlay)) = &mut prepared {
            let input =
                overlay.enable_input(options.script.is_none() && options.inject.is_none(), clock);
            timings = Some(overlay.presentation_us);
            key_gap_us = clock.us(visible, clock.now());
            if let Err(error) = input {
                prepared = Err(error);
            }
        }
        let read_metadata = captured.map(|snapshot| {
            thread::spawn(move || snapshot.read(clock, bounds))
                .join()
                .map_err(|_| "Desktop metadata worker stopped".to_owned())
                .and_then(|result| result.map_err(|e| e.to_string()))
        });
        // Element detection reads this one enumeration. A fallback has nothing to read.
        let metadata_read = matches!(read_metadata, Some(Ok(_)));
        let mut metadata = match read_metadata {
            Some(result) => {
                best_effort(result, "metadata", fallback_metadata(bounds), &mut warnings)
            }
            None => fallback_metadata(bounds),
        };
        if metadata.displays.is_empty() {
            metadata.displays = fallback_metadata(bounds).displays;
        }
        if matches!(options.inject, Some(Injection::Pointer)) {
            metadata.cursor = Some(mdcap_capture::Cursor {
                width: 12,
                height: 20,
                hotspot: Pt::new(3, 2),
                rgba: [255, 0, 255, 255].repeat(12 * 20),
            });
        }
        let capture_log = format!(
            "profile pipe_us={} dispatch_us={} setup_us={} blit_us={} metadata_us={}",
            clock.us(start, received.unwrap_or(start)),
            clock.us(received.unwrap_or(start), capture_started),
            clock.us(capture_started, capture.blit_started),
            clock.us(capture.blit_started, capture.held),
            metadata.metadata_us.into_iter().sum::<u32>()
        );
        let first_frame = if profile {
            timings.map(|[class,image,upload,shade,dim,keys,wheel,show,dwm]| {
        let [pointer, displays, windows] = metadata.metadata_us;
        format!("first_frame parse={} setup={} bitblt={} flush={flush_us} pointer={pointer} displays={displays} windows={windows} prep={} class={class} image={image} upload={upload} shade={shade} dim={dim} early_keys={early_keys_us} keys={keys} key_gap={key_gap_us} wheel={wheel} show={show} dwm={dwm} line_total={}",
            clock.us(received.unwrap_or(start), parsed.unwrap_or(capture_started)), clock.us(capture_started,capture.blit_started),
            clock.us(capture.blit_started,capture.held), clock.us(layouts_begin,preparing), clock.us(received.unwrap_or(start),visible))
    })
        } else {
            None
        };
        let mut aim = Aim::new(
            capture.rect,
            metadata.pointer,
            &metadata.windows,
            &metadata.displays,
            mode,
        );
        aim.offer_presets(presets);
        if let Mode::Preset(name) = mode
            && !aim.arm_named(name)
        {
            // The picture is taken, so it is aimed by hand, and a quiet key does not finish
            // with a rectangle of some other size.
            warnings.push(format!(
                "No size preset is called \"{name}\"; aiming by hand"
            ));
            quiet = false;
        }
        let (history_tx, history) = mpsc::channel();
        let region_displays: Vec<RegionDisplay> =
            metadata.displays.iter().copied().map(Into::into).collect();
        if needs_overlay || *mode == Mode::LastRegion {
            let history_root = root.clone();
            let history_displays = region_displays.clone();
            thread::spawn(move || {
                let _ =
                    history_tx.send(mdcap_library::last_region(&history_root, &history_displays));
                wake.post();
            });
        }
        if *mode == Mode::LastRegion && !needs_overlay && !options.headless {
            aim.last = match history.recv()? {
                Ok(region) => region,
                Err(error) => {
                    warnings.push(format!("Last region: {error}"));
                    None
                }
            };
            aim.pick_last();
            if aim.last.is_none() {
                warnings
                    .push("No previous region intersects a display; opened aiming overlay".into());
                needs_overlay = true;
                quiet = false;
                aim.wants_last = false;
                let displays = metadata.displays.iter().map(|d| d.rect).collect::<Vec<_>>();
                let early =
                    EarlyKeys::register(options.script.is_none() && options.inject.is_none());
                prepared =
                    Overlay::open_with_hidden(&capture, &displays, clock, early, hidden.take())
                        .and_then(|mut overlay| {
                            visible = clock.now();
                            overlay.enable_input(
                                options.script.is_none() && options.inject.is_none(),
                                clock,
                            )?;
                            Ok(Some(overlay))
                        });
            }
        } else if *mode == Mode::LastRegion {
            aim.wants_last = true;
        }
        if (quiet || open_editor) && *mode == Mode::Window {
            aim.pick_window();
        }
        let (done, completed) = mpsc::channel();
        let source = metadata.source.clone();
        let mut displays: String = metadata
            .displays
            .iter()
            .map(|d| {
                format!(
                    "display={},{},{},{},dpi={}\n",
                    d.rect.x, d.rect.y, d.rect.w, d.rect.h, d.dpi
                )
            })
            .collect();
        let cursor = metadata.cursor.as_ref().and_then(|cursor| {
            use std::fmt::Write;
            let _ = writeln!(
                displays,
                "pointer_hotspot={},{}",
                cursor.hotspot.x, cursor.hotspot.y
            );
            mdshared_text::image::Image::new(cursor.width, cursor.height, cursor.rgba.clone())
        });
        let frozen = Frozen {
            pixels: ShotPixels::Capture(pixels),
            source,
            bounds: capture.rect,
            coverage: metadata.displays.iter().map(|d| d.rect).collect(),
            region_displays,
            pointer: sampled_pointer,
            displays,
            cursor,
            windows: metadata.windows.iter().map(|w| w.rect).collect(),
        };
        let run_gpu = !options.no_gpu
            && !options.headless
            && !matches!(
                options.inject,
                Some(
                    Injection::Panic
                        | Injection::Error
                        | Injection::WorkerPanic
                        | Injection::Metadata
                )
            )
            && prepared.is_ok()
            && (!needs_overlay || !mdcap_capture::close_requested())
            && (needs_overlay || aim.selection.rect().is_some());
        let known = || stored_id.lock().unwrap_or_else(|e| e.into_inner()).clone();
        // Whether the worker said how the capture went. What fails after that is not the picture.
        let mut reported = false;
        let ended = thread::scope(|scope| -> ResultBox<()> {
            let cancelled = Arc::new(AtomicBool::new(false));
            let cancel = CancelOnDrop(Arc::clone(&cancelled));
            let preview_cancel = CancelOnDrop(Arc::new(AtomicBool::new(false)));
            let worker_preview_cancel = Arc::clone(&preview_cancel.0);
            let confirm_state = Arc::new(Mutex::new(None));
            let worker_confirm_state = Arc::clone(&confirm_state);
            let (preview, previews) = mpsc::channel();
            let (delivery, deliveries) = mpsc::channel();
            let initial_interest = display_interest(&aim, &frozen.coverage);
            let config = &options;
            let (released, maintenance_start) = mpsc::channel();
            let (sender, requests) = mpsc::channel();
            let sender = Arc::new(sender);
            let worker_sender = Arc::downgrade(&sender);
            let request = Requests {
                sender,
                trace: &trace,
                submitted: false,
            };
            request.log(capture_log);
            for warning in warnings {
                request.log(warning);
            }
            if let Some(line) = first_frame {
                request.log(line);
            }
            let worker_root = &root;
            let worker = scope.spawn(move || {
                let _wake = WakeOnDrop(wake);
                let done = done;
                let workers = Worker {
                    requests,
                    notify_requests: worker_sender,
                    preview,
                    delivery,
                    wake,
                    cancelled,
                    run_gpu,
                    initial_interest,
                    preview_cancel: worker_preview_cancel,
                    confirm_state: worker_confirm_state,
                    gpu_flights,
                    clock,
                    key: start,
                };
                let result = stored_rx
                    .recv()
                    .map_err(|_| "Original writer stopped".to_owned())
                    .and_then(|r| r)
                    .map(|commit| {
                        let result = write_shot(
                            worker_root,
                            config,
                            &frozen,
                            workers,
                            &commit,
                            held,
                            publish_clipboard,
                        )
                        .map_err(|error| error.to_string());
                        let discard = result
                            .as_ref()
                            .is_ok_and(|r| r.outcome == Outcome::Discarded);
                        let _ = done.send(result);
                        wake.post();
                        let delivered = maintenance_start.recv().unwrap_or(false);
                        let _background = background();
                        if !discard {
                            maintain(worker_root, &frozen, &commit);
                        }
                        if delivered {
                            maintain_adopted(worker_root.clone());
                        }
                    });
                if let Err(reason) = result {
                    let _ = done.send(Err(reason));
                }
            });
            let mut draw = None;
            let mut visibility = None;
            let pick = if options.headless {
                Pick {
                    action: Action::Save,
                    user_cancel: false,
                    rect: Some(capture.rect),
                    rounded: None,
                    outline: None,
                    window: None,
                    repeat: None,
                    picture: live::PickedPicture::Key,
                    objects: Default::default(),
                    snapshot: None,
                }
            } else if (quiet || open_editor && !needs_overlay)
                && (aim.selection.rect().is_some() || *mode == Mode::Window)
            {
                let mut pick = quiet_pick(aim.selection.rect());
                if open_editor && pick.rect.is_some() {
                    pick.action = Action::Edit;
                }
                pick.rounded = aim.rounded;
                pick.window = aim.window;
                pick.repeat = aim.repeat.clone();
                pick
            } else {
                let (loaded, scripts) = mpsc::channel();
                if let Some(path) = options.script.as_ref() {
                    scope.spawn(move || {
                        let result = std::fs::read_to_string(path)
                            .map_err(|e| e.to_string())
                            .and_then(|text| script::parse(&text));
                        let _ = loaded.send(result);
                        wake.post();
                    });
                }
                let outcome = (|| -> ResultBox<Pick> {
                    let mut overlay = prepared?.ok_or("No prepared overlay")?;
                    let message = FromChild::Visible {
                        pixels_ms: clock.ms(start, capture.held),
                        visible_ms: clock.ms(start, visible),
                    };
                    let (out, written) = mpsc::channel();
                    visibility = Some(written);
                    scope.spawn(move || {
                        let _ = out.send(send(message));
                        wake.post();
                    });
                    let draw = draw.insert(options.draw());
                    for warning in overlay.take_key_warnings() {
                        request.log(warning);
                    }
                    match options.inject {
                        Some(Injection::Panic) => panic!("Injected panic in interaction"),
                        Some(Injection::Error) => {
                            return Err("Injected error in interaction".into());
                        }
                        _ => {}
                    }
                    // Which window the freeze shows where, worked out before the first
                    // paint and within its budget. Out of time, the window list alone
                    // decides and no controls are offered.
                    let key_elements = metadata_read
                        .then(|| {
                            timed_geometry(&request, "key", |budget| {
                                ElementFreeze::new(clock, capture.share(), &metadata, budget)
                            })
                        })
                        .flatten();
                    let picked = interact(
                        &mut overlay,
                        &mut aim,
                        draw,
                        RunTime {
                            clock,
                            visible,
                            quiet,
                            scripted: options.script.is_some(),
                        },
                        scripts,
                        Interaction {
                            open_editor,
                            completed: &completed,
                            previews: &previews,
                            deliveries: &deliveries,
                            request: &request,
                            key: start,
                            script_from_key: options.hdr_copy_test,
                            repaint_failure: matches!(options.inject, Some(Injection::Repaint)),
                            history: &history,
                            stored_id,
                            live_workers,
                            live_enabled: !options.no_gpu,
                            key_elements,
                            cursor: metadata.cursor.as_ref(),
                            tip: metadata.pointer,
                            delayed,
                        },
                    );
                    aim.close_elements();
                    let picked = picked?;
                    overlay.hide();
                    request.log(format!("overlay_ms={}", clock.ms(visible, clock.now())));
                    Ok(picked)
                })();
                match (outcome, known()) {
                    (Ok(pick), _) => pick,
                    // The worker still puts the original away, which the next key need not
                    // wait for. Without an id yet, the resident hears of it with one below.
                    (Err(error), Some(id)) => {
                        said_visible(visibility.take());
                        return Err(Told::tell(error.to_string(), Some(&id)));
                    }
                    (Err(error), None) => {
                        said_visible(visibility.take());
                        return Err(error);
                    }
                }
            };
            if pick.rect.is_none() {
                cancel.0.store(true, Ordering::Release);
            }
            preview_cancel.0.store(true, Ordering::Release);
            *confirm_state.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
            request.submit(pick);
            // A capture without the overlay has not asked where the taskbars are, and what is
            // shown from here on must not lie over one.
            aim.find_works();
            let scripted = options.script.is_some();
            let mut live_notice = None;
            let mut report = loop {
                if let Ok((message, confirmed)) = deliveries.try_recv() {
                    let draw = draw.get_or_insert_with(|| options.draw());
                    live_notice = show_notice(
                        draw,
                        &aim,
                        notice::words(&message, None, false),
                        scripted,
                        confirmed,
                    )
                    .ok()
                    .flatten();
                }
                match completed.try_recv() {
                    Ok(Ok(report)) => break report,
                    Ok(Err(reason)) => {
                        said_visible(visibility.take());
                        return Err(Told::tell(reason, known().as_deref()));
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        next_event(None)?;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        return Err("The library worker stopped".into());
                    }
                }
            };
            reported = true;
            if let Some(visibility) = visibility {
                // The overlay is already gone. Preserve line order even if the pipe writer ran late.
                visibility.recv()??;
            }
            let drag = report.drag.take();
            let told = |draw: &mut Option<Draw>, mut live: Option<LiveNotice>| {
                if !options.headless
                    && !report.notice.is_empty()
                    && (live.is_none()
                        || report.failure.is_some()
                        || report.notice == crate::folder_copy::UNCERTAIN)
                {
                    let draw = draw.get_or_insert_with(|| options.draw());
                    live = show_notice(
                        draw,
                        &aim,
                        notice::words(&report.notice, report.failure.as_deref(), report.opens),
                        scripted,
                        report.confirmed,
                    )
                    .ok()
                    .flatten();
                }
                live
            };
            if let Some(prepared) = drag {
                let staged = stage_for_drag(&root, prepared, || next_event(Some(30)).map(|_| ()))?;
                mdcap_capture::drag_file(staged.path()).map_err(|error| error.to_string())?;
            }
            let delivered = (|| -> ResultBox<()> {
                if let Some(reason) = &report.failure {
                    return Err(Told::tell(reason.clone(), Some(&report.id)));
                }
                let done = FromChild::Done {
                    id: report.id.clone(),
                    outcome: report.outcome,
                };
                send(done)?;
                // The tray program starts the pins for its own child.
                if report.outcome == Outcome::Pinned && !options.standby && !options.headless {
                    let id = mdcap_model::ids::CaptureId::parse(&report.id)
                        .ok_or("Invalid screenshot ID")?;
                    crate::pin::start(&root, options.recorder_instance.as_deref(), id)?;
                }
                if report.outcome == Outcome::OpenedInEditor
                    && !options.standby
                    && options.script.is_none()
                    && !options.headless
                {
                    open_screenshot(&root, &options, &report.id)?;
                }
                if options.script.is_some() {
                    eprintln!("done_before_fade=true");
                }
                Ok(())
            })();
            let _ = released.send(delivered.is_ok());
            let _background = background();
            // The card says itself how the capture went, but not what became of the folder copy.
            let card = report.thumbnail.take().filter(|_| delivered.is_ok());
            let live = if card.is_none() || report.notice == crate::folder_copy::UNCERTAIN {
                told(&mut draw, live_notice)
            } else {
                drop(live_notice);
                None
            };
            // Before anything stays on the screen: the resident ends a child that takes too long
            // over it.
            recovery.run();
            // What was not done is said until somebody has seen it, after the work that is left.
            let mut problem = match live {
                Some(live) if !live.stays() => {
                    let _ = live.fade(clock, scripted);
                    None
                }
                live => live,
            };
            let mut more = std::collections::VecDeque::<notice::Words>::new();
            let mut deleted = false;
            if let Some(thumbnail) = card {
                let draw = draw.get_or_insert_with(|| options.draw());
                let said = match report.outcome {
                    Outcome::Copied | Outcome::CopiedAndSaved => "Copied",
                    _ => "Saved",
                };
                let look = (said, scripted, clock);
                let result = quiet_card(draw, &aim, &root, thumbnail, look, staying);
                let result = result.and_then(|end| {
                    match end {
                        CardEnd::Edit => open_screenshot(&root, &options, &report.id)?,
                        CardEnd::Pin => {
                            // The resident has heard how the capture went, so this child starts
                            // the pin itself, whoever started it.
                            let pinned = mdcap_model::ids::CaptureId::parse(&report.id)
                                .ok_or_else(|| "Invalid screenshot ID".to_owned())
                                .and_then(|id| {
                                    let instance = options.recorder_instance.as_deref();
                                    crate::pin::start(&root, instance, id)
                                });
                            if let Err(error) = pinned {
                                let words = notice::words("Not pinned", Some(&error), report.opens);
                                more.push_back(words);
                            }
                        }
                        _ => {}
                    }
                    deleted = matches!(end, CardEnd::Delete);
                    Ok(())
                });
                if let Err(error) = result {
                    eprintln!("Quiet thumbnail: {error}");
                }
            }
            if deleted {
                // A capture that is still being written is in use, and would be kept.
                while !worker.is_finished() {
                    staying.in_use();
                    next_event(Some(30))?;
                }
                if let Err(error) = notice::delete(&root, &report.id) {
                    eprintln!("{} was not deleted: {error}", report.id);
                    let error = error.to_string();
                    more.push_back(notice::words("Not deleted", Some(&error), report.opens));
                }
            }
            if let Some(follow) = aim.follow.take()
                && let Err(error) = follow_up(follow, &options)
            {
                more.push_back(notice::words("Not started", Some(&error), false));
            }
            // One after another: a second problem does not take the first away unread.
            loop {
                let next = problem.take().or_else(|| {
                    let words = more.pop_front()?;
                    let draw = draw.get_or_insert_with(|| options.draw());
                    show_notice(draw, &aim, words, scripted, report.confirmed)
                        .ok()
                        .flatten()
                });
                let Some(next) = next else { break };
                if !next.stays() {
                    next.fade(clock, scripted)?;
                } else if next.hold(staying, || worker.is_finished())? == Ended::Open {
                    open_screenshot(&root, &options, &report.id)?;
                }
            }
            if !worker.is_finished() {
                // What is left of the work gets its time, however long the card was up.
                staying.in_use();
            }
            delivered
        });
        // A capture that broke off had no notice of its own: the overlay went, and nothing else
        // would say that there is no picture.
        match ended {
            Err(error) if !reported && options.shows_problems() => {
                let id = known();
                let told = if error.is::<Told>() {
                    error
                } else {
                    Told::tell(error.to_string(), id.as_deref())
                };
                let reason = told.to_string();
                recovery.run();
                let message = if id.is_some() {
                    "Not finished"
                } else {
                    "Not saved"
                };
                let words = notice::words(message, Some(&reason), false);
                let mut draw = options.draw();
                if let Ok(Some(live)) = show_notice(&mut draw, &aim, words, false, Instant::now()) {
                    // The original's writer is done: the worker waited for it, and is over.
                    live.hold(staying, || true)?;
                }
                Err(told)
            }
            ended => ended,
        }
    })
}

struct Interaction<'a> {
    open_editor: bool,
    completed: &'a Receiver<Result<Report, String>>,
    previews: &'a Receiver<hdr::Preview>,
    deliveries: &'a Receiver<(String, Instant)>,
    request: &'a Requests<'a>,
    key: u64,
    script_from_key: bool,
    repaint_failure: bool,
    history: &'a Receiver<io::Result<Option<RepeatRegion>>>,
    stored_id: &'a Mutex<Option<String>>,
    live_workers: &'a Mutex<Vec<thread::JoinHandle<()>>>,
    live_enabled: bool,
    key_elements: Option<ElementFreeze>,
    /// The pointer read with the key-time picture, and where its tip was.
    cursor: Option<&'a mdcap_capture::Cursor>,
    tip: Pt,
    /// The delay the picture was taken after, in seconds.
    delayed: Option<u32>,
}

fn interact(
    overlay: &mut Overlay<'_>,
    aim: &mut Aim<'_>,
    draw: &mut Draw,
    RunTime {
        clock,
        visible,
        mut quiet,
        scripted,
    }: RunTime,
    scripts: Receiver<Result<script::Script, String>>,
    Interaction {
        open_editor,
        completed,
        previews,
        deliveries,
        request,
        key,
        script_from_key,
        repaint_failure,
        history,
        stored_id,
        live_workers,
        live_enabled,
        key_elements,
        cursor,
        tip,
        delayed,
    }: Interaction<'_>,
) -> ResultBox<Pick> {
    let mut edit = annotate::Edit::new();
    let mut events = None;
    let mut chrome = Chrome::after(delayed);
    let still = motion_reduced();
    let mut hint_until = None;
    let mut live = live::LiveAim::default();
    let mut last_tab = None::<Instant>;
    let wake = Wake::current();
    let outputs: Vec<_> = aim.displays.iter().map(|d| d.rect).collect();
    let mut interest = hdr::DisplayInterest::new(display_interest(aim, &outputs));
    if repaint_failure && let Some(display) = aim.displays.first() {
        request.log(repaint_log(
            present(overlay, vec![(display.rect, Vec::new())]),
            clock.ms(key, clock.now()),
        ));
    }
    // Which window shows where was worked out with the freeze. Whole windows, `W` and
    // snapping are in force from this first paint and owe nothing to the scan below.
    aim.aim_at_frozen_picture(key_elements.as_ref().map(ElementFreeze::index));
    paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
    overlay.install_wheel()?;
    aim.find_works();
    edit.captured_pointer(cursor, tip);
    // The scan only affects controls. It starts here, after the first paint, and ends when
    // `aim` closes it: on leaving this function, on entering live mode, or on `Close`.
    // A replayed script picks from the frozen windows and edges.
    if let Some(freeze) = key_elements
        && !scripted
    {
        aim.start_elements(freeze, ScanLimits::default(), wake);
        for line in aim.take_element_log() {
            request.log(line);
        }
    }
    let mut last_pump = clock.now();
    let mut max_pump_us = 0;
    loop {
        // Scrolling was chosen on the mode bar of a capture that would end with its selection:
        // the page is offered all the same.
        quiet &= !aim.scrolling;
        if let Ok(preview) = previews.try_recv()
            && preview
                .control
                .is_none_or(|control| !control.is_cancelled())
            && live.accepts_key_preview()
            && !edit.locked()
        {
            match preview.pictures {
                Ok(pictures) => {
                    // Whether it arrived or not, the overlay records what each display
                    // shows now. Nothing here remembers the bytes. What those displays
                    // show is no longer the GDI copy the controls were verified against.
                    for (display, _) in &pictures {
                        aim.picture_replaced(*display);
                    }
                    let result = present(overlay, pictures);
                    request.log(repaint_log(result, clock.ms(key, clock.now())));
                    paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
                }
                Err(reason) => request.log(format!("preview skipped: {reason}")),
            }
        }
        if let Ok(result) = history.try_recv() {
            match result {
                Ok(region) => aim.last = region,
                Err(error) => request.log(format!("Last region: {error}")),
            }
            if !edit.locked() && aim.wants_last && aim.last.is_some() {
                aim.pick_last();
                aim.hint = None;
                paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
            } else if aim.wants_last {
                aim.wants_last = false;
                aim.hint = Some("No previous region");
                paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
            }
        }
        match completed.try_recv() {
            Ok(result) => {
                return Err(result
                    .err()
                    .unwrap_or_else(|| "The library worker finished before the selection".into())
                    .into());
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err("The library worker stopped".into());
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        if scripted && events.is_none() {
            match scripts.try_recv() {
                Ok(value) => events = Some(value?),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err("The script worker stopped".into());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let epoch = if script_from_key { key } else { visible };
        let elapsed = clock.ms(epoch, clock.now());
        if let Ok((message, _)) = deliveries.try_recv() {
            if !edit.delivered(&message) {
                aim.hint = Some(if message == "Colour copy failed" {
                    "Colour copy failed"
                } else {
                    "Colour copied"
                });
                hint_until = Some(elapsed.saturating_add(850));
            }
            paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
        }
        if live_enabled && !edit.locked() {
            let durable = stored_id
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some();
            match live.advance(overlay, &outputs, durable, live_workers, wake) {
                Ok(true) => {
                    if let Some(sample) = live.refrozen() {
                        // A new frozen picture: its own window list and geometry, worked
                        // out as the first freeze's were, and no controls.
                        aim_at_refrozen(aim, request, sample, &outputs);
                    }
                    if live.transparent() {
                        aim.picture_live();
                        request.log(format!(
                            "Live capture active at {elapsed} ms from the first frame"
                        ));
                        if let (Some(tab), Some(frame)) = (last_tab, live.first_frame()) {
                            request.log(format!(
                                "tab_to_first_live_us={}",
                                frame.saturating_duration_since(tab).as_micros()
                            ));
                        }
                    }
                    aim.hint = None;
                    paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
                }
                Err(error) => {
                    request.log(format!("Live capture: {error}"));
                    // The overlay fell back from the live desktop to the last picture
                    // frozen on Tab, or to the first freeze. Aim as on that picture.
                    if aim.showing_live() && !live.transparent() {
                        match live.refrozen() {
                            Some(sample) => aim_at_refrozen(aim, request, sample, &outputs),
                            None => aim.back_to_key(),
                        }
                    }
                    aim.hint = Some("Live capture unavailable");
                    hint_until = Some(elapsed.saturating_add(850));
                    paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
                }
                Ok(false) => {}
            }
        }
        let next_interest = if live.accepts_key_preview() && !edit.locked() {
            display_interest(aim, &outputs)
        } else {
            hdr::Interest::Selection(Vec::new())
        };
        if let Some(target) = interest.update(next_interest, aim.dragging(), elapsed) {
            let _ = request.sender.send(Request::Interest(target));
        }
        if hint_until.is_some_and(|until| elapsed >= until) {
            hint_until = None;
            aim.hint = None;
            paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
        }
        // The first frame was only what needs no fonts. The words and the mode bar follow it.
        let since = clock.ms(visible, clock.now());
        let (more, next_part) = chrome.advance(since, still);
        if more {
            paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
        }
        let (event, from_script) = if let Some((_, event)) = events.as_mut().and_then(|events| {
            if events.front().is_some_and(|(ms, _)| *ms <= elapsed) {
                events.pop_front()
            } else {
                None
            }
        }) {
            (event, true)
        } else {
            if scripted
                && (elapsed >= 750 || events.as_ref().is_some_and(|events| events.is_empty()))
            {
                return Err("Script ended without completing the capture".into());
            }
            let deadline = scripted.then(|| {
                events
                    .as_ref()
                    .and_then(|e| e.front())
                    .map_or(750, |(ms, _)| *ms)
                    .saturating_sub(elapsed)
            });
            let deadline = [
                deadline,
                hint_until.map(|until| until - elapsed),
                interest.wait_ms(elapsed),
                next_part,
            ]
            .into_iter()
            .flatten()
            .min();
            max_pump_us = max_pump_us.max(clock.us(last_pump, clock.now()));
            let event = next_event(deadline)?;
            last_pump = clock.now();
            if scripted && !matches!(event, Event::Close | Event::Wake) {
                continue;
            }
            (event, false)
        };
        if matches!(event, Event::Wake) {
            // Scan reports update the index and nothing else. They are not painted and
            // cannot change the outline: the next pointer move reads them. What each
            // window came to (controls offered, or why none) goes to the capture's log.
            aim.elements_wake();
            for line in aim.take_element_log() {
                request.log(line);
            }
            match edit.wake() {
                annotate::Woken::Nothing => continue,
                annotate::Woken::Paint => {
                    paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
                    continue;
                }
                annotate::Woken::Close => {}
            }
        }
        // A wake that gets here closes the overlay, as the user's own close key does.
        let event = if matches!(event, Event::Wake) {
            Event::Key(mdcap_capture::Key::Close)
        } else {
            event
        };
        aim.stamp((!from_script).then(input_tick));
        let event = if from_script
            && matches!(event, Event::Down(at, _) | Event::Up(at, _) if at.x == i32::MIN)
        {
            let window = aim
                .windows
                .iter()
                .find(|window| window.rect.w >= 120 && window.rect.h >= 80)
                .ok_or("No test window on the desktop")?;
            let at = mdcap_model::geom::Pt::new(
                window.rect.x + window.rect.w / 2,
                window.rect.y + window.rect.h / 2,
            );
            match event {
                Event::Down(_, mods) => Event::Down(at, mods),
                Event::Up(_, mods) => Event::Up(at, mods),
                _ => event,
            }
        } else {
            event
        };
        if from_script
            && let Event::Down(at, mods) = event
            && at != aim.pointer
        {
            // A scripted press moves the pointer there first, and that is painted, as it
            // would be for a hand.
            aim.event(Event::Move(at, mods, false));
            paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
        }
        let armed = aim.armed();
        let on_card = matches!(event, Event::Down(at, _) if edit.on_card(aim, at));
        let scrolls = scroll::asked(event) && !quiet && !chrome.held() && !aim.dragging();
        let answer = if scrolls {
            Answer::Asked(Asked::Row(Row::Scroll))
        } else if edit.drawing() || on_card {
            Answer::Pass
        } else {
            chrome.event(event, aim, &Host::Shot(&edit))
        };
        let action = match answer {
            Answer::Taken => {
                paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
                continue;
            }
            Answer::Asked(asked) => ask(asked, overlay, aim, &mut edit, &mut chrome, &outputs)?,
            Answer::Pass if types_size(event, aim, &edit) => {
                aim.type_size();
                None
            }
            Answer::Pass => {
                let editing = if !quiet && live.accepts_key_preview() {
                    edit.event(event, overlay, aim, &outputs)?
                } else {
                    None
                };
                match editing {
                    Some(action) => action,
                    None => aim.event(event),
                }
            }
        };
        // In the scrolling mode the selection is only the question of what to scroll.
        let action = if action.is_none()
            && aim.scrolling
            && !aim.dragging()
            && aim.selection.rect().is_some()
        {
            Some(Action::Scroll)
        } else {
            action
        };
        if let Some(text) = edit.take_clip() {
            let _ = request.sender.send(Request::Text(text));
        }
        if matches!(event, Event::Key(_)) && aim.hint.is_some() {
            hint_until = Some(elapsed.saturating_add(850));
        }
        if let Some(action) = action {
            let action = confirm_action(open_editor, event, action);
            if action == Action::Colour {
                if !live.transparent()
                    && let Some(colour) = visible_pixel(overlay, aim, aim.pointer)
                {
                    let _ = request
                        .sender
                        .send(Request::Colour(format!("#{colour:06X}")));
                }
                continue;
            }
            if action == Action::Pointer {
                let note = edit.toggle_waiting_pointer(live.accepts_key_preview());
                aim.say(note);
                paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
                continue;
            }
            if action == Action::Scroll {
                chrome.open = None;
                aim.scrolling = false;
                let note = if edit.locked() {
                    Some("Undo the marks or end the text mode first".into())
                } else if !live.accepts_key_preview() {
                    Some("Freeze the desktop with Tab first".into())
                } else {
                    let host = scroll::Host {
                        request,
                        deliveries,
                        open_editor,
                        keys: !scripted,
                    };
                    let mut input = |ms: Option<u32>| -> ResultBox<Event> {
                        let Some(events) = events.as_mut() else {
                            return Ok(next_event(ms)?);
                        };
                        let next = events.front().map(|(due, _)| *due);
                        let next = next.ok_or("Script ended without completing the capture")?;
                        let left = next.saturating_sub(clock.ms(epoch, clock.now()));
                        if left > 0 {
                            let event = next_event(Some(ms.map_or(left, |ms| ms.min(left))))?;
                            return Ok(match event {
                                Event::Close => event,
                                _ => Event::Wake,
                            });
                        }
                        Ok(events.pop_front().map_or(Event::Wake, |(_, event)| event))
                    };
                    match scroll::run(overlay, aim, draw, &host, &mut input)? {
                        scroll::Left::Back(note) => note,
                        scroll::Left::Page(action) => return Ok(page_pick(action)),
                        scroll::Left::DisplaysChanged => {
                            return Ok(page_pick(Action::DisplaysChanged));
                        }
                    }
                };
                aim.say(note);
                paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
                last_pump = clock.now();
                continue;
            }
            if action == Action::Live {
                if live_enabled {
                    last_tab = Some(Instant::now());
                    live.toggle(&outputs);
                    aim.hint = None;
                } else {
                    aim.hint = Some("Live capture unavailable");
                }
                hint_until = Some(elapsed.saturating_add(850));
                paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
                continue;
            }
            if action.uses_selection() && live.freeze_for_output(&outputs) {
                aim.hint = Some("Confirm again when the live frame is frozen");
                hint_until = Some(elapsed.saturating_add(850));
                paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
                continue;
            }
            if action.uses_selection() && !live.transparent() && !picture_known(overlay) {
                // A repaint failed earlier and the key-time picture could not be put back.
                // Try once more; even when that works the user has to look at it first.
                aim.hint = Some(if overlay.restore_unknown() {
                    "The display was repainted. Confirm again"
                } else {
                    "Sharing is blocked: the display could not be repainted"
                });
                hint_until = Some(elapsed.saturating_add(1700));
                paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
                continue;
            }
            request.log(format!(
                "max_active_pump_gap_us={}",
                max_pump_us.max(clock.us(last_pump, clock.now()))
            ));
            let action = if quiet
                && action.uses_selection()
                && !matches!(action, Action::Edit | Action::Pin)
            {
                Action::Quiet
            } else {
                action
            };
            if action.uses_selection()
                && live.accepts_key_preview()
                && let Some(rect) = aim.selection.rect()
            {
                edit.lay_pointer(rect);
            }
            let (snapshot, objects) = edit.finish();
            let action = closing(action, &objects);
            let by_user = user_cancel(action, event)
                && speaks_for_the_user(from_script, cfg!(debug_assertions));
            let mut pick = picked(action, by_user, aim, &live, &outputs);
            if action.uses_selection() && pick.rect.is_some() && !live.transparent() {
                let snapshot = match snapshot {
                    Some(snapshot) => snapshot,
                    None => annotate::Snapshot::take(overlay, aim, &outputs)?,
                };
                pick.freeze(snapshot);
            }
            pick.objects = objects;
            return Ok(pick);
        }
        if quiet
            && aim.selection.rect().is_some()
            && (finishes_quiet(event, armed && !aim.armed())
                || scripted && events.as_ref().is_some_and(|e| e.is_empty()))
        {
            if live.freeze_for_output(&outputs) {
                continue;
            }
            if !live.transparent() && !picture_known(overlay) && !overlay.restore_unknown() {
                aim.hint = Some("Sharing is blocked: the display could not be repainted");
                hint_until = Some(elapsed.saturating_add(1700));
                paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
                continue;
            }
            let mut pick = picked(Action::Quiet, false, aim, &live, &outputs);
            if !live.transparent() {
                pick.freeze(annotate::Snapshot::take(overlay, aim, &outputs)?);
            }
            if live.accepts_key_preview()
                && let Some(rect) = pick.rect
            {
                edit.lay_pointer(rect);
                pick.objects = edit.finish().1;
            }
            return Ok(pick);
        }
        paint(overlay, aim, draw, quiet, &mut chrome, (&live, &edit))?;
    }
}

/// Aims at a picture frozen on Tab: its own window list and geometry, worked out as the
/// first freeze's were, and no controls. A sample frozen on Tab always has its stacking
/// record.
fn aim_at_refrozen(
    aim: &mut Aim<'_>,
    request: &Requests<'_>,
    sample: &mdcap_capture::LiveSample,
    outputs: &[Rect],
) {
    let geometry = sample.stacking.as_ref().and_then(|stacking| {
        timed_geometry(request, "refreeze", |budget| {
            window_geometry(&sample.windows, stacking, outputs, budget)
        })
    });
    aim.refrozen(sample.windows.clone(), geometry);
}

/// Works out a frozen picture's window geometry within [`GEOMETRY_BUDGET`] on the overlay
/// thread, and logs how long it took. Out of time it gives `None`: the window list alone
/// then decides whole-window picks, and that picture offers no controls.
fn timed_geometry<T>(
    request: &Requests<'_>,
    picture: &str,
    build: impl FnOnce(Duration) -> Option<T>,
) -> Option<T> {
    let started = Instant::now();
    let built = build(GEOMETRY_BUDGET);
    request.log(geometry_log(picture, started.elapsed(), built.is_some()));
    built
}

fn geometry_log(picture: &str, took: Duration, built: bool) -> String {
    let line = format!("elements geometry={picture} us={}", took.as_micros());
    if built {
        line
    } else {
        format!(
            "{line} over the {} ms budget: whole windows from the window list, no controls",
            GEOMETRY_BUDGET.as_millis()
        )
    }
}

fn confirm_action(open_editor: bool, event: Event, action: Action) -> Action {
    if open_editor
        && matches!(event, Event::Key(mdcap_capture::Key::Enter))
        && action == Action::Copy
    {
        Action::Edit
    } else {
        action
    }
}

fn needs_delivery_pixels(saving: bool, copying: bool, exact: bool) -> bool {
    saving || copying || exact
}

/// Copy as file: stage the verified picture in the handoff area and name it on the
/// clipboard. The staged file stays pinned until the clipboard names it; from then on the
/// sweeper sees it advertised. On failure: whether the clipboard was busy, and why.
fn copy_as_file(
    root: &Path,
    prepared: &mdcap_library::annotations::VerifiedOutput,
    send_clipboard: &impl Fn(&[(mdcap_clip::FormatId, Vec<u8>)]) -> Result<(), ClipboardError>,
) -> Result<(), (bool, String)> {
    let staged = mdcap_library::handoff::stage(root, prepared, &crate::annotation::advertised)
        .map_err(|error| (false, error.to_string()))?;
    let formats = crate::annotation::file_formats(staged.path()).map_err(|error| (false, error))?;
    send_clipboard(&formats)
        .map_err(|error| (matches!(error, ClipboardError::Busy(_)), error.to_string()))
}

fn picked(
    action: Action,
    user_cancel: bool,
    aim: &Aim<'_>,
    live: &live::LiveAim,
    outputs: &[Rect],
) -> Pick {
    let rect = if action.uses_selection() {
        aim.selection.rect()
    } else {
        None
    };
    let repeat = rect.and(aim.repeat.clone());
    let picture = live.pick(
        repeat
            .as_ref()
            .map_or(rect.as_slice(), |region| &region.pieces),
        aim.window.is_some(),
        outputs,
    );
    Pick {
        action,
        user_cancel,
        rect,
        rounded: aim.rounded,
        outline: aim.cut(),
        window: aim.window,
        repeat,
        picture,
        objects: Default::default(),
        snapshot: None,
    }
}

/// Whether a press goes to the size tag, whose size is typed then. The size is fixed once the
/// selection has been marked.
fn types_size(event: Event, aim: &Aim<'_>, edit: &annotate::Edit) -> bool {
    matches!(event, Event::Down(at, _) if !edit.locked() && aim.on_size(at))
}

/// Does what a control or a row of its menu says. `Some` ends the overlay, or is the loop's to
/// carry out.
fn ask(
    asked: Asked,
    overlay: &mut Overlay<'_>,
    aim: &mut Aim<'_>,
    edit: &mut annotate::Edit,
    chrome: &mut Chrome,
    outputs: &[Rect],
) -> ResultBox<Option<Action>> {
    use crate::annotation::{Command, DockKey};
    let command = match asked {
        Asked::Control(Control::Mode(mode)) => {
            match mode {
                Aiming::Region | Aiming::Window => aim.outline_windows(mode == Aiming::Window),
                Aiming::Scroll => aim.aim_to_scroll(),
                Aiming::Video => {
                    aim.follow = Some(Follow::Capture(Mode::Record));
                    return Ok(Some(Action::Cancel));
                }
                mode => {
                    if mode != Aiming::Size {
                        aim.scrolling = false;
                    }
                    if let Some(key) = chrome::mode_key(mode) {
                        return Ok(aim.event(Event::Key(key)));
                    }
                }
            }
            return Ok(None);
        }
        Asked::Control(Control::Copy) => return Ok(Some(Action::Copy)),
        Asked::Control(Control::Save) => return Ok(Some(Action::Save)),
        Asked::Control(Control::Close) => return Ok(Some(Action::Cancel)),
        Asked::Control(Control::Dock(DockKey::Do(Command::Drag))) => {
            return Ok(Some(Action::Drag));
        }
        Asked::Control(Control::Dock(DockKey::Do(command))) => command,
        Asked::Control(Control::Text(command)) => Command::Text(command),
        // These only open something, which was done.
        Asked::Control(
            Control::Dock(_) | Control::More | Control::TextMore | Control::Record(_),
        ) => return Ok(None),
        Asked::Row(row) => match row {
            Row::AnySize => {
                aim.put_away();
                return Ok(None);
            }
            Row::Preset(place) => {
                aim.arm_preset(place);
                return Ok(None);
            }
            Row::LastRegion => {
                return Ok(aim.event(Event::Key(mdcap_capture::Key::LastRegion)));
            }
            Row::EditSizes => {
                aim.follow = Some(Follow::Settings);
                return Ok(Some(Action::Cancel));
            }
            Row::Delay(0) => {
                chrome.delay = None;
                return Ok(None);
            }
            Row::Delay(seconds) => {
                aim.follow = Some(Follow::Capture(Mode::SelectAfterDelay(seconds)));
                return Ok(Some(Action::Cancel));
            }
            Row::CopyFile => return Ok(Some(Action::CopyFile)),
            Row::Scroll => return Ok(Some(Action::Scroll)),
            Row::Edit => return Ok(Some(Action::Edit)),
            Row::Discard => return Ok(Some(Action::Discard)),
            Row::Command(command) => command,
            Row::Record(_) => return Ok(None),
        },
    };
    edit.command(command, overlay, aim, outputs)
}

fn paint(
    overlay: &mut Overlay<'_>,
    aim: &mut Aim<'_>,
    draw: &mut Draw,
    quiet: bool,
    chrome: &mut Chrome,
    (live, edit): (&live::LiveAim, &annotate::Edit),
) -> ResultBox<()> {
    let view = scene::View {
        live: live.transparent(),
        quiet,
        annotation: live.accepts_key_preview(),
    };
    let about = (view, None, aim.said());
    let scene = scene::scene(draw, aim, &Host::Shot(edit), chrome, about, |at| {
        visible_pixel(overlay, aim, at)
    });
    brighten(overlay, &scene)?;
    // The annotation layer is a bitmap the overlay keeps; only its changed rows are written.
    let layer = edit.layer();
    let mut rows = |y: i32, x: i32, out: &mut [u8]| {
        if let Some(layer) = &layer {
            layer.row(y, x, out);
        }
    };
    let preview = layer.as_ref().map(|layer| mdcap_capture::PreviewLayer {
        rect: layer.rect,
        dirty: layer.dirty,
        rows: &mut rows,
    });
    overlay.controls_with_preview(&scene.tiles(), 255, preview)?;
    mdcap_capture::set_pointer_shape(scene.cursor);
    edit.spoken(overlay, aim, chrome, live.transparent());
    // Only now is the outline on its way to the screen. A click refers to this.
    let aiming = aim.selection.rect().is_none() && !aim.dragging() && !aim.armed();
    aim.presented(
        if live.transparent() {
            Shown::Live
        } else if aiming {
            Shown::Outline(scene.outline)
        } else {
            Shown::Hidden
        },
        tick_now(),
    );
    Ok(())
}

/// Cuts what stays bright out of the dimming.
fn brighten(overlay: &Overlay<'_>, scene: &scene::Scene) -> ResultBox<()> {
    match &scene.bright {
        Some(scene::Bright::Line(line)) => overlay.selection_outline(line, true)?,
        Some(scene::Bright::Outline(cut)) => overlay.selection_outline(cut.points(), false)?,
        Some(scene::Bright::Pieces(pieces, rounded)) => {
            overlay.selection_pieces(pieces, *rounded)?;
        }
        None => {}
    }
    Ok(())
}

/// The colour the overlay shows at a desktop position, from its own record of each display.
fn visible_pixel(overlay: &Overlay<'_>, aim: &Aim<'_>, at: Pt) -> Option<u32> {
    aim.displays
        .iter()
        .any(|d| d.rect.contains(at))
        .then(|| overlay.shown_pixel(at))
        .flatten()
}

/// Whether the overlay knows what every display shows. See [`mdcap_capture::Shown`].
fn picture_known(overlay: &Overlay<'_>) -> bool {
    overlay
        .shown()
        .all(|(_, shown)| !matches!(shown, mdcap_capture::Shown::Unknown))
}

/// Hands replacement pictures to the overlay, which keeps the bytes it shows.
fn present(overlay: &mut Overlay<'_>, pictures: hdr::Pictures) -> ResultBox<()> {
    overlay.present(
        pictures
            .into_iter()
            .map(|(display, bytes)| {
                let bytes: mdcap_capture::Raster = std::rc::Rc::new(bytes);
                (display, bytes)
            })
            .collect(),
    )?;
    Ok(())
}

/// Shows a notice beside the pointer. A problem stays until it is pressed, unless this is a
/// scripted run.
fn show_notice(
    draw: &mut Draw,
    aim: &Aim<'_>,
    words: notice::Words,
    scripted: bool,
    confirmed: Instant,
) -> ResultBox<Option<LiveNotice>> {
    // Where the pointer is by now: a whole screen is taken without the overlay ever hearing of
    // it, and a card can have been used in between.
    let at = Some(())
        .filter(|()| !scripted)
        .and_then(|()| mdcap_capture::pointer_position())
        .filter(|&at| aim.screen_at(at).is_some())
        .unwrap_or(aim.pointer);
    let Some(screen) = aim.screen_at(at) else {
        return Ok(None);
    };
    let live = LiveNotice::show(draw, &screen, at, words, !scripted)?;
    if scripted && live.is_some() {
        eprintln!("notice_ready_ms={}", confirmed.elapsed().as_millis());
    }
    Ok(live)
}

/// Starts what the mode bar was pressed for once this capture is over: another capture is the
/// resident's to start, as a key's is.
fn follow_up(follow: Follow, options: &Options) -> Result<(), String> {
    match follow {
        Follow::Capture(mode) => {
            crate::ui::capture_menu::request(options.recorder_instance.as_deref(), mode)
        }
        Follow::Settings => {
            let mut args = mdcap::standby::Role::Settings.args();
            if let Some(instance) = &options.recorder_instance {
                args.extend(["--instance".into(), instance.clone()]);
            }
            let program = std::env::current_exe().map_err(|error| error.to_string())?;
            mdcap::sys::child::start_role(&program, &args)
                .map(|_| ())
                .map_err(|error| error.to_string())
        }
    }
}

fn open_screenshot(root: &Path, options: &Options, id: &str) -> ResultBox<()> {
    let id = mdcap_model::ids::CaptureId::parse(id).ok_or("Invalid screenshot ID")?;
    let instance = options.recorder_instance.as_deref();
    if options.standby {
        return Ok(send(FromChild::Edit { id: id.to_text() })?);
    }
    let mut args = mdcap::standby::Role::LibraryEditor(id.to_text(), root.to_path_buf()).args();
    if let Some(instance) = instance {
        args.extend(["--instance".into(), instance.into()]);
    }
    mdcap::sys::child::start_role(&std::env::current_exe()?, &args)?;
    Ok(())
}

/// Shows the quiet flow's card, and does what is pressed on it.
fn quiet_card(
    draw: &mut Draw,
    aim: &Aim<'_>,
    root: &Path,
    thumbnail: ShotThumbnail,
    (said, scripted, clock): (&str, bool, Clock),
    staying: &mut Staying,
) -> ResultBox<CardEnd> {
    let Some(screen) = aim.screen_at(aim.pointer).or_else(|| aim.screens().next()) else {
        return Ok(CardEnd::Gone);
    };
    let end = notice::card(
        draw,
        &screen,
        &thumbnail.image,
        said,
        scripted,
        clock,
        staying,
    )?;
    if matches!(end, CardEnd::Drag) {
        let staged = stage_for_drag(root, thumbnail.prepared, || {
            staying.in_use();
            next_event(Some(30)).map(|_| ())
        })?;
        // Interactive OLE drag runs on the window's thread so mouse release and Esc end it,
        // while the resident still receives periodic in-use notices during a long hold.
        let _in_use = staying.while_blocked();
        mdcap_capture::drag_file(staged.path()).map_err(|error| error.to_string())?;
    }
    Ok(end)
}

/// Stages the outgoing file on a worker while keeping the window responsive, returning the
/// pinned handoff so the caller's STA thread can run the shell's drag loop.
fn stage_for_drag<E: std::error::Error + Send + Sync + 'static>(
    root: &Path,
    prepared: mdcap_library::annotations::VerifiedOutput,
    pump: impl FnMut() -> Result<(), E>,
) -> ResultBox<mdcap_library::handoff::Handoff> {
    let root = root.to_owned();
    let wake = Wake::current();
    let worker = thread::spawn(move || {
        let result =
            mdcap_library::handoff::stage(&root, &prepared, &crate::annotation::advertised)
                .map_err(|error| error.to_string());
        wake.post();
        result
    });
    wait_for_drag(&worker, pump)?;
    Ok(worker.join().map_err(|_| "File drag worker stopped")??)
}

/// Keeps the interface thread serving its messages until the drag worker is done. There is
/// no time limit: only the worker's own end counts, whatever `pump` returns meanwhile.
fn wait_for_drag<T, E>(
    worker: &thread::JoinHandle<T>,
    mut pump: impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    let mut failed = None;
    while !worker.is_finished() {
        match pump() {
            Ok(()) => {}
            // The message loop is gone. Wait without it rather than leave the drag behind.
            Err(error) => {
                failed.get_or_insert(error);
                thread::sleep(Duration::from_millis(30));
            }
        }
    }
    failed.map_or(Ok(()), Err)
}

fn event_closed(event: Event) -> bool {
    matches!(event, Event::Close | Event::Key(mdcap_capture::Key::Escape))
}

fn repaint_log(result: ResultBox<()>, elapsed: u32) -> String {
    match result {
        Ok(()) => format!("repaint_ms={elapsed}"),
        Err(error) => format!("repaint skipped: {error}"),
    }
}

fn unix_ms() -> ResultBox<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

struct WakeOnDrop(Wake);
impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        self.0.post();
    }
}
struct CancelOnDrop(Arc<AtomicBool>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct Worker {
    requests: Receiver<Request>,
    notify_requests: std::sync::Weak<mpsc::Sender<Request>>,
    preview: mpsc::Sender<hdr::Preview>,
    delivery: mpsc::Sender<(String, Instant)>,
    wake: Wake,
    cancelled: Arc<AtomicBool>,
    run_gpu: bool,
    initial_interest: hdr::Interest,
    preview_cancel: Arc<AtomicBool>,
    confirm_state: Arc<Mutex<Option<Instant>>>,
    gpu_flights: Arc<Mutex<Vec<hdr::Flight>>>,
    clock: Clock,
    key: u64,
}

fn display_interest(aim: &Aim<'_>, displays: &[Rect]) -> hdr::Interest {
    match &aim.repeat {
        Some(region) => hdr::Interest::Selection(covered_displays(displays, &region.pieces)),
        None => hdr::Interest::new(displays, aim.selection.rect(), aim.pointer),
    }
}

fn covered_displays(displays: &[Rect], pieces: &[Rect]) -> Vec<Rect> {
    displays
        .iter()
        .copied()
        .filter(|d| pieces.iter().any(|part| part.intersect(*d).is_some()))
        .collect()
}

struct Commit {
    stored: mdcap_library::Stored,
    fields: mdcap_model::names::Fields,
    durable_at: Instant,
    durable_ms: u32,
    coverage: Vec<Rect>,
    warnings: Vec<String>,
}

fn best_effort<T>(
    result: Result<T, impl std::fmt::Display>,
    step: &str,
    fallback: T,
    warnings: &mut Vec<String>,
) -> T {
    result.unwrap_or_else(|error| {
        warnings.push(format!("{step}: {error}"));
        fallback
    })
}

fn fallback_metadata(bounds: Rect) -> mdcap_capture::Metadata {
    mdcap_capture::Metadata {
        pointer: Pt::new(bounds.x, bounds.y),
        cursor: None,
        displays: vec![Display {
            id: 0,
            rect: bounds,
            dpi: 96,
        }],
        windows: Vec::new(),
        stacking: Default::default(),
        source: Default::default(),
        metadata_us: [0; 3],
    }
}

fn durable_original(
    root: &Path,
    pixels: &[u32],
    bounds: Rect,
    clock: Clock,
    key: u64,
    inject: bool,
    origin: Option<(usize, Option<Pt>)>,
) -> ResultBox<Commit> {
    let mut warnings = Vec::new();
    let time = if inject {
        Err("injected time failure".into())
    } else {
        unix_ms()
    };
    let time_ms = best_effort(time, "time", 0, &mut warnings);
    let fields = if inject {
        Err(io::Error::other("injected local date failure"))
    } else {
        mdcap_library::local_fields(time_ms)
    };
    let mut fields = best_effort(
        fields,
        "local date",
        mdcap_model::names::Fields {
            year: 1970,
            month: 1,
            day: 1,
            ..Default::default()
        },
        &mut warnings,
    );
    let mut coverage = best_effort(
        display_bounds(),
        "original display bounds",
        vec![bounds],
        &mut warnings,
    );
    if coverage.is_empty() {
        coverage.push(bounds);
    }
    let pointer = origin.and_then(|(handle, pointer)| {
        let source = mdcap_capture::foreground_source(handle);
        fields.app = source.app;
        fields.title = source.title;
        pointer.map(|pt| (pt.x, pt.y))
    });
    let shot = mdcap_library::Shot {
        time_ms,
        fields: fields.clone(),
        bounds,
        pointer,
        displays: "",
        coverage: &coverage,
        cursor: None,
    };
    let stored = mdcap_library::store_fast(root, &shot, pixels)?;
    Ok(Commit {
        stored,
        fields,
        durable_at: Instant::now(),
        durable_ms: clock.ms(key, clock.now()),
        coverage,
        warnings,
    })
}

const CLEANUP_GRACE: Duration = Duration::from_millis(50);
const ADOPTED_MAINTENANCE: Duration = Duration::from_secs(3);

struct RecoverOnExit<'a, F: FnOnce()> {
    stored_id: &'a Mutex<Option<String>>,
    recover: Option<F>,
}

impl<F: FnOnce()> RecoverOnExit<'_, F> {
    fn run(&mut self) {
        let durable = self
            .stored_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        if durable && let Some(recover) = self.recover.take() {
            recover();
        }
    }
}

impl<F: FnOnce()> Drop for RecoverOnExit<'_, F> {
    fn drop(&mut self) {
        self.run();
    }
}
fn bounded_recovery(
    is_idle: impl Fn() -> bool + Send + 'static,
    clean: impl FnOnce(Instant) + Send + 'static,
) {
    let deadline = Instant::now() + CLEANUP_GRACE;
    match start_recovery(deadline, is_idle, clean) {
        Ok(result) => {
            let _ = result.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        }
        Err(error) => eprintln!("Library recovery worker: {error}"),
    }
}

fn start_recovery(
    deadline: Instant,
    is_idle: impl Fn() -> bool + Send + 'static,
    clean: impl FnOnce(Instant) + Send + 'static,
) -> io::Result<Receiver<()>> {
    let (finished, result) = mpsc::channel();
    thread::Builder::new().spawn(move || {
        let _background = background();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            if is_idle() {
                break;
            }
            thread::sleep(left.min(Duration::from_millis(5)));
        }
        clean(deadline);
        let _ = finished.send(());
    })?;
    Ok(result)
}

fn maintain_adopted(root: PathBuf) {
    let deadline = Instant::now() + ADOPTED_MAINTENANCE;
    let (finished, result) = mpsc::channel();
    match thread::Builder::new().spawn(move || {
        let _background = background();
        if let Err(error) = mdcap_library::compress_one_adopted(&root, deadline) {
            eprintln!("Adopted original maintenance: {error}");
        }
        let _ = finished.send(());
    }) {
        Ok(_) => {
            let _ = result.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        }
        Err(error) => eprintln!("Adopted original maintenance worker: {error}"),
    }
}

fn background() -> Option<BackgroundThread> {
    BackgroundThread::enter()
        .map_err(|error| eprintln!("Could not lower maintenance priority: {error}"))
        .ok()
}

fn maintain(root: &Path, frozen: &Frozen, commit: &Commit) {
    let stored = &commit.stored;
    if let Err(error) = mdcap_library::describe(
        stored,
        &frozen.source.app,
        &frozen.source.title,
        frozen.pointer.map(|pt| (pt.x, pt.y)),
        &frozen.displays,
        frozen.cursor.as_ref(),
    ) {
        eprintln!("Capture description: {error}");
    }
    let image = mdcap_library::picture(
        frozen.pixels.as_ref(),
        frozen.bounds,
        frozen.bounds,
        &commit.coverage,
    );
    if let Err(error) = image.and_then(|img| mdcap_library::compress_original(stored, &img)) {
        eprintln!("Kept fast original: {error}");
        let _ = std::fs::OpenOptions::new()
            .append(true)
            .open(
                root.join("log")
                    .join(format!("shot-{}.log", stored.id.to_text())),
            )
            .and_then(|mut log| writeln!(log, "\nKept fast original: {error}"));
    }
}

type HeldPicture = Result<Option<(Vec<LiveFrame>, u32)>, HeldMiss>;

/// The held frame's staged copy being read on its own thread. The duplications were released
/// at the key, so the rebuild path can open its own while this runs.
enum HeldJob {
    Done(
        HeldPicture,
        Option<Instant>,
        Option<(HeldLease, u32)>,
        Vec<Rect>,
    ),
    Idle(HeldLease, u32),
    Reading {
        frames: mpsc::Receiver<ReadResult>,
        cancel: Arc<AtomicBool>,
        acquired_us: u32,
        lease: HeldLease,
        displays: Vec<Rect>,
    },
}

impl HeldJob {
    fn start(held: Result<Option<HeldLease>, HeldMiss>, worker: &Worker) -> Self {
        let frame = match held {
            Ok(Some(frame)) => frame,
            other => return Self::Done(other.map(|_| None), None, None, Vec::new()),
        };
        if !worker.run_gpu || worker.cancelled.load(Ordering::Acquire) {
            return Self::Done(
                Err(HeldMiss::new("off", "GPU disabled for this shot")),
                None,
                None,
                Vec::new(),
            );
        }
        let acquired_us = worker.clock.us(worker.key, frame.acquired);
        let mut job = Self::Idle(frame, acquired_us);
        job.select(interest_outputs(&worker.initial_interest));
        job
    }

    /// Requests only the currently interesting outputs. A changed selection cancels the old read.
    fn select(&mut self, displays: Vec<Rect>) {
        let placeholder = Self::Done(
            Err(HeldMiss::new("read", "held GPU worker stopped")),
            None,
            None,
            Vec::new(),
        );
        let old = std::mem::replace(self, placeholder);
        let (lease, acquired_us) = match old {
            Self::Idle(lease, time) => (lease, time),
            Self::Reading {
                frames,
                cancel,
                acquired_us,
                lease,
                displays: current,
            } => {
                if current == displays {
                    *self = Self::Reading {
                        frames,
                        cancel,
                        acquired_us,
                        lease,
                        displays: current,
                    };
                    return;
                }
                cancel.store(true, Ordering::Release);
                (lease, acquired_us)
            }
            Self::Done(picture, completed, lease, current) => {
                if current == displays || lease.is_none() {
                    *self = Self::Done(picture, completed, lease, current);
                    return;
                }
                lease.unwrap()
            }
        };
        if let Some(error) = lease
            .failures
            .iter()
            .find_map(|(rect, hdr, error)| (*hdr && displays.contains(rect)).then_some(error))
        {
            let miss = HeldMiss::key_frame(error);
            *self = Self::Done(Err(miss), None, Some((lease, acquired_us)), displays);
            return;
        }
        if let Some(miss) = lease.copy_miss(&displays) {
            *self = Self::Done(Err(miss), None, Some((lease, acquired_us)), displays);
            return;
        }
        if displays.is_empty() {
            *self = Self::Idle(lease, acquired_us);
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let (send, frames) = mpsc::channel();
        if lease
            .read
            .send((displays.clone(), Arc::clone(&cancel), send))
            .is_err()
        {
            *self = Self::Done(
                Err(HeldMiss::new("read", "held GPU worker stopped")),
                None,
                None,
                Vec::new(),
            );
        } else {
            *self = Self::Reading {
                frames,
                cancel,
                acquired_us,
                lease,
                displays,
            };
        }
    }

    fn pending(&self) -> bool {
        matches!(self, Self::Reading { .. })
    }
    fn idle(&self) -> bool {
        matches!(self, Self::Idle(..))
    }
    fn picture(&self) -> Option<&HeldPicture> {
        match self {
            Self::Done(picture, _, _, _) => Some(picture),
            _ => None,
        }
    }
    fn poll(&mut self) -> bool {
        self.wait(None)
    }
    fn finish(&mut self, deadline: Instant) -> &mut HeldPicture {
        self.wait(Some(deadline));
        if matches!(self, Self::Done(_, Some(completed), _, _) if *completed > deadline) {
            *self = Self::Done(
                Err(HeldMiss::new(
                    "read",
                    "held GPU readback missed the confirm deadline",
                )),
                None,
                None,
                Vec::new(),
            );
        }
        if self.picture().is_none() {
            *self = Self::Done(
                Err(HeldMiss::new("read", "no selected GPU output")),
                None,
                None,
                Vec::new(),
            );
        }
        match self {
            Self::Done(picture, _, _, _) => picture,
            _ => unreachable!("held read finished"),
        }
    }
    fn cancel(&mut self) {
        if let Self::Reading { cancel, .. } = self {
            cancel.store(true, Ordering::Release);
        }
        *self = Self::Done(
            Err(HeldMiss::new("cancelled", "shot cancelled")),
            None,
            None,
            Vec::new(),
        );
    }
    fn wait(&mut self, deadline: Option<Instant>) -> bool {
        let Self::Reading {
            frames,
            cancel,
            acquired_us,
            lease,
            displays,
        } = self
        else {
            return false;
        };
        let received = match deadline {
            None => match frames.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return false,
                Ok(result) => Ok(result),
                Err(mpsc::TryRecvError::Disconnected) => Err("held GPU worker stopped".into()),
            },
            Some(deadline) => frames
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .map_err(|error| match error {
                    mpsc::RecvTimeoutError::Timeout => {
                        cancel.store(true, Ordering::Release);
                        "held GPU readback missed the confirm deadline".to_owned()
                    }
                    mpsc::RecvTimeoutError::Disconnected => "held GPU worker stopped".into(),
                }),
        };
        let (completed, received) = match received {
            Ok((time, _)) if deadline.is_some_and(|deadline| time > deadline) => {
                cancel.store(true, Ordering::Release);
                (
                    None,
                    Err("held GPU readback missed the confirm deadline".into()),
                )
            }
            Ok((time, result)) => (Some(time), Ok(result)),
            Err(error) => (None, Err(error)),
        };
        let picture = match received {
            Ok(Ok(frames)) => Ok(Some((frames, *acquired_us))),
            Ok(Err(detail)) => Err(HeldMiss::new("read", detail)),
            Err(detail) => Err(HeldMiss::new("read", detail)),
        };
        *self = Self::Done(
            picture,
            completed,
            Some((lease.clone(), *acquired_us)),
            displays.clone(),
        );
        true
    }
}

fn interest_outputs(interest: &hdr::Interest) -> Vec<Rect> {
    match interest {
        hdr::Interest::Pointer(display) => display.iter().copied().collect(),
        hdr::Interest::Selection(displays) => displays.clone(),
    }
}

/// SDR pieces come from the key-time GDI copy; they need no GPU readback.
fn fill_held_sdr(
    held: &mut HeldPicture,
    pixels: &[u32],
    bounds: Rect,
    coverage: &[Rect],
) -> Result<(), String> {
    if let Ok(Some((frames, _))) = held {
        for frame in frames
            .iter_mut()
            .filter(|frame| !frame.hdr && frame.bgra.is_empty())
        {
            let image = mdcap_library::picture(pixels, bounds, frame.bounds, coverage)
                .map_err(|e| e.to_string())?;
            frame.bgra = image
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|pixel| [pixel[2], pixel[1], pixel[0], pixel[3]])
                .collect();
        }
    }
    Ok(())
}

/// Chooses the held frame or the rebuild. Returns the picture, its description, the frame time,
/// and the held frame's countable outcome: `used`, `none` (no held frame for this child) or the
/// miss kind.
fn choose_key_picture(
    held: &HeldPicture,
    rect: Rect,
    coverage: &[Rect],
    pieces: &[Rect],
    rebuild: impl FnOnce() -> (Option<hdr::ExactPicture>, String, Option<u32>),
) -> (Option<hdr::ExactPicture>, String, Option<u32>, &'static str) {
    let (kind, reason) = match held {
        // A timed-out acquisition can still own the duplication. Starting another one is not
        // reliable until that worker returns, so preserve the original GDI picture.
        Err(miss) if miss.kind == "timeout" && !miss.fallback_ready() => {
            return (
                None,
                format!("Held GPU unavailable ({miss}); GDI copy used"),
                None,
                "timeout",
            );
        }
        Ok(Some((frames, _)))
            if frames.iter().any(|frame| {
                frame.hdr
                    && frame.bgra.is_empty()
                    && pieces
                        .iter()
                        .any(|piece| frame.bounds.intersect(*piece).is_some())
            }) =>
        {
            (
                "no-frame",
                Some("selected HDR output had no key-time frame".to_owned()),
            )
        }
        // SDR pixels are already exact in the GDI copy, so no exact.png is written for them.
        Ok(Some((frames, _)))
            if !frames.iter().any(|frame| {
                frame.hdr
                    && pieces
                        .iter()
                        .any(|piece| frame.bounds.intersect(*piece).is_some())
            }) && !frames.is_empty() =>
        {
            ("sdr", None)
        }
        Ok(Some((frames, acquired_us))) => match live::crop(rect, frames, coverage, pieces) {
            Ok(picture) => {
                return (
                    Some(picture),
                    "Held GPU frame used".into(),
                    Some(*acquired_us),
                    "used",
                );
            }
            Err(reason) => ("crop", Some(reason.clone())),
        },
        Ok(None) => ("none", None),
        Err(miss) if matches!(miss.kind, "sdr" | "off") => (miss.kind, None),
        Err(miss) => (miss.kind, Some(miss.to_string())),
    };
    let (picture, info, time) = rebuild();
    let info = match reason {
        Some(reason) => format!("Held GPU unavailable ({reason}); {info}"),
        None => info,
    };
    (picture, info, time, kind)
}

/// The held frame as the writer takes it over, on the library worker once the original is
/// durable and before any GPU read: rejected if it covers other displays than the GDI original,
/// otherwise with every startup copy decided against that original (`verify_copies`).
fn take_held(held: HeldFrame, coverage: &[Rect], gdi: &[u32], bounds: Rect) -> HeldFrame {
    held.and_then(|held| match held {
        Some(frame) if !frame.matches(coverage) => Err(HeldMiss::key_frame(
            &KeyFrameError::LostDetail("held output coverage differs from captured displays"),
        )),
        Some(mut lease) => {
            lease.verify_copies(gdi, bounds);
            Ok(Some(lease))
        }
        None => Ok(None),
    })
}

fn write_shot(
    root: &Path,
    options: &Options,
    frozen: &Frozen,
    worker: Worker,
    commit: &Commit,
    held: HeldStart,
    send_clipboard: impl Fn(&[(mdcap_clip::FormatId, Vec<u8>)]) -> Result<(), ClipboardError>,
) -> ResultBox<Report> {
    let Frozen {
        pixels,
        source,
        bounds,
        coverage,
        windows,
        ..
    } = frozen;
    let bounds = *bounds;
    let Commit {
        stored,
        fields,
        durable_at,
        durable_ms,
        warnings,
        ..
    } = commit;
    let mut fields = fields.clone();
    fields.n = u32::try_from(stored.id.seq().saturating_add(1)).unwrap_or(u32::MAX);
    let mut provenance_update = Vec::new();
    for (key, frozen, late) in [
        ("app", &mut fields.app, &source.app),
        ("title", &mut fields.title, &source.title),
    ] {
        if frozen.is_empty() && !late.is_empty() {
            frozen.clone_from(late);
            provenance_update.push(format!("{key}={late}"));
        }
    }
    let held = take_held(held.collect(), coverage, pixels.as_ref(), bounds);
    if let Err(miss) = &held {
        miss.notify_late(worker.notify_requests.clone());
    }
    let held_source = match &held {
        Ok(Some(lease)) => lease.source.clone(),
        _ => "held_source=-".into(),
    };
    let mut held = HeldJob::start(held, &worker);
    let mut gpu = hdr::Jobs::new(&worker, frozen, *durable_at, *durable_at, options);
    let mut interest = worker.initial_interest.clone();
    let delivery = &worker.delivery;
    let wake = worker.wake;
    let copy = options.folder_copy.as_ref();
    let maintenance = warnings.clone();
    let pixels = pixels.as_ref();
    let mut logs = maintenance;
    let [reserve, encode, files, journal] = stored.commit_us;
    logs.push(format!("durability durable_ms={durable_ms} commit_us reserve={reserve} encode={encode} files={files} journal={journal}"));
    let mut next = worker.requests.try_recv().ok();
    // The joined page, once a scrolling capture has made it this capture's picture.
    let mut page = None;
    let (pick, confirmed) = 'input: loop {
        while let Some(request) = next {
            match request {
                Request::Log(line) => logs.push(line),
                Request::Interest(target) => {
                    held.select(interest_outputs(&target));
                    interest = target;
                }
                Request::GpuReady => {}
                Request::Scroll(scroll::Ask::Rows(width, reply)) => {
                    let rows = mdcap_library::scroll::Rows::create(stored, width);
                    let _ = reply.send(rows.map_err(|error| error.to_string()));
                    wake.post();
                }
                Request::Scroll(scroll::Ask::Commit(finished, reply)) => {
                    let result = scroll::commit(root, stored, &frozen.region_displays, *finished)
                        .map(|(committed, ready)| {
                            page = Some(committed);
                            ready
                        });
                    let _ = reply.send(result);
                    wake.post();
                }
                Request::Colour(colour) => {
                    if !options.no_clipboard {
                        match publish_clipboard(&Formats::text(&colour)) {
                            Ok(()) => {
                                let _ = delivery.send((format!("Copied {colour}"), Instant::now()));
                            }
                            Err(error) => {
                                logs.push(format!("Colour clipboard: {error}"));
                                let _ =
                                    delivery.send(("Colour copy failed".into(), Instant::now()));
                            }
                        }
                        wake.post();
                    }
                }
                Request::Text(text) => {
                    if !options.no_clipboard {
                        let copied = publish_clipboard(&Formats::text(&text));
                        if let Err(error) = &copied {
                            logs.push(format!("Text clipboard: {error}"));
                        }
                        let told = if copied.is_ok() {
                            TEXT_COPIED
                        } else {
                            TEXT_NOT_COPIED
                        };
                        let _ = delivery.send((told.into(), Instant::now()));
                        wake.post();
                    }
                }
                Request::Pick(pick, confirmed) => break 'input (pick, confirmed),
            }
            next = worker.requests.try_recv().ok();
        }
        if held.poll() {
            match held.picture() {
                Some(Ok(Some((frames, _))))
                    if !options.immediate() && !worker.preview_cancel.load(Ordering::Acquire) =>
                {
                    let _ = worker.preview.send(hdr::Preview {
                        control: None,
                        pictures: Ok(held_preview(frames)),
                    });
                    worker.wake.post();
                }
                _ => {}
            }
        }
        let outstanding = matches!(held.picture(), Some(Err(miss)) if miss.kind == "timeout" && !miss.fallback_ready());
        let waiting = held.pending()
            || !matches!(held.picture(), Some(Ok(Some(_))))
                && !held.idle()
                && !outstanding
                && gpu.update(
                    &interest,
                    *worker
                        .confirm_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()),
                );
        let received = if waiting {
            worker.requests.recv_timeout(Duration::from_millis(5))
        } else {
            worker
                .requests
                .recv()
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        };
        match received {
            Ok(request) => next = Some(request),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break (lost_pick(), Instant::now());
            }
        }
    };
    if pick.rect.is_none() {
        gpu.cancel();
        held.cancel();
    } else if let Some(rect) = pick.rect {
        let pieces = pick
            .repeat
            .as_ref()
            .map(|region| region.pieces.as_slice())
            .unwrap_or(std::slice::from_ref(&rect));
        held.select(covered_displays(coverage, pieces));
    }
    let held = held.finish(hdr::deadline(*durable_at, confirmed, options.immediate()));
    if let Err(error) = fill_held_sdr(held, pixels, bounds, coverage) {
        *held = Err(HeldMiss::new("crop", error));
    }
    if matches!(options.inject, Some(Injection::WorkerPanic)) {
        panic!("Injected panic in library worker");
    }
    let mut export = None;
    let mut outcome = Outcome::Cancelled;
    let mut notice = String::new();
    let mut failure = None;
    let mut thumbnail = None;
    let mut drag = None;
    match pick.action {
        Action::DisplaysChanged => notice = "The displays changed".into(),
        Action::NoWindow => {
            notice = notice::NO_WINDOW.into();
            failure = Some(notice.clone());
        }
        Action::Discard => {
            outcome = Outcome::Discarded;
            if let Err(error) = mdcap_library::discard(root, stored) {
                failure = Some(format!("Discard failed: {error}"));
                notice = "Discard failed".into();
            }
        }
        _ => {}
    }
    let mut picture_source = String::from("unused");
    let mut hdr_original = None;
    let mut final_rect = pick.rect;
    let mut selection_committed = false;
    if let Some(page) = page.filter(|_| outcome != Outcome::Discarded) {
        let done = scroll::deliver(
            root,
            stored,
            &page,
            pick.action,
            copy.filter(|_| !options.headless),
            !options.no_clipboard,
            &fields,
            &send_clipboard,
        )?;
        (outcome, notice, failure, export) = (done.outcome, done.notice, done.failure, done.export);
        logs.extend(done.log);
        picture_source = "scrolling".into();
        final_rect = Some(page.selection);
        selection_committed = true;
    }
    if let Some(mut rect) = pick.rect {
        let auto_copy = pick.action == Action::Quiet && options.after == Some(After::AutoCopy);
        outcome = Outcome::Saved;
        // A pin is its own notice, and a quiet auto-copy stays silent when it succeeds.
        if !matches!(pick.action, Action::Keep | Action::Pin) && !auto_copy {
            notice = "Saved".into();
        }
        let copy_test = options.hdr_copy_test && pick.action == Action::Copy;
        use mdcap_model::settings::FolderCopyMode;
        // The copy is made now, by this process, from the plan read for this capture. No
        // record of it is left in the capture's folder: nothing publishes a screenshot later.
        let destination = copy.and_then(|copy| copy.as_ref().ok()).and_then(|copy| {
            (!options.headless
                && (copy_test
                    || copy.mode == FolderCopyMode::All
                    || copy.mode == FolderCopyMode::Explicit && pick.action == Action::Save))
                .then_some(copy.target.as_ref())
                .flatten()
        });
        let mut folder_warning = copy.and_then(|copy| copy.as_ref().err()).cloned();
        let saving = destination.is_some();
        let mut notified = None;
        let mut rounded = pick.rounded;
        let outline = pick.outline;
        let key_rect = rect;
        let repeat = pick.repeat.as_ref().map(|region| region.pieces.as_slice());
        let key_pieces = repeat.unwrap_or(std::slice::from_ref(&key_rect));
        let snapshot = pick.snapshot;
        let mut held_kind = "none";
        if matches!(pick.picture, live::PickedPicture::Live(_)) {
            return Err("Freeze and preview the live frame before sharing".into());
        }
        let live_requested = !matches!(pick.picture, live::PickedPicture::Key);
        let (mut exact, information, gpu_frame_us) = if live_requested {
            gpu.cancel();
            let live = live::picture(
                pick.picture,
                rect,
                coverage,
                confirmed,
                if snapshot.is_some() {
                    None
                } else {
                    pick.window
                },
                repeat,
            )
            .map_err(io::Error::other)?
            .ok_or("The live picture was unavailable")?;
            if snapshot.is_none() {
                rect = live.rect;
                final_rect = Some(rect);
                rounded = live.rounded;
            }
            (Some(live.picture), live.label.to_owned(), None)
        } else {
            let (picture, info, time, kind) =
                choose_key_picture(held, rect, coverage, key_pieces, || {
                    gpu.choose(
                        covered_displays(coverage, key_pieces),
                        hdr::Selection {
                            confirmed,
                            rect,
                            pixels,
                            bounds,
                            coverage,
                            pieces: key_pieces,
                            windows,
                            panic: matches!(options.inject, Some(Injection::RebuildPanic)),
                        },
                    )
                });
            held_kind = kind;
            (picture, info, time)
        };
        for display in &frozen.region_displays {
            provenance_update.extend(
                repeat
                    .unwrap_or(std::slice::from_ref(&rect))
                    .iter()
                    .filter_map(|&piece| display.record_piece(piece)),
            );
        }
        let started = gpu.started_us;
        let gpu_frame_ms = gpu_frame_us.map(|us| us / 1_000);
        picture_source = format!(
            "{information} held={held_kind} {held_source} durable_ms={durable_ms} gpu_frame_ms={gpu_frame_ms:?} gpu_frame_us={gpu_frame_us:?} gpu_after_store_us={started:?} confirm_to_decision_ms={}",
            confirmed.elapsed().as_millis()
        );
        if let Some(outline) = &outline {
            provenance_update.extend(outline.record_lines(rect));
        } else if let Some(rounded) = rounded {
            let r = rounded.frame;
            provenance_update.push(format!(
                "selection_rounding={},{},{},{},{}",
                r.x, r.y, r.w, r.h, rounded.radius
            ));
        } else {
            provenance_update.push("selection_rounding=none".into());
        }
        if let Some(pieces) = snapshot.as_ref().map(|s| s.coverage.as_slice()).or(repeat) {
            let coverage = pieces
                .iter()
                .map(|r| format!("{},{},{},{}", r.x, r.y, r.w, r.h))
                .collect::<Vec<_>>()
                .join(";");
            provenance_update.push(format!("selection_coverage={coverage}"));
        }
        let copying = matches!(pick.action, Action::Copy | Action::Quiet) && !options.no_clipboard;
        let copying_file = pick.action == Action::CopyFile && !options.no_clipboard;
        let dragging = pick.action == Action::Drag && !options.headless;
        let pinning = pick.action == Action::Pin;
        let has_exact = snapshot
            .as_ref()
            .map_or(exact.is_some(), |s| s.shown_rebuild);
        if needs_delivery_pixels(
            saving || dragging || copying_file || pinning,
            copying,
            has_exact,
        ) || !pick.objects.is_empty()
            || exact.is_some()
            || snapshot.is_some()
        {
            fields.width = rect.w as u32;
            fields.height = rect.h as u32;
            if let Some(mark) = mdcap_library::annotations::stage_initial(stored, &pick.objects)? {
                provenance_update.push(mark);
            }
            // What the selection leaves out of its rectangle, alike in the SDR picture and in
            // the HDR original beside it.
            let shaped = rounded.is_some() || outline.is_some();
            let cut = |rgba: &mut [u8]| {
                if let Some(outline) = &outline {
                    outline.apply(rect, rgba);
                } else if let Some(rounded) = rounded {
                    rounded.apply(rect, rgba);
                }
            };
            if let Some(exact) = exact.as_mut().filter(|_| shaped) {
                cut(&mut exact.image.rgba);
                if let Some(words) = &mut exact.hdr {
                    for (rgba, half) in exact
                        .image
                        .rgba
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(words.as_chunks_mut::<4>().0.iter_mut())
                    {
                        if rgba[3] == 0 {
                            half.fill(0);
                        } else if rgba[3] != 255 {
                            half[3] = mdcap_capture::half_opacity(rgba[3]);
                        }
                    }
                }
            }
            let (expected, shown) = if let Some(snapshot) = snapshot {
                (Arc::unwrap_or_clone(snapshot.base), snapshot.rendered)
            } else if let Some(exact) = &exact {
                (exact.image.clone(), None)
            } else {
                let mut base =
                    mdcap_library::picture(pixels, bounds, rect, repeat.unwrap_or(coverage))?;
                cut(&mut base.rgba);
                (base, None)
            };
            let installed = has_exact
                .then(|| mdcap_library::publish_exact(stored, &mdcap_library::png(&expected)?))
                .transpose()?;
            let asset = if has_exact {
                "exact.png"
            } else {
                "original.png"
            };
            provenance_update.push(format!("picture_file={asset}"));
            let confirmation = if live_requested {
                "confirmed-live"
            } else {
                "confirmed-key"
            };
            if let Err(error) = mdcap_library::finish(
                root,
                stored,
                Some(rect),
                confirmation,
                None,
                &picture_source,
                &provenance_update,
            ) {
                if let Some(installed) = installed {
                    let _ = installed.discard_uncommitted(root, stored.id);
                }
                return Err(error.into());
            }
            selection_committed = true;
            let source = mdcap_library::stored_screenshot_source(root, stored)?;
            let prepared = mdcap_library::annotations::output_checked(
                root,
                &source,
                Some((&expected, &pick.objects)),
                &|| Ok(()),
            )?;
            if let Some(shown) = shown {
                prepared.check_preview(&shown)?;
            }
            let picture = prepared.image();
            let png = mdcap_library::png(picture)?;
            if dragging {
                notice = "Screenshot ready to drag".into();
            }
            {
                if copying {
                    match send_clipboard(&crate::annotation::picture_formats(picture, png.clone())?)
                    {
                        Ok(()) => {
                            if !auto_copy {
                                let copied = format!("Copied {} × {}", rect.w, rect.h);
                                let _ = delivery.send((copied.clone(), confirmed));
                                notified = Some(confirmed.elapsed().as_micros());
                                wake.post();
                                if failure.is_none() {
                                    notice = copied;
                                }
                            } else if failure.is_none() {
                                notice.clear();
                            }
                            outcome = if export.is_some() {
                                Outcome::CopiedAndSaved
                            } else {
                                Outcome::Copied
                            };
                        }
                        Err(error) => {
                            notice = if matches!(error, ClipboardError::Busy(_)) {
                                "Clipboard busy"
                            } else {
                                "Clipboard failed"
                            }
                            .into();
                            failure = Some(match failure {
                                Some(prior) => format!("{prior}. {error}"),
                                None => format!("Saved to the library. {error}"),
                            });
                        }
                    }
                }
                if let Some(destination) = destination {
                    let saved = mdcap_library::save_with_template(
                        root,
                        &destination.folder,
                        &fields,
                        &png,
                        &destination.template,
                    );
                    match saved {
                        Ok(path) => {
                            if options.script.is_some() {
                                mdcap_library::verify_image(&path, picture)?;
                            }
                            export = Some(path);
                            if outcome == Outcome::Copied {
                                outcome = Outcome::CopiedAndSaved;
                            }
                            if copy_test {
                                notice = "Copy ready (test)".into();
                            }
                        }
                        Err(error) => {
                            // The capture is in the library; the copy is reported as
                            // uncertain, as any other folder-copy problem is.
                            folder_warning = Some(error.to_string());
                        }
                    }
                }
                if copy_test && export.is_some() {
                    let _ = delivery.send((notice.clone(), confirmed));
                    notified = Some(confirmed.elapsed().as_micros());
                    wake.post();
                }
                if copying_file {
                    // The file on the clipboard is staged in the handoff area, not taken from
                    // the folder copy, so it does not depend on whether that copy was made.
                    // Each outcome is reported; neither failure hides the other.
                    let folder_failed = folder_warning.is_some();
                    match copy_as_file(root, &prepared, &send_clipboard) {
                        Ok(()) => {
                            notice = if folder_failed {
                                "Copied as file. Folder save failed"
                            } else {
                                "Copied as file"
                            }
                            .into();
                            outcome = if export.is_some() {
                                Outcome::CopiedAndSaved
                            } else {
                                Outcome::Copied
                            };
                        }
                        Err((busy, error)) => {
                            notice = if folder_failed {
                                "Copy as file and folder save failed"
                            } else if busy {
                                "Clipboard busy"
                            } else {
                                "Copy as file failed"
                            }
                            .into();
                            failure = Some(match failure {
                                Some(prior) => format!("{prior}. Copy as file failed: {error}"),
                                None => {
                                    format!("Saved to the library. Copy as file failed: {error}")
                                }
                            });
                        }
                    }
                }
                if let Some(exact) = &exact {
                    use std::fmt::Write as _;
                    let _ = write!(
                        picture_source,
                        " delivery_us={notified:?} enhancement_start_us={} ",
                        confirmed.elapsed().as_micros()
                    );
                    let status = hdr::publish(stored, exact);
                    let _ = write!(picture_source, "enhancement={asset} hdr={status}");
                    hdr_original = Some(status);
                }
                // The thumbnail hands out the verified picture from the handoff area, so
                // it does not depend on whether this capture got a folder copy.
                if pick.action == Action::Quiet
                    && !auto_copy
                    && let Some(image) = crate::annotation::note_thumbnail(picture)
                {
                    thumbnail = Some(ShotThumbnail { image, prepared });
                } else if dragging {
                    drag = Some(prepared);
                }
            }
        }
        if let Some(detail) = folder_warning {
            logs.push(format!("Folder copy: {detail}"));
            // Copy as file already says that the folder copy failed, beside its own outcome.
            if !copying_file {
                notice = crate::folder_copy::UNCERTAIN.into();
            }
        }
    }

    if outcome != Outcome::Discarded {
        if final_rect.is_some() && failure.is_none() && pick.action == Action::Edit {
            outcome = Outcome::OpenedInEditor;
        }
        if final_rect.is_some() && failure.is_none() && pick.action == Action::Pin {
            outcome = Outcome::Pinned;
        }
        if !selection_committed {
            provenance_update.extend(
                user_cancel_mark(pick.action, pick.user_cancel, final_rect).map(String::from),
            );
            mdcap_library::finish(
                root,
                stored,
                final_rect,
                outcome.to_text(),
                export.as_deref(),
                &picture_source,
                &provenance_update,
            )?;
        } else {
            // The selection record was committed before anything left mdcap and is not
            // written again. What happened afterwards goes into the capture's metadata.
            if let Err(error) =
                mdcap_library::record_delivery(stored, outcome.to_text(), hdr_original.as_deref())
            {
                logs.push(format!("Delivery metadata: {error}"));
            }
            if let Some(path) = export.as_deref() {
                mdcap_library::record_export(root, stored, path)?;
            }
        }
    }
    logs.push(format!("picture={picture_source}"));
    if options.script.is_some() {
        for line in logs.iter().filter(|line| {
            line.starts_with("profile ")
                || line.starts_with("durability ")
                || line.starts_with("first_frame ")
                || line.starts_with("repaint")
                || line.starts_with("preview skipped")
                || line.starts_with("max_active_pump_gap_us=")
        }) {
            eprintln!("{line}");
        }
    }
    if !logs.is_empty() {
        let log_dir = root.join("log");
        let written = std::fs::create_dir_all(&log_dir).and_then(|()| {
            std::fs::write(
                log_dir.join(format!("shot-{}.log", stored.id.to_text())),
                logs.join("\n"),
            )
        });
        if let Err(error) = written {
            eprintln!("Could not write capture log: {error}");
        }
    }

    if options.script.is_some() {
        eprintln!(
            "verified_png id={} original=true export={}",
            stored.id.to_text(),
            export.is_some()
        );
    }
    if options.script.is_some() {
        eprintln!("picture={picture_source}");
    }
    Ok(Report {
        confirmed,
        id: stored.id.to_text(),
        outcome,
        notice,
        failure,
        opens: final_rect.is_some() && outcome != Outcome::Discarded,
        thumbnail,
        drag,
    })
}

fn held_preview(frames: &[LiveFrame]) -> Vec<(Rect, Vec<u8>)> {
    frames
        .iter()
        .filter(|frame| frame.hdr)
        .map(|frame| (frame.bounds, frame.bgra.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_says_how_long_the_window_geometry_took_and_what_running_out_means() {
        assert_eq!(
            geometry_log("key", Duration::from_micros(1234), true),
            "elements geometry=key us=1234"
        );
        assert_eq!(
            geometry_log("refreeze", Duration::from_micros(8012), false),
            "elements geometry=refreeze us=8012 over the 8 ms budget: \
             whole windows from the window list, no controls"
        );
    }

    #[test]
    #[ignore = "requires a visible fixture on the laptop's unlocked interactive desktop"]
    fn live_own_window_control_rectangles() {
        use mdcap_capture::{
            Modifiers, Wake,
            elements::{
                ScanLimits,
                test_support::{LiveFixture, Scenario, with_live_fixture},
            },
            next_event,
        };

        let run = |fixture: LiveFixture<'_>| {
            let clock = Clock::new().unwrap();
            let capture = fixture.capture;
            let displays = [Display {
                rect: capture.rect,
                dpi: fixture
                    .metadata
                    .displays
                    .iter()
                    .find(|display| display.rect.intersect(capture.rect).is_some())
                    .map_or(96, |display| display.dpi),
                id: 0,
            }];
            let centre = |rect: Rect| Pt::new(rect.x + rect.w / 2, rect.y + rect.h / 2);
            let whole = fixture.window.intersect(capture.rect).unwrap();
            let resting = Pt::new(whole.right() - 20, whole.y + 20);
            let mut aim = Aim::new(
                capture.rect,
                resting,
                &fixture.metadata.windows,
                &displays,
                &Mode::Select,
            );
            aim.aim_at_frozen_picture(Some(fixture.freeze.index()));
            // The real overlay, covering the fixture window's frame and nothing else.
            let mut overlay = Overlay::open_with_hidden(
                capture,
                &[capture.rect],
                clock,
                EarlyKeys::register(false),
                None,
            )
            .unwrap();
            let live = live::LiveAim::default();
            let edit = annotate::Edit::new();
            let mut draw = Draw::new(true);
            let mut show = |aim: &mut Aim<'_>, overlay: &mut Overlay<'_>| {
                let mut chrome = Chrome::default();
                paint(overlay, aim, &mut draw, false, &mut chrome, (&live, &edit)).unwrap();
            };
            show(&mut aim, &mut overlay);
            // The window is outlined at the first paint, before any scan exists.
            assert_eq!(aim.outline().map(|target| target.rect), Some(whole));

            // As in `interact`: the scan starts after the first paint with the overlay
            // open, and its reports arrive as wakes on this thread's message queue.
            aim.start_elements(
                fixture.freeze,
                ScanLimits {
                    per_window: Duration::from_millis(750),
                    overall: Duration::from_secs(1),
                    ..ScanLimits::default()
                },
                Wake::current(),
            );
            assert!(!aim.scan_finished(), "the scan did not start");
            let deadline = Instant::now() + Duration::from_secs(4);
            while !aim.scan_finished() {
                assert!(Instant::now() < deadline, "the scan did not finish");
                // Only wakes are taken. Anything else on the queue is not this test's input.
                if matches!(next_event(Some(20)).unwrap(), Event::Wake) {
                    aim.elements_wake();
                }
            }
            // What the product logs for the capture: which windows were asked, and what
            // each offers or why it offers nothing.
            let log = aim.take_element_log();
            for line in &log {
                eprintln!("element fixture {:?}: {line}", fixture.scenario);
            }
            let expected = if fixture.controls {
                "elements window=0 offered=1"
            } else {
                "elements window=0 withheld=changed"
            };
            assert!(log.iter().any(|line| line == expected), "{log:?}");
            // No scan report changed the outline.
            assert_eq!(aim.outline().map(|target| target.rect), Some(whole));

            // Input goes to the reducer as fixture-local points. No system input, hotkey,
            // clipboard publication or other window is involved.
            let mods = Modifiers::default();
            aim.stamp(None);
            let rounded = fixture.metadata.windows[0].rounded;
            // The complete offer, read through hit tests over the whole window: the
            // unchanged visible button where controls are offered at all, the window
            // where the freeze shows it, and nothing under the click-through cover.
            for y in (whole.y..whole.bottom()).step_by(3) {
                for x in (whole.x..whole.right()).step_by(3) {
                    let at = Pt::new(x, y);
                    aim.event(Event::Move(at, mods, false));
                    let expected = if fixture.cover.contains(at)
                        || rounded.is_some_and(|rounded| rounded.alpha(at) != 255)
                    {
                        None
                    } else if fixture.controls && fixture.visible.contains(at) {
                        Some(fixture.visible)
                    } else {
                        Some(whole)
                    };
                    assert_eq!(
                        aim.outline().map(|target| target.rect),
                        expected,
                        "{:?} at {at:?}",
                        fixture.scenario
                    );
                }
            }
            for elsewhere in [fixture.moved.0, fixture.moved.1] {
                aim.event(Event::Move(centre(elsewhere), mods, false));
                show(&mut aim, &mut overlay);
                assert_eq!(aim.outline().unwrap().rect, whole);
            }
            aim.event(Event::Move(centre(fixture.covered), mods, false));
            show(&mut aim, &mut overlay);
            assert!(aim.outline().is_none());

            let pointer = centre(fixture.visible);
            let before_paint = mdcap_capture::tick_now();
            aim.event(Event::Move(pointer, mods, false));
            show(&mut aim, &mut overlay);
            let painted = mdcap_capture::tick_now();
            let click =
                |aim: &mut Aim<'_>,
                 overlay: &mut Overlay<'_>,
                 show: &mut dyn FnMut(&mut Aim<'_>, &mut Overlay<'_>)| {
                    // The real input clock, as `interact` stamps a hand's press.
                    let pressed = mdcap_capture::tick_now();
                    aim.stamp(Some(pressed));
                    aim.event(Event::Down(pointer, mods));
                    show(aim, overlay);
                    aim.stamp(Some(mdcap_capture::tick_now()));
                    aim.event(Event::Up(pointer, mods));
                    show(aim, overlay);
                    pressed
                };
            if !fixture.controls {
                // A window appeared in front of the fixture window after the freeze: the
                // window offers no controls, and is itself still offered everywhere the
                // freeze shows it, including where the newcomer now sits.
                assert_eq!(aim.outline().unwrap().rect, whole);
                click(&mut aim, &mut overlay, &mut show);
                assert_eq!(aim.selection.rect(), Some(whole));
                aim.close_elements();
                overlay.hide();
                return;
            }
            assert_eq!(aim.outline().unwrap().rect, fixture.visible);
            // Independently of the reducer: the shade windows on screen have exactly the
            // button cut out of them.
            assert_eq!(overlay.shade_holes().unwrap(), [fixture.visible]);

            // A press right after the button's outline first appeared takes the window.
            let pressed = click(&mut aim, &mut overlay, &mut show);
            if pressed.wrapping_sub(before_paint) < 64 {
                assert_eq!(aim.selection.rect(), Some(whole));
            }
            aim.event(Event::Right);
            show(&mut aim, &mut overlay);
            assert_eq!(aim.selection.rect(), None);
            assert_eq!(overlay.shade_holes().unwrap(), [fixture.visible]);
            // The same outline, hidden by that click and shown again, is not a new one.
            // Once it has been the outline for long enough, the click takes the button.
            while mdcap_capture::tick_now().wrapping_sub(painted) < 96 {
                let _ = next_event(Some(10)).unwrap();
            }
            click(&mut aim, &mut overlay, &mut show);
            assert_eq!(aim.selection.rect(), Some(fixture.visible));
            assert_eq!(overlay.shade_holes().unwrap(), [fixture.visible]);
            let action = aim.event(Event::Key(mdcap_capture::Key::Copy)).unwrap();
            assert_eq!(
                picked(action, false, &aim, &live, &[capture.rect]).rect,
                Some(fixture.visible)
            );
            aim.close_elements();
            overlay.hide();
        };
        with_live_fixture(Scenario::Still, run);
        // The first scan gave its slot back before its end could be seen.
        with_live_fixture(Scenario::WindowInFront, run);
    }

    #[test]
    fn write_shot_delivers_the_verified_annotation_preview_to_each_outbound_route() {
        use mdcap_clip::{FormatId, Pixels};
        use mdcap_library::annotations::{self, Document, Geometry, Object};
        for (action, freeform) in [
            (Action::Copy, false),
            (Action::CopyFile, false),
            (Action::Quiet, false),
            (Action::Drag, false),
            // A freeform selection goes out by the same routes, cut along its outline.
            (Action::Copy, true),
            (Action::CopyFile, true),
            (Action::Drag, true),
            (Action::Save, false),
            (Action::Save, true),
        ] {
            let directory = crate::annotation::TestDirectory::new("write-shot");
            let root = directory.path().join("library");
            let folder = directory.path().join("exports");
            let bounds = Rect::new(-16, 7, 56, 52);
            let rect = Rect::new(-11, 13, 44, 36);
            let pixels = vec![0x002b6584; bounds.w as usize * bounds.h as usize];
            let fields = mdcap_model::names::Fields {
                year: 2026,
                month: 12,
                day: 11,
                ..Default::default()
            };
            let stored = mdcap_library::store(
                &root,
                &mdcap_library::Shot {
                    time_ms: 10,
                    fields: fields.clone(),
                    bounds,
                    pointer: None,
                    displays: "",
                    coverage: &[bounds],
                    cursor: None,
                },
                &pixels,
            )
            .unwrap();
            let original = std::fs::read(stored.directory.join("original.png")).unwrap();
            let frozen = Frozen {
                pixels: ShotPixels::Fixture(pixels.into()),
                source: Default::default(),
                bounds,
                coverage: vec![bounds],
                region_displays: vec![],
                pointer: None,
                displays: String::new(),
                cursor: None,
                windows: vec![],
            };
            let mut base =
                mdcap_library::picture(frozen.pixels.as_ref(), bounds, rect, &[rect]).unwrap();
            let outline = freeform.then(|| {
                mdcap_model::outline::Outline::parse("v1;0,0;43,0;43,35;4,30", rect).unwrap()
            });
            if let Some(outline) = &outline {
                outline.apply(rect, &mut base.rgba);
            }
            // The pointer that P showed on the overlay, then a mark drawn over it.
            let cursor = mdshared_text::image::Image::new(5, 7, [250, 250, 250, 255].repeat(35));
            let pointer = annotations::pointer::object(&cursor.unwrap(), Pt::new(20, 4)).unwrap();
            let objects = Document {
                crop: None,
                objects: vec![
                    pointer,
                    Object {
                        colour: [200, 38, 22],
                        shape: Geometry::Arrow {
                            from: [2., 2.],
                            to: [36., 28.],
                            width: 4.,
                        },
                    },
                ],
            };
            let flat = annotations::composite(base.clone(), &objects).unwrap();
            assert_eq!(flat.pixel(22, 5), Some([250, 250, 250, 255]));
            // The arrow is drawn over the cut picture, whose lower left corner stays clear.
            let corner = (rect.h as usize - 1) * rect.w as usize * 4 + 3;
            assert_eq!(flat.rgba[corner], if freeform { 0 } else { 255 });
            let want_png = mdcap_library::png(&flat).unwrap();
            let now = Instant::now();
            let clock = Clock::new().unwrap();
            let (send, requests) = mpsc::channel();
            let (preview, _) = mpsc::channel();
            let (delivery, _) = mpsc::channel();
            let hdr = action == Action::Save;
            let picture = if hdr {
                let count = (bounds.w * bounds.h) as usize;
                live::PickedPicture::Refrozen(Arc::new(mdcap_capture::LiveSample {
                    frames: vec![LiveFrame {
                        bounds,
                        bgra: [5, 10, 15, 255].repeat(count),
                        rgba: [0x4000, 0x3c00, 0x3c00, 0x3c00].repeat(count),
                        hdr: true,
                        white: 1.,
                    }],
                    windows: vec![],
                    stacking: None,
                }))
            } else {
                live::PickedPicture::Key
            };
            // A late selection may have different geometry. Confirmation uses the shown triple.
            let mut pick = Pick {
                action,
                user_cancel: false,
                rect: Some(bounds),
                rounded: None,
                outline: None,
                window: None,
                repeat: None,
                picture,
                objects: objects.clone(),
                snapshot: None,
            };
            pick.freeze(annotate::Snapshot {
                rect,
                rounded: None,
                outline,
                repeat: None,
                coverage: vec![rect],
                base: base.into(),
                rendered: Some(flat.clone()),
                shown_rebuild: hdr,
            });
            send.send(Request::Pick(pick, now)).unwrap();
            let worker = Worker {
                requests,
                notify_requests: std::sync::Weak::new(),
                preview,
                delivery,
                wake: Wake::current(),
                cancelled: Default::default(),
                run_gpu: false,
                initial_interest: hdr::Interest::Selection(vec![bounds]),
                preview_cancel: Default::default(),
                confirm_state: Default::default(),
                gpu_flights: Default::default(),
                clock,
                key: clock.now(),
            };
            let commit = Commit {
                stored,
                fields,
                durable_at: now,
                durable_ms: 0,
                coverage: vec![bounds],
                warnings: vec![],
            };
            let payload = std::cell::RefCell::new(Vec::new());
            let report = write_shot(
                &root,
                &Options {
                    folder: Some(folder),
                    no_gpu: true,
                    ..Options::default()
                },
                &frozen,
                worker,
                &commit,
                HeldStart::Decided(Ok(None)),
                |formats| {
                    payload.borrow_mut().extend_from_slice(formats);
                    Ok(())
                },
            )
            .unwrap();
            assert!(report.failure.is_none());
            let entry = mdcap_library::history_entry(&root, commit.stored.id, || Ok(()))
                .unwrap()
                .unwrap();
            assert!(entry.capture.annotated);
            // Reopened, the picture under the annotations is the same cut one.
            let (reopened, source) = mdcap_library::load_screenshot(&entry, &|| Ok(())).unwrap();
            assert_eq!(source.output(), mdcap_library::Output::Allowed);
            assert_eq!(reopened.rgba[corner], if freeform { 0 } else { 255 });
            assert_eq!(annotations::load(&entry).unwrap(), objects);
            if hdr {
                assert!(commit.stored.directory.join("original.jxr").is_file());
                assert!(commit.stored.directory.join("exact.png").is_file());
            }
            // The final outcome and the HDR original's fate are in the metadata, written
            // after they happened, and the selection was committed to the journal once.
            let meta = std::fs::read_to_string(commit.stored.directory.join("meta.txt")).unwrap();
            let fact = |key: &str| {
                meta.lines()
                    .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            };
            assert_eq!(fact("delivery"), Some(report.outcome.to_text()), "{meta}");
            assert_eq!(
                fact("outcome"),
                Some(if hdr {
                    "confirmed-live"
                } else {
                    "confirmed-key"
                })
            );
            assert_eq!(fact("hdr_original"), hdr.then_some("original.jxr"));
            let journal = std::fs::read_to_string(root.join("journal.txt")).unwrap();
            assert_eq!(journal.matches("\tpicture_file=").count(), 1, "{journal}");
            let files = |directory: &Path| -> Vec<String> {
                std::fs::read_dir(directory)
                    .into_iter()
                    .flatten()
                    .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                    .collect()
            };
            let outgoing = root.join(mdcap_library::handoff::DIR);
            if let Some(path) = entry.capture.copied_to {
                assert_eq!(std::fs::read(path).unwrap(), want_png);
            }
            match action {
                Action::Copy | Action::Quiet => {
                    let payload = payload.into_inner();
                    assert_eq!(payload[0], (FormatId::Png, want_png.clone()));
                    let pixels = Pixels::new(flat.width, flat.height, &flat.rgba).unwrap();
                    assert_eq!(payload[1], (FormatId::DibV5, mdcap_clip::dibv5(&pixels)));
                    assert_eq!(payload[2], (FormatId::Dib, mdcap_clip::dib(&pixels)));
                }
                Action::CopyFile => {
                    let payload = payload.into_inner();
                    let words: Vec<_> = payload[0].1[20..]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .copied()
                        .map(u16::from_le_bytes)
                        .take_while(|word| *word != 0)
                        .collect();
                    assert_eq!(payload[0].0, FormatId::HDrop);
                    let named = PathBuf::from(String::from_utf16(&words).unwrap());
                    assert_eq!(std::fs::read(&named).unwrap(), want_png);
                    // The clipboard names a file outside the capture's folder.
                    assert_eq!(named.parent().unwrap(), outgoing);
                }
                Action::Drag => {
                    let staged =
                        mdcap_library::handoff::stage(&root, &report.drag.unwrap(), &|| {
                            Ok(Vec::new())
                        })
                        .unwrap();
                    assert_eq!(std::fs::read(staged.path()).unwrap(), want_png);
                }
                _ => {}
            }
            assert!(
                files(&commit.stored.directory)
                    .iter()
                    .all(|name| !name.contains("handoff") && !name.ends_with(".owned")),
            );
            if let Some(thumbnail) = report.thumbnail {
                assert_eq!(
                    thumbnail.image.rgba,
                    crate::annotation::note_thumbnail(&flat).unwrap().rgba
                );
                let staged =
                    mdcap_library::handoff::stage(&root, &thumbnail.prepared, &|| Ok(Vec::new()))
                        .unwrap();
                assert_eq!(std::fs::read(staged.path()).unwrap(), want_png);
            }
            assert_eq!(
                std::fs::read(commit.stored.directory.join("original.png")).unwrap(),
                original
            );
        }
    }

    /// Runs one annotated Copy as file through `write_shot` with `options`, and returns the
    /// report, the file the clipboard names and the expected PNG bytes.
    fn copy_file_shot(
        directory: &crate::annotation::TestDirectory,
        options: &Options,
        clipboard: Result<(), ClipboardError>,
    ) -> (Report, Option<PathBuf>, Vec<u8>) {
        use mdcap_clip::FormatId;
        use mdcap_library::annotations::{self, Document, Geometry, Object};
        let root = directory.path().join("library");
        let bounds = Rect::new(0, 0, 40, 30);
        let rect = Rect::new(4, 3, 30, 20);
        let pixels = vec![0x0041_6a8c; bounds.w as usize * bounds.h as usize];
        let fields = mdcap_model::names::Fields {
            year: 2026,
            month: 12,
            day: 11,
            ..Default::default()
        };
        let stored = mdcap_library::store(
            &root,
            &mdcap_library::Shot {
                time_ms: 10,
                fields: fields.clone(),
                bounds,
                pointer: None,
                displays: "",
                coverage: &[bounds],
                cursor: None,
            },
            &pixels,
        )
        .unwrap();
        let frozen = Frozen {
            pixels: ShotPixels::Fixture(pixels.into()),
            source: Default::default(),
            bounds,
            coverage: vec![bounds],
            region_displays: vec![],
            pointer: None,
            displays: String::new(),
            cursor: None,
            windows: vec![],
        };
        let base = mdcap_library::picture(frozen.pixels.as_ref(), bounds, rect, &[rect]).unwrap();
        let objects = Document {
            crop: None,
            objects: vec![Object {
                colour: [20, 160, 40],
                shape: Geometry::Line {
                    from: [1., 1.],
                    to: [25., 15.],
                    width: 3.,
                },
            }],
        };
        let flat = annotations::composite(base.clone(), &objects).unwrap();
        let want_png = mdcap_library::png(&flat).unwrap();
        let now = Instant::now();
        let clock = Clock::new().unwrap();
        let (send, requests) = mpsc::channel();
        let (preview, _) = mpsc::channel();
        let (delivery, _) = mpsc::channel();
        let mut pick = Pick {
            action: Action::CopyFile,
            user_cancel: false,
            rect: Some(rect),
            rounded: None,
            outline: None,
            window: None,
            repeat: None,
            picture: live::PickedPicture::Key,
            objects,
            snapshot: None,
        };
        pick.freeze(annotate::Snapshot {
            rect,
            rounded: None,
            outline: None,
            repeat: None,
            coverage: vec![rect],
            base: base.into(),
            rendered: Some(flat),
            shown_rebuild: false,
        });
        send.send(Request::Pick(pick, now)).unwrap();
        let worker = Worker {
            requests,
            notify_requests: std::sync::Weak::new(),
            preview,
            delivery,
            wake: Wake::current(),
            cancelled: Default::default(),
            run_gpu: false,
            initial_interest: hdr::Interest::Selection(vec![bounds]),
            preview_cancel: Default::default(),
            confirm_state: Default::default(),
            gpu_flights: Default::default(),
            clock,
            key: clock.now(),
        };
        let commit = Commit {
            stored,
            fields,
            durable_at: now,
            durable_ms: 0,
            coverage: vec![bounds],
            warnings: vec![],
        };
        let named = std::cell::RefCell::new(None);
        let clipboard = std::cell::RefCell::new(Some(clipboard));
        let report = write_shot(
            &root,
            options,
            &frozen,
            worker,
            &commit,
            HeldStart::Decided(Ok(None)),
            |formats| {
                let (format, bytes) = &formats[0];
                assert_eq!(*format, FormatId::HDrop);
                let words: Vec<_> = bytes[20..]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .map(u16::from_le_bytes)
                    .take_while(|word| *word != 0)
                    .collect();
                let path = PathBuf::from(String::from_utf16(&words).unwrap());
                // The file is there, with the previewed pixels, while the clipboard is set.
                assert!(path.is_file());
                *named.borrow_mut() = Some(path);
                clipboard.borrow_mut().take().unwrap()
            },
        )
        .unwrap();
        (report, named.into_inner(), want_png)
    }

    /// The folder-copy plan of a run that names its folder on the command line.
    fn copy_to(folder: &Path) -> crate::folder_copy::Plan {
        crate::folder_copy::resolve(
            &crate::folder_copy::scripted(),
            false,
            Some(folder),
            mdcap_library::default_folder,
        )
        .unwrap()
    }

    #[test]
    fn copy_as_file_stages_and_publishes_without_the_folder_copy() {
        let outgoing = |directory: &crate::annotation::TestDirectory| {
            directory
                .path()
                .join("library")
                .join(mdcap_library::handoff::DIR)
        };
        // No folder copy is made (headless runs make none).
        let directory = crate::annotation::TestDirectory::new("copy-file-no-folder");
        let options = Options {
            folder: Some(directory.path().join("exports")),
            headless: true,
            no_gpu: true,
            ..Options::default()
        };
        let (report, named, want_png) = copy_file_shot(&directory, &options, Ok(()));
        let named = named.expect("Copy as file published nothing without the folder copy");
        assert_eq!(named.parent().unwrap(), outgoing(&directory));
        assert_eq!(std::fs::read(&named).unwrap(), want_png);
        assert_eq!(report.outcome, Outcome::Copied);
        assert_eq!(report.notice, "Copied as file");
        assert!(report.failure.is_none(), "{:?}", report.failure);
        assert!(!directory.path().join("exports").exists());

        // The folder copy fails: Copy as file still publishes, and the failure is reported.
        let directory = crate::annotation::TestDirectory::new("copy-file-folder-fails");
        let blocked = directory.path().join("exports");
        std::fs::write(&blocked, b"a file where the folder should be").unwrap();
        let options = Options {
            folder_copy: Some(Ok(copy_to(&blocked))),
            folder: Some(blocked),
            no_gpu: true,
            ..Options::default()
        };
        let (report, named, want_png) = copy_file_shot(&directory, &options, Ok(()));
        let named = named.expect("Copy as file published nothing after a failed folder copy");
        assert_eq!(named.parent().unwrap(), outgoing(&directory));
        assert_eq!(std::fs::read(&named).unwrap(), want_png);
        assert_eq!(report.outcome, Outcome::Copied);
        assert_eq!(report.notice, "Copied as file. Folder save failed");
        // A folder copy that fails is a warning beside the notice (and in the log), as every
        // other folder-copy problem is; the take itself did not fail.
        assert!(report.failure.is_none(), "{:?}", report.failure);

        // Both fail: the notice names both, and the copy as file is the failure.
        let directory = crate::annotation::TestDirectory::new("copy-file-both-fail");
        let blocked = directory.path().join("exports");
        std::fs::write(&blocked, b"a file where the folder should be").unwrap();
        let options = Options {
            folder_copy: Some(Ok(copy_to(&blocked))),
            folder: Some(blocked),
            no_gpu: true,
            ..Options::default()
        };
        let (report, named, _) = copy_file_shot(
            &directory,
            &options,
            Err(ClipboardError::Busy("another program".into())),
        );
        assert!(named.is_some());
        assert_eq!(report.outcome, Outcome::Saved);
        assert_eq!(report.notice, "Copy as file and folder save failed");
        let failure = report.failure.unwrap();
        assert!(failure.contains("Copy as file failed"), "{failure}");
    }

    #[test]
    fn a_drag_is_waited_for_until_its_worker_ends_with_no_time_limit() {
        let (release, held) = mpsc::channel::<()>();
        let worker = thread::spawn(move || {
            let _ = held.recv();
            7
        });
        // The pump stands in for the interface thread's message loop. It is called for as
        // long as the shell's drag loop runs, and nothing but the worker's end stops it.
        let mut pumped = 0;
        let waited = wait_for_drag(&worker, || -> Result<(), String> {
            pumped += 1;
            if pumped == 40 {
                release.send(()).unwrap();
            }
            thread::sleep(Duration::from_millis(1));
            Ok(())
        });
        assert!(waited.is_ok() && pumped >= 40 && worker.is_finished());
        assert_eq!(worker.join().unwrap(), 7);
        // A message loop that fails does not cut the drag short either.
        let (release, held) = mpsc::channel::<()>();
        let worker = thread::spawn(move || {
            let _ = held.recv();
        });
        let mut pumped = 0;
        let waited = wait_for_drag(&worker, || {
            pumped += 1;
            if pumped == 3 {
                release.send(()).unwrap();
            }
            Err("the message loop ended")
        });
        assert_eq!(waited, Err("the message loop ended"));
        assert!(worker.is_finished() && pumped >= 3);
    }

    #[test]
    fn the_child_refuses_bad_modes_and_delays_and_reads_the_others() {
        let args = |mode: &str| vec![OsString::from("--mode"), OsString::from(mode)];
        for (refused, why) in [
            ("delay:0", "from 1 to 600 seconds"),
            ("preset:", "needs a name"),
        ] {
            assert!(
                parse(args(refused)).err().is_some_and(|e| e.contains(why)),
                "{refused}"
            );
        }
        assert_eq!(parse(args("select")).unwrap().mode, Some(Mode::Select));
        assert_eq!(
            parse(args("delay:5")).unwrap().mode,
            Some(Mode::SelectAfterDelay(5))
        );
        assert_eq!(
            parse(args("preset:Blog post")).unwrap().mode,
            Some(Mode::Preset("Blog post".into()))
        );
    }

    #[test]
    fn open_editor_confirms_with_enter_and_reserves_clipboard_for_explicit_copy() {
        use mdcap_capture::Key;
        assert_eq!(
            confirm_action(true, Event::Key(Key::Enter), Action::Copy),
            Action::Edit
        );
        assert_eq!(
            confirm_action(true, Event::Key(Key::Copy), Action::Copy),
            Action::Copy
        );
        assert_eq!(
            confirm_action(false, Event::Key(Key::Enter), Action::Copy),
            Action::Copy
        );
    }

    #[test]
    fn gdi_edit_without_delivery_skips_the_png_pipeline() {
        assert!(!needs_delivery_pixels(false, false, false));
        assert!(needs_delivery_pixels(true, false, false));
        assert!(needs_delivery_pixels(false, true, false));
        assert!(needs_delivery_pixels(false, false, true));
    }

    fn dummy_held_lease() -> HeldLease {
        let (read, _) = mpsc::channel();
        HeldLease {
            bounds: Vec::new(),
            acquired: 0,
            read,
            failures: Vec::new(),
            source: String::new(),
            copies: Vec::new(),
        }
    }

    #[test]
    fn held_read_requests_only_currently_selected_displays() {
        let left = Rect::new(0, 0, 2, 1);
        let right = Rect::new(2, 0, 2, 1);
        let (read, requests) = mpsc::channel();
        let lease = HeldLease {
            bounds: vec![left, right],
            acquired: 10,
            read,
            failures: Vec::new(),
            source: String::new(),
            copies: Vec::new(),
        };
        let mut job = HeldJob::Idle(lease, 4);
        job.select(vec![left]);
        let (first, cancel, _reply) = requests.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(first, vec![left]);
        job.select(vec![right]);
        assert!(cancel.load(Ordering::Acquire));
        let (second, _, reply) = requests.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(second, vec![right]);
        reply
            .send((Instant::now(), Ok(vec![frame(right, true)])))
            .unwrap();
        assert!(job.poll());
        assert!(
            matches!(job.picture(), Some(Ok(Some((frames, 4)))) if frames.len() == 1 && frames[0].bounds == right)
        );
    }

    #[test]
    fn only_selected_hdr_output_failures_block_held_readback() {
        let left = Rect::new(0, 0, 2, 1);
        let right = Rect::new(2, 0, 2, 1);
        let (read, requests) = mpsc::channel();
        let lease = HeldLease {
            bounds: vec![left, right],
            acquired: 10,
            read,
            failures: vec![(right, true, KeyFrameError::NoFrame)],
            source: String::new(),
            copies: Vec::new(),
        };
        let mut job = HeldJob::Idle(lease, 4);
        job.select(vec![left]);
        let (selected, _, reply) = requests.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(selected, vec![left]);
        reply
            .send((Instant::now(), Ok(vec![frame(left, true)])))
            .unwrap();
        assert!(job.poll());
        job.select(vec![right]);
        assert!(matches!(job.picture(), Some(Err(miss)) if miss.kind == "no-frame"));
        assert!(matches!(
            requests.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }

    /// A startup copy of `display` whose standby-start GDI picture was `gdi` over `bounds`.
    fn copy_of(display: Rect, name: &str, bounds: Rect, gdi: &[u32]) -> CopyCheck {
        CopyCheck {
            copy: mdcap_capture::Unproven {
                display,
                name: name.into(),
                tiles: mdcap_capture::tile_hashes(display, bounds, gdi),
            },
            verdict: None,
        }
    }

    #[test]
    fn a_late_present_on_an_unselected_hdr_output_does_not_discard_the_selected_copy() {
        // warm.rs: the selected output had nothing new since its startup copy; the other HDR
        // output presented after the key, so it alone has no key-time image.
        let selected = Rect::new(0, 0, 2, 1);
        let other = Rect::new(2, 0, 2, 1);
        let desktop = Rect::new(0, 0, 4, 1);
        let gdi = [1, 2, 3, 4];
        let (read, requests) = mpsc::channel();
        let mut lease = HeldLease {
            bounds: vec![selected, other],
            acquired: 10,
            read,
            failures: vec![(other, true, KeyFrameError::NoFrame)],
            source: "held_source=DISPLAY1:copy;DISPLAY2:after-key".into(),
            copies: vec![copy_of(selected, "DISPLAY1", desktop, &gdi)],
        };
        lease.verify_copies(&gdi, desktop);
        let mut job = HeldJob::Idle(lease, 4);
        job.select(vec![selected]);
        let (displays, _, reply) = requests.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(displays, vec![selected]);
        reply
            .send((Instant::now(), Ok(vec![frame(selected, true)])))
            .unwrap();
        assert!(job.poll());
        let held = job.picture().unwrap();
        let (_, _, _, kind) =
            choose_key_picture(held, selected, &[selected, other], &[selected], || {
                panic!("an unselected output must not force the fallback")
            });
        assert_eq!(kind, "used");
        job.select(vec![selected, other]);
        assert!(matches!(job.picture(), Some(Err(miss)) if miss.kind == "no-frame"));
    }

    /// Decides one held HDR output's key picture. Returns the held kind, the description,
    /// whether the rebuild ran and whether the held frame was read at all.
    fn decide_copy(
        copies: Vec<CopyCheck>,
        key_gdi: Option<&[u32]>,
    ) -> (&'static str, String, bool, bool) {
        let display = Rect::new(0, 0, 2, 1);
        let (read, requests) = mpsc::channel();
        let mut lease = HeldLease {
            bounds: vec![display],
            acquired: 10,
            read,
            failures: Vec::new(),
            source: "held_source=DISPLAY1:copy".into(),
            copies,
        };
        if let Some(gdi) = key_gdi {
            lease.verify_copies(gdi, display);
        }
        let mut job = HeldJob::Idle(lease, 4);
        job.select(vec![display]);
        let read = match requests.try_recv() {
            Ok((_, _, reply)) => {
                reply
                    .send((Instant::now(), Ok(vec![frame(display, true)])))
                    .unwrap();
                assert!(job.poll());
                true
            }
            Err(_) => false,
        };
        let mut rebuilt = false;
        let (_, info, _, kind) = choose_key_picture(
            job.picture().unwrap(),
            display,
            &[display],
            &[display],
            || {
                rebuilt = true;
                (None, "rebuild result".into(), None)
            },
        );
        (kind, info, rebuilt, read)
    }

    #[test]
    fn the_writer_decides_every_startup_copy_when_it_takes_the_held_frame() {
        let display = Rect::new(0, 0, 2, 1);
        let standby = [10, 20];
        let lease = || HeldLease {
            bounds: vec![display],
            acquired: 10,
            read: mpsc::channel().0,
            failures: Vec::new(),
            source: String::new(),
            copies: vec![copy_of(display, "DISPLAY1", display, &standby)],
        };
        let taken = |gdi: &[u32]| take_held(Ok(Some(lease())), &[display], gdi, display);
        let Ok(Some(same)) = taken(&standby) else {
            panic!("held frame lost")
        };
        assert!(same.copy_miss(&[display]).is_none());
        let Ok(Some(changed)) = taken(&[10, 21]) else {
            panic!("held frame lost")
        };
        assert!(
            changed
                .copy_miss(&[display])
                .is_some_and(|miss| miss.detail.contains("changed since"))
        );
        // A held frame over other displays than the GDI original is not used at all.
        let other = take_held(
            Ok(Some(lease())),
            &[Rect::new(0, 0, 3, 1)],
            &[0; 3],
            Rect::new(0, 0, 3, 1),
        );
        assert!(matches!(other, Err(miss) if miss.kind == "lost"));
    }

    #[test]
    fn a_startup_copy_is_used_only_when_the_gdi_original_matches_it_exactly() {
        let display = Rect::new(0, 0, 2, 1);
        let standby = [10, 20];
        let copy = || vec![copy_of(display, "DISPLAY1", display, &standby)];
        // The same GDI picture at the key (the unused top byte may differ): used, no rebuild.
        for key in [[10, 20], [0xff00_000a, 20]] {
            let result = decide_copy(copy(), Some(&key));
            assert_eq!(
                (result.0, result.2, result.3),
                ("used", false, true),
                "{key:x?}"
            );
        }
        // One level changed: the copy is not the key's screen. It is decided before any GPU
        // read, so the rebuild starts at once.
        let (kind, info, rebuilt, read) = decide_copy(copy(), Some(&[10, 21]));
        assert_eq!((kind, rebuilt, read), ("copy-mismatch", true, false));
        assert!(
            info.contains("DISPLAY1 changed since the standby start in 1 of 1 tiles"),
            "{info}"
        );
        // Fail closed: a copy never checked, or without a tile record, is not used.
        let (kind, info, rebuilt, read) = decide_copy(copy(), None);
        assert_eq!((kind, rebuilt, read), ("copy-mismatch", true, false));
        assert!(info.contains("was not checked"), "{info}");
        let mut unrecorded = copy();
        unrecorded[0].copy.tiles = None;
        let (kind, _, rebuilt, read) = decide_copy(unrecorded, Some(&standby));
        assert_eq!((kind, rebuilt, read), ("copy-mismatch", true, false));
        // A frame acquired at the key is not a copy and is not held to the GDI picture.
        let result = decide_copy(Vec::new(), Some(&[90, 90]));
        assert_eq!((result.0, result.2), ("used", false));
    }

    #[test]
    fn held_mixed_selection_uses_key_gdi_for_sdr_outputs() {
        let hdr = Rect::new(0, 0, 2, 1);
        let sdr = Rect::new(2, 0, 2, 1);
        let bounds = Rect::new(0, 0, 4, 1);
        let mut sdr_frame = frame(sdr, false);
        sdr_frame.bgra.clear();
        let mut held = Ok(Some((vec![frame(hdr, true), sdr_frame], 4)));
        fill_held_sdr(
            &mut held,
            &[0, 0, 0x00112233, 0x00445566],
            bounds,
            &[hdr, sdr],
        )
        .unwrap();
        let frames = &held.as_ref().unwrap().as_ref().unwrap().0;
        assert_eq!(
            frames[1].bgra,
            [0x33, 0x22, 0x11, 255, 0x66, 0x55, 0x44, 255]
        );
        let (_, _, _, kind) = choose_key_picture(&held, bounds, &[hdr, sdr], &[bounds], || {
            panic!("GDI SDR fallback must be composited")
        });
        assert_eq!(kind, "used");
    }

    #[test]
    fn late_acquisition_notifies_the_waiting_worker() {
        let (late_send, late_receive) = mpsc::channel();
        let mut miss = HeldMiss::new("timeout", "pending");
        miss.late = Some(Arc::new(Mutex::new(Some(late_receive))));
        let (send, receive) = mpsc::channel();
        let send = Arc::new(send);
        miss.notify_late(Arc::downgrade(&send));
        assert!(!miss.fallback_ready());
        late_send
            .send((Instant::now(), Err(KeyFrameError::NoFrame)))
            .unwrap();
        assert!(matches!(
            receive.recv_timeout(Duration::from_secs(1)),
            Ok(Request::GpuReady)
        ));
        assert!(miss.fallback_ready());
    }

    #[test]
    fn lost_reason_is_retained_for_diagnostics() {
        let miss = HeldMiss::key_frame(&KeyFrameError::LostDetail(
            "DXGI factory is no longer current",
        ));
        assert_eq!(miss.kind, "lost");
        assert!(miss.to_string().contains("factory"));
    }

    #[test]
    fn recording_output_is_nonblocking_and_preserves_message_order() {
        let (release, blocked) = mpsc::channel();
        let (entered, started) = mpsc::channel();
        let observed = Arc::new(Mutex::new(Vec::new()));
        let collected = observed.clone();
        let (sender, done) = recording_output(move |message| {
            if matches!(message, FromChild::Visible { .. }) {
                let _ = entered.send(());
                blocked.recv().unwrap();
            }
            collected.lock().unwrap().push(message);
            Ok(())
        });
        let visible = FromChild::Visible {
            pixels_ms: 1,
            visible_ms: 2,
        };
        let diagnostic = FromChild::Diagnostic {
            detail: "test".into(),
        };
        sender.send(visible.clone()).unwrap();
        let started = started.recv_timeout(Duration::from_millis(300)).is_ok();
        sender.send(diagnostic.clone()).unwrap();
        release.send(()).unwrap();
        drop(sender);
        done.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        assert!(started, "output writer was not started promptly");
        assert_eq!(*observed.lock().unwrap(), vec![visible, diagnostic]);
    }

    #[test]
    fn cancel_lines_from_the_resident_are_reported_until_input_ends() {
        let cancel = mdcap_proto::ToChild::Cancel.encode();
        let shot = mdcap_proto::ToChild::Shot {
            mode: Mode::Record,
            after: After::AsSetting,
            hotkey_qpc: 1,
        }
        .encode();
        let (asked, requests) = mpsc::channel();
        cancel_requests(io::Cursor::new(format!("{cancel}{shot}{cancel}")), &asked);
        assert_eq!(requests.try_iter().count(), 2);
        // Quit, a line of another build, or nonsense ends the reading without a cancel.
        for other in [
            mdcap_proto::ToChild::Quit.encode(),
            String::from("v1\tcancel\n"),
            String::from("cancel\n"),
        ] {
            cancel_requests(io::Cursor::new(format!("{other}{cancel}")), &asked);
            assert_eq!(requests.try_iter().count(), 0, "{other:?}");
        }
    }

    #[test]
    fn a_published_line_is_confirmed_only_once_written_and_a_blocked_reader_times_it_out() {
        let (release, blocked) = mpsc::channel::<()>();
        let (sender, done) = recording_output(move |message| {
            if matches!(message, FromChild::Visible { .. }) {
                // A reader that holds the pipe open without draining it.
                let _ = blocked.recv();
            }
            Ok(())
        });
        let line = FromChild::Diagnostic {
            detail: "accepting".into(),
        };
        // An unblocked writer confirms at once.
        sender
            .publish(
                line.clone(),
                std::time::Instant::now() + Duration::from_secs(2),
            )
            .unwrap();
        // Behind a blocked write the confirmation never comes: the caller gets its deadline
        // back and has not been held past it.
        sender
            .send(FromChild::Visible {
                pixels_ms: 1,
                visible_ms: 2,
            })
            .unwrap();
        let started = std::time::Instant::now();
        let error = sender
            .publish(line, started + Duration::from_millis(80))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(1));
        release.send(()).unwrap();
        drop(sender);
        done.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
    }

    #[test]
    fn live_worker_shutdown_is_bounded_and_joins_after_the_worker_releases() {
        let (release, wait) = mpsc::channel();
        let (entered, running) = mpsc::channel();
        let mut workers = vec![thread::spawn(move || {
            entered.send(()).unwrap();
            wait.recv().unwrap();
        })];
        running.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!join_live_workers(
            &mut workers,
            Instant::now() + Duration::from_millis(5)
        ));
        assert_eq!(workers.len(), 1);
        release.send(()).unwrap();
        assert!(join_live_workers(
            &mut workers,
            Instant::now() + Duration::from_secs(5)
        ));
        assert!(workers.is_empty());
    }

    #[test]
    fn precreated_overlay_is_opt_in_and_requires_isolated_standby() {
        let args = |flags: &[&str]| flags.iter().map(OsString::from).collect();
        assert!(!parse(args(&["--standby"])).unwrap().precreate_overlay);
        assert!(parse(args(&["--precreate-overlay", "--standby"])).is_err());
        assert!(
            parse(args(&[
                "--precreate-overlay",
                "--standby",
                "--no-clipboard",
                "--library",
                "test-library",
                "--folder",
                "test-export"
            ]))
            .unwrap()
            .precreate_overlay
        );
    }

    #[test]
    fn failed_live_sample_returns_a_refusal_reason() {
        let (reply, sample) = mpsc::channel();
        reply.send(Err("Injected device loss".into())).unwrap();
        let bounds = Rect::new(0, 0, 1, 1);
        let live = live::picture(
            live::PickedPicture::Live(sample),
            bounds,
            &[bounds],
            Instant::now(),
            None,
            None,
        );
        assert!(matches!(live, Err(error) if error.contains("Injected device loss")));
    }

    #[test]
    fn post_delivery_cleanup_waits_for_gpu_and_does_not_join_the_walk() {
        let idle = Arc::new(AtomicBool::new(false));
        let worker_idle = Arc::clone(&idle);
        let (checking_tx, checking_rx) = mpsc::channel();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let wait = Duration::from_secs(10);
        let done = start_recovery(
            Instant::now() + wait,
            move || {
                let ready = worker_idle.load(Ordering::Acquire);
                if !ready {
                    let _ = checking_tx.send(());
                }
                ready
            },
            move |_| {
                entered_tx.send(()).unwrap();
                release_rx.recv_timeout(wait).unwrap();
            },
        )
        .unwrap();
        checking_rx.recv_timeout(wait).unwrap();
        assert_eq!(entered_rx.try_recv(), Err(mpsc::TryRecvError::Empty));
        idle.store(true, Ordering::Release);
        entered_rx.recv_timeout(wait).unwrap();
        assert_eq!(
            done.recv_timeout(Duration::ZERO),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        release_tx.send(()).unwrap();
        done.recv_timeout(wait).unwrap();
    }

    #[test]
    fn cleanup_worker_started_past_the_deadline_defers_without_walking() {
        let (ran_tx, ran_rx) = mpsc::channel();
        let done =
            start_recovery(Instant::now(), || true, move |_| ran_tx.send(()).unwrap()).unwrap();
        assert_eq!(
            done.recv_timeout(Duration::from_secs(10)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        assert_eq!(ran_rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn early_capture_errors_and_panics_recover_only_after_the_original_is_durable() {
        for reason in [
            "Clipboard busy",
            "Folder save failed",
            "No window under the pointer",
            "Overlay open failed",
            "The library worker stopped",
            "Visibility pipe closed",
        ] {
            let stored_id = Mutex::new(None);
            let (ran, recovered) = mpsc::channel();
            let result: Result<(), &str> = {
                let _guard = RecoverOnExit {
                    stored_id: &stored_id,
                    recover: Some(|| ran.send(()).unwrap()),
                };
                thread::scope(|scope| {
                    scope.spawn(|| {
                        *stored_id.lock().unwrap() = Some("stored".into());
                    });
                    Err(reason)?;
                    Ok(())
                })
            };
            assert_eq!(result, Err(reason));
            recovered.try_recv().unwrap();
            assert!(recovered.try_recv().is_err());
        }
        let stored_id = Mutex::new(None);
        drop(RecoverOnExit {
            stored_id: &stored_id,
            recover: Some(|| panic!("No durable original")),
        });
        *stored_id.lock().unwrap() = Some("stored".into());
        let (ran, recovered) = mpsc::channel();
        let interrupted = std::panic::catch_unwind(|| {
            let _guard = RecoverOnExit {
                stored_id: &stored_id,
                recover: Some(|| ran.send(()).unwrap()),
            };
            panic!("capture interrupted");
        });
        assert!(interrupted.is_err());
        recovered.try_recv().unwrap();
    }

    #[test]
    fn repaint_failure_is_a_diagnostic_even_when_no_window_can_repaint() {
        assert_eq!(
            repaint_log(Err("native upload failed".into()), 125),
            "repaint skipped: native upload failed"
        );
        assert_eq!(repaint_log(Ok(()), 125), "repaint_ms=125");
    }

    #[test]
    fn gpu_candidates_follow_the_selection_across_negative_origins() {
        let monitors = [Rect::new(-100, 40, 100, 100), Rect::new(0, 0, 200, 300)];
        assert_eq!(
            covered_displays(&monitors, &[Rect::new(-40, 0, 100, 30)]),
            vec![monitors[1]]
        );
        assert_eq!(
            covered_displays(&monitors, &[Rect::new(-40, 70, 100, 30)]),
            monitors
        );
        assert_eq!(
            hdr::Interest::new(&monitors, None, Pt::new(monitors[0].x, monitors[0].y)),
            hdr::Interest::Pointer(Some(monitors[0]))
        );
        assert_eq!(
            hdr::Interest::new(&monitors, None, Pt::new(10_000, 10_000)),
            hdr::Interest::Pointer(None)
        );
    }

    #[test]
    fn only_the_users_own_cancel_marks_a_capture_as_cancelled() {
        use mdcap_capture::{Key, Modifiers};
        use mdcap_model::geom::Pt;
        let at = Pt::new(1, 1);
        let mark = |pick: &Pick| user_cancel_mark(pick.action, pick.user_cancel, None);
        let cancel = |by_user: bool| Pick {
            user_cancel: by_user,
            ..lost_pick()
        };
        // The inputs with which a user closes the overlay.
        for event in [
            Event::Key(Key::Escape),
            Event::Key(Key::Close),
            Event::Right,
            Event::Up(at, Modifiers::default()),
        ] {
            assert!(user_cancel(Action::Cancel, event), "{event:?}");
            let pick = cancel(user_cancel(Action::Cancel, event));
            assert_eq!(mark(&pick), Some(mdcap_library::USER_CANCEL));
        }
        // What is not the user: the overlay closing under them, a wake, a timer.
        for event in [Event::Close, Event::Wake] {
            assert!(!user_cancel(Action::Cancel, event), "{event:?}");
        }
        // The same inputs when they did something else than cancel.
        for action in [
            Action::Copy,
            Action::Discard,
            Action::DisplaysChanged,
            Action::NoWindow,
        ] {
            assert!(!user_cancel(action, Event::Key(Key::Escape)), "{action:?}");
        }
        // A script speaks for the user in a test build only, and real input always does.
        assert!(!speaks_for_the_user(true, false));
        assert!(speaks_for_the_user(true, true));
        assert!(speaks_for_the_user(false, false));
        // The pick made up when the overlay or its input channel is lost ends the capture
        // like a cancel and carries no mark; nor do the quiet and missed picks.
        assert_eq!(lost_pick().action, Action::Cancel);
        assert_eq!(mark(&lost_pick()), None);
        assert_eq!(mark(&quiet_pick(None)), None);
        assert_eq!(mark(&quiet_pick(Some(Rect::new(0, 0, 1, 1)))), None);
        // A cancel that still left a selection to deliver is a use, not a cancel.
        let left = Some(Rect::new(0, 0, 1, 1));
        assert_eq!(user_cancel_mark(Action::Cancel, true, left), None);
    }

    #[test]
    fn closing_keeps_what_was_drawn_and_not_the_pointer_alone() {
        use mdcap_library::annotations::{Document, Geometry, Object, pointer};
        let picture = mdshared_text::image::Image::new(2, 2, vec![255; 16]).unwrap();
        let pointer = pointer::object(&picture, Pt::new(3, 4)).unwrap();
        let line = Object {
            colour: [1, 2, 3],
            shape: Geometry::Line {
                from: [0., 0.],
                to: [9., 9.],
                width: 2.,
            },
        };
        let with = |objects: &[&Object]| Document {
            crop: None,
            objects: objects.iter().map(|&object| object.clone()).collect(),
        };
        for (objects, closed) in [
            (with(&[]), Action::Cancel),
            (with(&[&pointer]), Action::Cancel),
            (with(&[&line]), Action::Keep),
            (with(&[&pointer, &line]), Action::Keep),
        ] {
            assert_eq!(closing(Action::Cancel, &objects), closed);
            for action in [Action::Copy, Action::Discard] {
                assert_eq!(closing(action, &objects), action);
            }
        }
    }

    #[test]
    fn auto_copy_uses_quiet_selection_but_not_the_default_toolbar() {
        for (after, immediate) in [
            (After::AutoCopy, true),
            (After::Quiet, true),
            (After::Annotate, false),
            (After::OpenEditor, false),
        ] {
            let options = Options {
                after: Some(after),
                ..Options::default()
            };
            assert_eq!(options.immediate(), immediate);
        }
    }

    #[test]
    fn auto_copy_stays_silent_on_success_and_reports_errors_or_manual_copy() {
        let directory = crate::annotation::TestDirectory::new("auto-copy-notices");
        let run_case = |name: &str,
                        action: Action,
                        folder_copy: Option<Result<crate::folder_copy::Plan, String>>,
                        clipboard: Result<(), ClipboardError>| {
            let root = directory.path().join(name);
            let bounds = Rect::new(0, 0, 40, 30);
            let rect = Rect::new(4, 3, 30, 20);
            let pixels = vec![0x0041_6a8c; bounds.w as usize * bounds.h as usize];
            let fields = mdcap_model::names::Fields {
                year: 2026,
                month: 12,
                day: 25,
                ..Default::default()
            };
            let stored = mdcap_library::store(
                &root,
                &mdcap_library::Shot {
                    time_ms: 10,
                    fields: fields.clone(),
                    bounds,
                    pointer: None,
                    displays: "",
                    coverage: &[bounds],
                    cursor: None,
                },
                &pixels,
            )
            .unwrap();
            let frozen = Frozen {
                pixels: ShotPixels::Fixture(pixels.into()),
                source: Default::default(),
                bounds,
                coverage: vec![bounds],
                region_displays: vec![],
                pointer: None,
                displays: String::new(),
                cursor: None,
                windows: vec![],
            };
            let now = Instant::now();
            let clock = Clock::new().unwrap();
            let (send, requests) = mpsc::channel();
            let (preview, _) = mpsc::channel();
            let (delivery, deliveries) = mpsc::channel();
            send.send(Request::Pick(
                Pick {
                    action,
                    user_cancel: false,
                    rect: Some(rect),
                    rounded: None,
                    outline: None,
                    window: None,
                    repeat: None,
                    picture: live::PickedPicture::Key,
                    objects: Default::default(),
                    snapshot: None,
                },
                now,
            ))
            .unwrap();
            let worker = Worker {
                requests,
                notify_requests: std::sync::Weak::new(),
                preview,
                delivery,
                wake: Wake::current(),
                cancelled: Default::default(),
                run_gpu: false,
                initial_interest: hdr::Interest::Selection(vec![bounds]),
                preview_cancel: Default::default(),
                confirm_state: Default::default(),
                gpu_flights: Default::default(),
                clock,
                key: clock.now(),
            };
            let commit = Commit {
                stored,
                fields,
                durable_at: now,
                durable_ms: 0,
                coverage: vec![bounds],
                warnings: vec![],
            };
            let options = Options {
                after: Some(After::AutoCopy),
                folder_copy,
                no_gpu: true,
                ..Options::default()
            };
            let cell = std::cell::RefCell::new(Some(clipboard));
            let report = write_shot(
                &root,
                &options,
                &frozen,
                worker,
                &commit,
                HeldStart::Decided(Ok(None)),
                |_| cell.borrow_mut().take().unwrap(),
            )
            .unwrap();
            (report, deliveries.try_recv().ok())
        };

        // 1. Quiet AutoCopy succeeds silently with no card or "Saved" toast.
        let (ok_report, ok_live) = run_case("quiet-ok", Action::Quiet, None, Ok(()));
        assert_eq!(ok_report.outcome, Outcome::Copied);
        assert_eq!(ok_report.notice, "");
        assert!(ok_report.failure.is_none());
        assert!(ok_report.thumbnail.is_none());
        assert!(ok_live.is_none());

        // 2. FolderCopyMode::All still writes the folder copy while staying silent.
        let exports = directory.path().join("exports");
        let (all_report, all_live) = run_case(
            "quiet-folder-all",
            Action::Quiet,
            Some(Ok(copy_to(&exports))),
            Ok(()),
        );
        assert_eq!(all_report.outcome, Outcome::CopiedAndSaved);
        assert_eq!(all_report.notice, "");
        assert_eq!(std::fs::read_dir(&exports).unwrap().count(), 1);
        assert!(all_live.is_none());

        // 3. Clipboard failure still reports the problem.
        let (busy_report, _) = run_case(
            "quiet-busy",
            Action::Quiet,
            None,
            Err(ClipboardError::Busy("locked".into())),
        );
        assert_eq!(busy_report.notice, "Clipboard busy");
        assert!(busy_report.failure.is_some());

        // 4. Fallback interactive toolbar Copy still reports "Copied W × H".
        let (manual_report, manual_live) = run_case("toolbar-copy", Action::Copy, None, Ok(()));
        assert_eq!(manual_report.outcome, Outcome::Copied);
        assert_eq!(manual_report.notice, "Copied 30 × 20");
        assert!(manual_live.is_some());
    }

    #[test]
    fn a_quiet_capture_ends_with_the_enter_that_places_its_preset() {
        use mdcap_capture::Key;
        let up = Event::Up(Pt::new(1, 1), Default::default());
        for event in [up, Event::Key(Key::Window), Event::Key(Key::Full)] {
            assert!(finishes_quiet(event, false), "{event:?}");
        }
        assert!(finishes_quiet(Event::Key(Key::Enter), true));
        assert!(!finishes_quiet(Event::Key(Key::Enter), false));
        for event in [Event::Key(Key::Escape), Event::Right, Event::Wake] {
            assert!(!finishes_quiet(event, true), "{event:?}");
        }
    }

    #[test]
    fn a_quiet_window_miss_uses_the_explicit_failure_action() {
        let missed = quiet_pick(None);
        assert_eq!(missed.action, Action::NoWindow);
        assert!(missed.rect.is_none());
        let picked = quiet_pick(Some(Rect::new(-4, 1, 10, 2)));
        assert_eq!(picked.action, Action::Quiet);
        assert!(picked.rect.is_some());
    }

    #[test]
    fn failure_preserves_the_existing_wire_format_and_appends_the_stored_id() {
        let reason = "Could not save\tto folder\nAccess denied".to_owned();
        let failure = FromChild::Failed {
            reason: reason.clone(),
        };
        let plain = failed_line(reason.clone(), None);
        let saved = failed_line(reason, Some("an-id"));
        assert_eq!(plain, failure.encode());
        assert_eq!(FromChild::decode(&saved).unwrap(), failure);
        assert_eq!(saved.trim_end().split('\t').next_back(), Some("an-id"));
    }

    #[test]
    fn production_recording_uses_the_per_user_library() {
        let options = parse(vec!["--standby".into()]).unwrap();
        assert_eq!(
            record_library(&options).unwrap(),
            mdcap_library::default_root().unwrap()
        );
    }

    #[test]
    fn standby_test_environment_cannot_change_the_recording_identity() {
        let flags = "--no-clipboard --library test --folder exports --recorder-instance named";
        let options = with_test_args(vec!["--standby".into()], flags).unwrap();
        assert_eq!(options.library.as_deref(), Some(Path::new("test")));
        assert!(record_library(&options).is_err());

        let cli = "--standby --no-clipboard --library resident --folder resident-exports --recorder-instance resident";
        let options = with_test_args(test_args(cli).unwrap(), flags).unwrap();
        assert_eq!(record_library(&options).unwrap(), Path::new("resident"));
        assert_eq!(options.recorder_instance.as_deref(), Some("resident"));
    }

    #[test]
    fn isolated_recording_requires_a_library_and_recorder_instance() {
        let mut options = Options {
            no_clipboard: true,
            ..Options::default()
        };
        assert!(record_library(&options).is_err());
        options.library = Some(PathBuf::from("test library"));
        assert!(record_library(&options).is_err());
        options.recorder_instance = Some("isolated".into());
        assert_eq!(
            record_library(&options).unwrap(),
            PathBuf::from("test library")
        );
        options.library = None;
        assert!(record_library(&options).is_err());
    }

    #[test]
    fn environment_arguments_preserve_spaced_paths_and_require_complete_quotes() {
        let args = test_args(
            " --no-clipboard --library \"test run\\library\" --folder \"test run\\out\" ",
        )
        .unwrap();
        let options = parse(args).ok().unwrap();
        assert_eq!(options.library, Some(PathBuf::from("test run\\library")));
        assert_eq!(options.folder, Some(PathBuf::from("test run\\out")));
        assert!(test_args("--library \"unclosed").is_err());
    }

    #[test]
    fn explicit_arguments_are_parsed_without_opening_any_files() {
        let args = [
            "--headless",
            "--library",
            "some path",
            "--folder",
            "exports",
            "--no-clipboard",
        ]
        .map(OsString::from);
        let options = parse(args.into()).ok().unwrap();
        assert!(options.headless && options.no_clipboard);
        assert_eq!(options.library, Some(PathBuf::from("some path")));
        assert!(parse(vec!["--after".into()]).is_err());
        assert!(parse(vec!["--script".into(), "x".into()]).is_err());
    }

    #[test]
    fn named_standby_requires_isolated_paths_and_no_clipboard() {
        let args = [
            "--standby",
            "--recorder-instance",
            "batch-idle",
            "--library",
            "batch library",
            "--folder",
            "batch exports",
            "--no-clipboard",
        ];
        let parsed = parse(args.map(OsString::from).into()).unwrap();
        assert_eq!(parsed.recorder_instance.as_deref(), Some("batch-idle"));
        assert!(parse(args[..7].iter().map(OsString::from).collect()).is_err());
        assert!(
            parse(vec![
                "--standby".into(),
                "--recorder-instance".into(),
                "batch-idle".into()
            ])
            .is_err()
        );
    }

    #[test]
    fn standby_holds_the_gpu_by_default_with_no_precreated_overlay() {
        let standby = parse(vec!["--standby".into()]).unwrap();
        assert!(standby.hold_gpu());
        assert!(!standby.precreate_overlay);
        for flags in [
            vec![],
            vec!["--standby", "--low-memory"],
            vec!["--standby", "--no-gpu"],
        ] {
            assert!(
                !parse(flags.into_iter().map(OsString::from).collect())
                    .unwrap()
                    .hold_gpu()
            );
        }
    }

    fn frame(bounds: Rect, hdr: bool) -> LiveFrame {
        LiveFrame {
            hdr,
            bounds,
            bgra: vec![1, 2, 3, 0, 4, 5, 6, 0],
            rgba: if hdr { vec![0x3c00; 8] } else { Vec::new() },
            white: 1.0,
        }
    }

    #[test]
    fn the_held_frame_supplies_exact_selected_pixels_without_running_the_rebuild() {
        let display = Rect::new(-2, 0, 2, 1);
        let region = Rect::new(-1, 0, 1, 1);
        let held = Ok(Some((vec![frame(display, true)], 4)));
        let (picture, _, elapsed, kind) =
            choose_key_picture(&held, region, &[display], &[region], || {
                panic!("unexpected rebuild")
            });
        assert_eq!(picture.unwrap().image.rgba, [6, 5, 4, 255]);
        assert_eq!(elapsed, Some(4));
        assert_eq!(kind, "used");
    }

    #[test]
    fn an_unavailable_unselected_hdr_output_does_not_discard_the_selected_one() {
        let selected = Rect::new(0, 0, 2, 1);
        let other = Rect::new(2, 0, 2, 1);
        let mut unavailable = frame(other, true);
        unavailable.bgra.clear();
        unavailable.rgba.clear();
        let held = Ok(Some((vec![frame(selected, true), unavailable], 4)));
        let (_, _, _, kind) =
            choose_key_picture(&held, selected, &[selected, other], &[selected], || {
                panic!("unselected output must not force fallback")
            });
        assert_eq!(kind, "used");
        let (_, _, _, kind) =
            choose_key_picture(&held, other, &[selected, other], &[other], || {
                (None, "fallback".into(), None)
            });
        assert_eq!(kind, "no-frame");
    }

    #[test]
    fn an_sdr_selection_keeps_the_gdi_picture_and_writes_no_exact_png() {
        let sdr = Rect::new(0, 0, 2, 1);
        let hdr = Rect::new(2, 0, 2, 1);
        let held = Ok(Some((vec![frame(sdr, false), frame(hdr, true)], 4)));
        let (picture, info, elapsed, kind) =
            choose_key_picture(&held, sdr, &[sdr, hdr], &[sdr], || {
                (None, "GDI copy used".into(), None)
            });
        assert!(picture.is_none());
        assert_eq!(info, "GDI copy used");
        assert_eq!(elapsed, None);
        assert_eq!(kind, "sdr");
        let sdr_child = Err(HeldMiss::new("sdr", "no HDR output"));
        let (_, info, _, kind) = choose_key_picture(&sdr_child, sdr, &[sdr], &[sdr], || {
            (None, "GDI copy used".into(), None)
        });
        assert_eq!((info.as_str(), kind), ("GDI copy used", "sdr"));
        // A selection touching the HDR display uses the held frame.
        let (_, _, _, kind) = choose_key_picture(&held, hdr, &[sdr, hdr], &[hdr], || {
            panic!("unexpected rebuild")
        });
        assert_eq!(kind, "used");
    }

    #[test]
    fn held_preview_leaves_sdr_displays_on_the_gdi_picture() {
        let sdr = Rect::new(0, 0, 2, 1);
        let hdr = Rect::new(2, 0, 2, 1);
        let pictures = held_preview(&[frame(sdr, false), frame(hdr, true)]);
        assert_eq!(pictures.len(), 1);
        assert_eq!(pictures[0].0, hdr);
    }

    #[test]
    fn missing_lost_and_incomplete_held_frames_all_use_the_rebuild_and_count_the_reason() {
        let display = Rect::new(0, 0, 2, 1);
        for (held, expected) in [
            (
                Err(HeldMiss::key_frame(&KeyFrameError::NoFrame)),
                "no-frame",
            ),
            (Err(HeldMiss::key_frame(&KeyFrameError::Lost)), "lost"),
            (Err(HeldMiss::new("starting", "still starting")), "starting"),
            (Ok(Some((Vec::new(), 4))), "crop"),
        ] {
            let (picture, reason, elapsed, kind) =
                choose_key_picture(&held, display, &[display], &[display], || {
                    (None, "rebuild result".into(), Some(230))
                });
            assert!(picture.is_none());
            assert!(reason.starts_with("Held GPU unavailable"));
            assert!(reason.ends_with("rebuild result"));
            assert_eq!(elapsed, Some(230));
            assert_eq!(kind, expected);
        }
    }

    #[test]
    fn timed_out_held_acquire_rebuilds_only_after_the_worker_returns() {
        let display = Rect::new(0, 0, 2, 1);
        let (send, receive) = mpsc::channel();
        let mut miss = HeldMiss::new("timeout", "exceeded 60 ms");
        miss.late = Some(Arc::new(Mutex::new(Some(receive))));
        let held = Err(miss);
        let (_, info, _, kind) = choose_key_picture(&held, display, &[display], &[display], || {
            panic!("duplication may still be held")
        });
        assert_eq!(kind, "timeout");
        assert!(info.contains("GDI copy used"));
        send.send((Instant::now(), Err(KeyFrameError::NoFrame)))
            .unwrap();
        let (_, info, _, kind) = choose_key_picture(&held, display, &[display], &[display], || {
            (None, "rebuild ran".into(), None)
        });
        assert_eq!(kind, "timeout");
        assert!(info.ends_with("rebuild ran"));
    }

    #[test]
    fn an_escape_cancels_a_pending_held_read_without_waiting() {
        let (_keep, frames) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut job = HeldJob::Reading {
            frames,
            cancel: Arc::clone(&cancel),
            acquired_us: 1,
            lease: dummy_held_lease(),
            displays: Vec::new(),
        };
        assert!(!job.poll());
        assert!(job.pending());
        job.cancel();
        assert!(cancel.load(Ordering::Acquire));
        assert_eq!(
            job.picture().unwrap().as_ref().err().unwrap().kind,
            "cancelled"
        );
    }

    #[test]
    fn a_held_read_past_the_confirm_deadline_is_cancelled_and_misses() {
        let (_keep, frames) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut job = HeldJob::Reading {
            frames,
            cancel: Arc::clone(&cancel),
            acquired_us: 1,
            lease: dummy_held_lease(),
            displays: Vec::new(),
        };
        let miss = job
            .finish(Instant::now() + Duration::from_millis(10))
            .as_ref()
            .err()
            .unwrap();
        assert_eq!(miss.kind, "read");
        assert!(miss.detail.contains("confirm deadline"));
        assert!(cancel.load(Ordering::Acquire));
        let (send, frames) = mpsc::channel();
        let mut job = HeldJob::Reading {
            frames,
            cancel,
            acquired_us: 9,
            lease: dummy_held_lease(),
            displays: Vec::new(),
        };
        send.send((Instant::now(), Ok(vec![frame(Rect::new(0, 0, 2, 1), true)])))
            .unwrap();
        assert!(job.poll());
        assert!(matches!(job.picture(), Some(Ok(Some((_, 9))))));
    }

    #[test]
    fn queued_or_polled_read_after_deadline_is_rejected() {
        for poll_first in [false, true] {
            let (send, frames) = mpsc::channel();
            let mut job = HeldJob::Reading {
                frames,
                cancel: Arc::new(AtomicBool::new(false)),
                acquired_us: 0,
                lease: dummy_held_lease(),
                displays: Vec::new(),
            };
            let deadline = Instant::now();
            send.send((deadline + Duration::from_millis(1), Ok(vec![])))
                .unwrap();
            if poll_first {
                assert!(job.poll());
            }
            assert!(job.finish(deadline).is_err());
        }
    }
}
