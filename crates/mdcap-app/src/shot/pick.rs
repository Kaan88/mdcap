//! The recording picker (R18a): the frozen overlay in recording colours, the options bar, the
//! 3-2-1 countdown, and a decision for the recorder. The session logic is pure (events in,
//! outcome out) so it is tested without windows; `run` owns the overlay and the clock.
//!
//! The recorder is reached only through `RecorderLink`; the pipe runs off the interface thread.

use super::{
    ResultBox,
    aim::{Action, Aim, Follow},
    chrome::{Answer, Asked, Chrome, Control, Host, Row, mode_key},
    scene::{self, Count, View},
    script,
};
use mdcap_capture::{
    Capture, Clock, EarlyKeys, Event, HINT_CODEC, HINT_COUNTDOWN, HINT_HDR, HINT_POINTER,
    HINT_RATE, HINT_SOUND, Key, Overlay, Snapshot, Spoken, Wake, display_bounds, next_event,
    window_process_created,
};
use mdcap_draw::{
    Draw,
    chooser::{Choice, Choose},
    modes::Mode as Aiming,
};
use mdcap_model::{
    geom::{Pt, Rect},
    keytable::Mode,
    overlay::RegionDisplay,
    picker::{
        COUNTDOWN_SECONDS, Decision, Picked, Reject, arm_monitor, countdown_digit,
        countdown_wait_ms, decide, hdr_offered, next_codec, next_frame_rate, toggle_sound,
    },
    recording::{Codec, Options, ProcessIdentity, Target},
    select::parse_size,
};
use mdcap_proto::FromChild;
use mdshared_ui::platform::motion_reduced;
use std::{
    path::{Path, PathBuf},
    sync::mpsc,
};

/// What the picker tells the recorder, in the order R18b sends it.
pub(super) trait RecorderLink {
    /// Queue the visibility notification before starting recorder I/O.
    fn visible(&mut self, _message: FromChild) {}
    /// The overlay is visible; prepare on this monitor.
    fn arm(&mut self, monitor: u64);
    /// The pick changed to this target.
    fn retarget(&mut self, target: Target);
    /// The user confirmed (after any countdown).
    fn accept(&mut self, decision: &Decision);
    /// The user gave up before accepting.
    fn cancel(&mut self);
    fn no_monitor(&mut self) {}
    fn ui_tick(&mut self) {}
    /// Abort a queued Accept, or return false once it has been handed to the recorder.
    fn abort_pending_accept(&mut self) -> bool {
        true
    }
    /// Completion or loss, delivered asynchronously to the overlay thread.
    fn poll(&mut self) -> Option<LinkEvent> {
        None
    }
}

pub(super) enum LinkEvent {
    Accepted(mdcap_model::ids::CaptureId),
    Cancelled,
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Decision(Decision),
    Cancelled,
}

fn resolve_link(event: LinkEvent, pending: Option<Outcome>) -> Result<Outcome, String> {
    match (event, pending) {
        (LinkEvent::Failed(_), Some(Outcome::Cancelled)) => Ok(Outcome::Cancelled),
        (LinkEvent::Failed(reason), _) => Err(reason),
        (LinkEvent::Accepted(_), Some(outcome @ Outcome::Decision(_))) => Ok(outcome),
        (LinkEvent::Cancelled, _) => Ok(Outcome::Cancelled),
        _ => Err("Unexpected recorder response".into()),
    }
}

fn begin_pending(
    outcome: Outcome,
    hide: impl FnOnce(),
) -> (Option<Outcome>, Option<std::time::Instant>) {
    hide();
    (Some(outcome), Some(std::time::Instant::now()))
}

fn pending_timeout(
    outcome: Outcome,
    elapsed: std::time::Duration,
) -> Option<Result<Outcome, &'static str>> {
    if elapsed < std::time::Duration::from_secs(10) {
        return None;
    }
    Some(if outcome == Outcome::Cancelled {
        Ok(outcome)
    } else {
        Err("The recorder did not respond in time")
    })
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Choosing,
    Counting { began_ms: u64, decision: Decision },
}

/// Reads a window's process creation time, or `None` when the window is gone.
pub(super) type Probe<'a> = &'a dyn Fn(usize, u32) -> Option<u64>;

pub(super) struct Session {
    /// The choices as chosen and saved. What a pick records is [`Session::effective`].
    pub options: Options,
    /// The displays in HDR mode, once the lookup has answered.
    hdr: Option<Vec<Rect>>,
    phase: Phase,
    /// The mode bar, the bar of choices and its menus.
    pub chrome: Chrome,
    sent: Option<Target>,
    dirty: bool,
}

impl Session {
    pub fn new(options: Options) -> Self {
        Self {
            options,
            hdr: None,
            phase: Phase::Choosing,
            chrome: Chrome::default(),
            sent: None,
            dirty: false,
        }
    }

    /// Whether a timer-driven change (not an event) needs a repaint; reading clears it.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// The displays in HDR mode are known. Returns whether the bar changes.
    pub fn set_hdr_displays(&mut self, displays: Vec<Rect>) -> bool {
        let changed = self.hdr.as_ref() != Some(&displays);
        self.hdr = Some(displays);
        changed && !self.counting()
    }

    /// Whether the display the selection lies on is in HDR mode, if that is known.
    fn hdr_display(&self, aim: &Aim<'_>) -> Option<bool> {
        let displays = self.hdr.as_ref()?;
        let display = aim.control_display(aim.selection.rect()?)?;
        Some(displays.contains(&display.rect))
    }

    /// Whether Keep HDR can be chosen for the present pick.
    pub fn hdr_offered(&self, aim: &Aim<'_>) -> bool {
        hdr_offered(
            self.options.codec,
            aim.window.is_some(),
            self.hdr_display(aim),
        )
    }

    /// The choices that apply to the present pick: a saved Keep HDR rests while the pick
    /// cannot keep it, as the bar shows, and stays saved.
    pub fn effective(&self, aim: &Aim<'_>) -> Options {
        Options {
            keep_hdr: self.options.keep_hdr && self.hdr_offered(aim),
            ..self.options
        }
    }

    /// The codec in the bar, and off with Keep HDR where the new one cannot hold it: the two
    /// are never saved as a pair nothing can record.
    fn set_codec(&mut self, codec: Codec) {
        self.options.codec = codec;
        self.options.keep_hdr &= self.options.codec != Codec::H264;
    }

    fn toggle_hdr(&mut self, aim: &mut Aim<'_>) {
        if self.hdr_offered(aim) {
            self.options.keep_hdr = !self.options.keep_hdr;
            return;
        }
        aim.hint = Some(if self.options.codec == Codec::H264 {
            Reject::HdrNeedsCodec.hint()
        } else if aim.window.is_some() {
            Reject::HdrNeedsDisplay.hint()
        } else {
            HDR_OFF
        });
    }

    pub fn counting(&self) -> bool {
        matches!(self.phase, Phase::Counting { .. })
    }

    /// What the bar shows for the present pick.
    pub fn host(&self, aim: &Aim<'_>) -> Host<'static> {
        Host::Record {
            options: self.effective(aim),
            hdr: self.hdr_offered(aim),
        }
    }

    /// The countdown as it shows now.
    pub fn count(&self, now_ms: u64) -> Option<Count> {
        let Phase::Counting { began_ms, .. } = self.phase else {
            return None;
        };
        let total = (COUNTDOWN_SECONDS * 1000) as f32;
        let gone = now_ms.saturating_sub(began_ms) as f32 / total;
        Some(Count {
            digit: self.digit(now_ms)?,
            left: (1. - gone).clamp(0., 1.),
        })
    }

    /// The overlay is visible: arm the recorder on the display under the pointer.
    pub fn start(&mut self, aim: &Aim<'_>, link: &mut dyn RecorderLink) {
        let displays = regions(aim);
        let monitor = arm_monitor(&displays, aim.pointer);
        let monitor = if monitor == 0 {
            displays
                .iter()
                .find(|display| display.id != 0)
                .map_or(0, |display| display.id)
        } else {
            monitor
        };
        if monitor != 0 {
            link.arm(monitor);
        } else {
            link.no_monitor();
        }
    }

    /// The digit on screen, while counting down.
    pub fn digit(&self, now_ms: u64) -> Option<u32> {
        match self.phase {
            Phase::Counting { began_ms, .. } => countdown_digit(now_ms.saturating_sub(began_ms)),
            Phase::Choosing => None,
        }
    }

    /// Milliseconds until the next countdown change.
    pub fn wait_ms(&self, now_ms: u64) -> Option<u32> {
        match self.phase {
            Phase::Counting { began_ms, .. } => Some(
                u32::try_from(countdown_wait_ms(now_ms.saturating_sub(began_ms))).unwrap_or(1000),
            ),
            Phase::Choosing => None,
        }
    }

    fn cancel(&mut self, link: &mut dyn RecorderLink) -> Option<Outcome> {
        link.cancel();
        Some(Outcome::Cancelled)
    }

    fn finish(&mut self, decision: Decision, link: &mut dyn RecorderLink) -> Option<Outcome> {
        link.accept(&decision);
        Some(Outcome::Decision(decision))
    }

    fn pick(aim: &Aim<'_>, probe: Probe<'_>) -> Result<Picked, Reject> {
        if let Some((hwnd, pid)) = aim.window {
            let created_at = probe(hwnd, pid).ok_or(Reject::WindowGone)?;
            return Ok(Picked::Window {
                handle: hwnd as u64,
                process: ProcessIdentity { pid, created_at },
            });
        }
        aim.selection
            .rect()
            .filter(|r| !r.is_empty())
            .map(Picked::Region)
            .ok_or(Reject::TooSmall)
    }

    fn try_accept(
        &mut self,
        aim: &mut Aim<'_>,
        now_ms: u64,
        probe: Probe<'_>,
        link: &mut dyn RecorderLink,
    ) -> Option<Outcome> {
        let decided = Self::pick(aim, probe).and_then(|picked| {
            let mut options = self.effective(aim);
            if let (
                mdcap_model::recording::Sound::RegionApplication,
                Picked::Window { process, .. },
            ) = (options.sound, picked)
            {
                options.sound = mdcap_model::recording::Sound::Application(process);
            }
            decide(picked, &regions(aim), options)
        });
        match decided {
            Err(reject) => {
                aim.hint = Some(reject.hint());
                None
            }
            Ok(decision) if self.options.countdown => {
                self.retarget(aim, probe, link);
                self.phase = Phase::Counting {
                    began_ms: now_ms,
                    decision,
                };
                None
            }
            Ok(decision) => self.finish(decision, link),
        }
    }

    /// Does what a control or a row of its menu says.
    fn asked(
        &mut self,
        asked: Asked,
        aim: &mut Aim<'_>,
        now_ms: u64,
        probe: Probe<'_>,
        link: &mut dyn RecorderLink,
    ) -> Option<Outcome> {
        match asked {
            Asked::Control(Control::Record(choose)) => match choose {
                Choose::Pointer => self.options.cursor = !self.options.cursor,
                Choose::Countdown => self.options.countdown = !self.options.countdown,
                Choose::Hdr => self.toggle_hdr(aim),
                Choose::Record => return self.try_accept(aim, now_ms, probe, link),
                Choose::Close => return self.cancel(link),
                // These open a menu, which was done.
                Choose::Sound | Choose::Rate | Choose::Codec => {}
            },
            Asked::Row(Row::Record(choice)) => match choice {
                Choice::Sound(sound) => self.options.sound = sound,
                Choice::Rate(rate) => self.options.frame_rate = rate,
                Choice::Codec(codec) => self.set_codec(codec),
            },
            Asked::Control(Control::Mode(mode)) => match mode {
                Aiming::Region | Aiming::Window => aim.outline_windows(mode == Aiming::Window),
                Aiming::Picture => {
                    aim.follow = Some(Follow::Capture(Mode::Select));
                    return self.cancel(link);
                }
                mode => {
                    if let Some(key) = mode_key(mode) {
                        aim.wants_last = false;
                        aim.event(Event::Key(key));
                    }
                }
            },
            _ => {}
        }
        None
    }

    /// Feeds one overlay event; `Some` ends the picker.
    pub fn event(
        &mut self,
        aim: &mut Aim<'_>,
        event: Event,
        now_ms: u64,
        probe: Probe<'_>,
        link: &mut dyn RecorderLink,
    ) -> Option<Outcome> {
        if self.counting() {
            return match event {
                Event::Close
                | Event::Right
                | Event::Key(Key::Escape | Key::Close | Key::Discard) => self.cancel(link),
                _ => None,
            };
        }
        if !matches!(event, Event::Wake | Event::Key(Key::Swallow)) {
            aim.hint = None;
        }
        let host = self.host(aim);
        let outcome = match self.chrome.event(event, aim, &host) {
            Answer::Taken => None,
            Answer::Asked(asked) => self.asked(asked, aim, now_ms, probe, link),
            Answer::Pass => self.aimed(aim, event, now_ms, probe, link),
        };
        if outcome.is_none() && !aim.dragging() && !matches!(event, Event::Move(..) | Event::Wake) {
            self.retarget(aim, probe, link);
        }
        outcome
    }

    /// An event the controls did not take.
    fn aimed(
        &mut self,
        aim: &mut Aim<'_>,
        event: Event,
        now_ms: u64,
        probe: Probe<'_>,
        link: &mut dyn RecorderLink,
    ) -> Option<Outcome> {
        match event {
            // Keys the screenshot table reserves for other features carry the recording choices
            // here: S sound, R rate, P pointer, T countdown, V video codec, H Keep HDR.
            Event::Key(Key::Unavailable(HINT_SOUND)) => {
                self.options.sound = toggle_sound(self.options.sound);
                None
            }
            Event::Key(Key::Unavailable(HINT_RATE)) => {
                self.options.frame_rate = next_frame_rate(self.options.frame_rate);
                None
            }
            Event::Key(Key::Unavailable(HINT_POINTER)) => {
                self.options.cursor = !self.options.cursor;
                None
            }
            Event::Key(Key::Unavailable(HINT_COUNTDOWN)) => {
                self.options.countdown = !self.options.countdown;
                None
            }
            Event::Key(Key::Unavailable(HINT_CODEC)) => {
                self.set_codec(next_codec(self.options.codec));
                None
            }
            Event::Key(Key::Unavailable(HINT_HDR)) => {
                self.toggle_hdr(aim);
                None
            }
            _ => {
                if matches!(
                    event,
                    Event::Down(..) | Event::Key(Key::Window | Key::Full | Key::Nudge(..))
                ) || (matches!(event, Event::Key(Key::Enter)) && parse_size(&aim.size).is_some())
                {
                    aim.wants_last = false;
                }
                match aim.event(event) {
                    Some(Action::Copy) => self.try_accept(aim, now_ms, probe, link),
                    Some(Action::Cancel | Action::DisplaysChanged | Action::Discard) => {
                        self.cancel(link)
                    }
                    Some(_) => {
                        aim.hint = Some("Not for recording");
                        None
                    }
                    None => None,
                }
            }
        }
    }

    pub fn retarget(&mut self, aim: &Aim<'_>, probe: Probe<'_>, link: &mut dyn RecorderLink) {
        if self.counting() {
            return;
        }
        let target = Self::pick(aim, probe)
            .and_then(|p| decide(p, &regions(aim), self.effective(aim)))
            .ok()
            .map(|d| d.target);
        if target != self.sent {
            if let Some(target) = target {
                link.retarget(target);
            }
            self.sent = target;
        }
    }

    /// Ends the countdown when its time is up. A window that vanished meanwhile returns to the
    /// choice instead of recording nothing.
    pub fn tick(
        &mut self,
        aim: &mut Aim<'_>,
        now_ms: u64,
        probe: Probe<'_>,
        link: &mut dyn RecorderLink,
    ) -> Option<Outcome> {
        let Phase::Counting { decision, .. } = self.phase else {
            return None;
        };
        if self.digit(now_ms).is_some() {
            return None;
        }
        if let Target::Window { handle, process } = decision.target
            && probe(handle as usize, process.pid) != Some(process.created_at)
        {
            self.phase = Phase::Choosing;
            aim.hint = Some(Reject::WindowGone.hint());
            self.dirty = true;
            self.retarget(aim, probe, link);
            return None;
        }
        self.finish(decision, link)
    }
}

fn regions(aim: &Aim<'_>) -> Vec<RegionDisplay> {
    aim.displays.iter().copied().map(Into::into).collect()
}

fn apply_history(
    aim: &mut Aim<'_>,
    session: &mut Session,
    last: Option<mdcap_model::overlay::RepeatRegion>,
    probe: Probe<'_>,
    link: &mut dyn RecorderLink,
) -> bool {
    aim.last = last;
    if session.counting() || !aim.wants_last {
        return false;
    }
    if aim.last.is_some() {
        aim.pick_last();
        aim.hint = None;
        session.retarget(aim, probe, link);
    } else {
        aim.wants_last = false;
        aim.hint = Some("No previous region");
    }
    true
}

// Read the clock after the wait: it may have crossed a countdown digit boundary.
fn wait_event(
    wait: impl FnOnce() -> ResultBox<Event>,
    now: impl FnOnce() -> u64,
) -> ResultBox<(Event, u64)> {
    let event = wait()?;
    Ok((event, now()))
}

fn event_needs_repaint(event: Event, digit: Option<u32>, last_digit: Option<u32>) -> bool {
    !matches!(event, Event::Wake) || digit != last_digit
}

/// What `run` needs from the command line.
pub(super) struct RunOptions {
    pub mode: Mode,
    pub library: PathBuf,
    pub light: bool,
    pub script: Option<PathBuf>,
    /// The hotkey's counter value, when started from the standby child.
    pub stamp: Option<u64>,
    /// Receives one message when the resident asks for the picker to be cancelled (a second
    /// press of Record before the picker armed). Handled as Escape would be.
    pub cancel: Option<mpsc::Receiver<()>>,
    pub instance: Option<String>,
}

fn load_choices(store: &mdcap_settings::Store, root: &Path) -> Options {
    use mdcap_model::settings::RecordingSound;
    let recording = store
        .load_recording_choices(root)
        .map(|loaded| {
            for warning in &loaded.warnings {
                eprintln!("Settings: {warning}");
            }
            loaded.effective(None).recording
        })
        .unwrap_or_else(|error| {
            eprintln!("Settings: {error}");
            mdcap_model::settings::RecordingSettings::default()
        });
    let application = recording.sound == RecordingSound::Application;
    let mut recording = recording;
    // The settings page never saves this pair, but a file edited by hand can hold it, and it
    // would make every pick end in a refusal.
    recording.keep_hdr &= recording.codec != Codec::H264;
    if application {
        recording.sound = RecordingSound::Off;
    }
    let mut options = recording.options(None).unwrap_or_default();
    // The recorder still requires variable frame timing.
    options.constant_frame_rate = false;
    if application {
        options.sound = mdcap_model::recording::Sound::RegionApplication;
    }
    options
}

fn save_choices(store: &mdcap_settings::Store, initial: Options, options: &Options) {
    let mut chosen = mdcap_model::settings::RecordingSettings::default();
    chosen.remember(options);
    let mut fields = Vec::new();
    if initial.frame_rate != options.frame_rate {
        fields.push("record_rate");
    }
    if initial.cursor != options.cursor {
        fields.push("record_pointer");
    }
    if initial.countdown != options.countdown {
        fields.push("record_countdown");
    }
    if initial.sound != options.sound {
        fields.push("record_sound");
    }
    if initial.codec != options.codec {
        fields.push("record_codec");
    }
    // With the codec too: a file edited by hand may hold Keep HDR beside H.264.
    if initial.keep_hdr != options.keep_hdr || initial.codec != options.codec {
        fields.push("record_hdr");
    }
    if fields.is_empty() {
        return;
    }
    if let Err(error) = store.update_resetting(&fields, |settings| {
        let recording = &mut settings.recording;
        if initial.frame_rate != options.frame_rate {
            recording.frame_rate = chosen.frame_rate;
        }
        if initial.cursor != options.cursor {
            recording.cursor = chosen.cursor;
        }
        if initial.countdown != options.countdown {
            recording.countdown = chosen.countdown;
        }
        if initial.sound != options.sound {
            recording.sound = chosen.sound;
        }
        if initial.codec != options.codec {
            recording.codec = chosen.codec;
        }
        if initial.keep_hdr != options.keep_hdr || initial.codec != options.codec {
            recording.keep_hdr = chosen.keep_hdr;
        }
    }) {
        eprintln!("Recording choices: {error}");
    }
}

/// Copy completes before the presentation callback can create or show any windows.
fn with_copied<C, R>(
    copy: impl FnOnce() -> ResultBox<C>,
    present: impl FnOnce(&C) -> ResultBox<R>,
) -> ResultBox<R> {
    let capture = copy()?;
    present(&capture)
}

/// What a pick leaves to its caller, once the recorder and the resident know how it ended.
#[derive(Default)]
pub(super) struct Left {
    /// What the mode bar asked for instead.
    pub follow: Option<Follow>,
    /// The notice that the recording did not start, up until it is read.
    pub problem: Option<super::LiveNotice>,
}

/// Says that the recording did not start. In a scripted run it goes by itself.
fn not_started(
    draw: &mut mdcap_draw::Draw,
    aim: &Aim<'_>,
    reason: &str,
    scripted: bool,
    clock: Clock,
) -> Option<super::LiveNotice> {
    let words = super::notice::words("Recording did not start", Some(reason), false);
    let now = std::time::Instant::now();
    let live = super::show_notice(draw, aim, words, scripted, now).ok()??;
    if live.stays() {
        return Some(live);
    }
    let _ = live.fade(clock, scripted);
    None
}

/// Shows the frozen overlay and runs the picker until a decision or a cancel. Writes no library
/// entry; only the saved choices file. `left` is what the caller still has to do.
pub(super) fn run(
    options: RunOptions,
    link: &mut dyn RecorderLink,
    left: &mut Left,
) -> ResultBox<Outcome> {
    let clock = Clock::new()?;
    let start = options.stamp.unwrap_or_else(|| clock.now());
    let scripted = options.script.is_some();
    let root = &options.library;
    let mut script = match &options.script {
        Some(path) => Some(script::parse(&std::fs::read_to_string(path)?)?),
        None => None,
    };
    let early = EarlyKeys::register(!scripted);
    with_copied(
        || Capture::take(clock).map_err(Into::into),
        |capture| {
            let bounds = capture.rect;
            let _ = capture.flush(clock);
            let before = mdcap_capture::foreground();
            let messages = mdcap_capture::activation_count();
            let pixels_ms = clock.ms(start, capture.held);
            let _trace = super::Trace {
                before,
                messages,
                pixels_ms,
            };
            // Like the screenshot path, a failed sample or metadata read falls back instead of failing.
            let snapshot = Snapshot::sample()
                .map_err(|e| eprintln!("snapshot: {e}"))
                .ok();
            let layouts = display_bounds().unwrap_or_else(|_| vec![bounds]);
            let mut overlay = Overlay::open_with_hidden(capture, &layouts, clock, early, None)?;
            let visible = clock.now();
            overlay.enable_input(!scripted, clock)?;
            for warning in overlay.take_key_warnings() {
                eprintln!("key warning: {warning}");
            }
            let sampled = snapshot.as_ref().map(Snapshot::pointer);
            let mut metadata = snapshot
                .and_then(|s| {
                    s.read(clock, bounds)
                        .map_err(|e| eprintln!("metadata: {e}"))
                        .ok()
                })
                .unwrap_or_else(|| {
                    let mut fallback = super::fallback_metadata(bounds);
                    if let Some(pointer) = sampled {
                        fallback.pointer = pointer;
                    }
                    fallback
                });
            if metadata.displays.is_empty() {
                metadata.displays = super::fallback_metadata(bounds).displays;
            }
            let message = FromChild::Visible {
                pixels_ms: clock.ms(start, capture.held),
                visible_ms: clock.ms(start, visible),
            };
            link.visible(message);
            let mut aim = Aim::new(
                bounds,
                metadata.pointer,
                &metadata.windows,
                &metadata.displays,
                &options.mode,
            );
            let wake = Wake::current();
            let (history_tx, history) = mpsc::channel();
            let history_displays = regions(&aim);
            let history_root = root.clone();
            std::thread::spawn(move || {
                let _ =
                    history_tx.send(mdcap_library::last_region(&history_root, &history_displays));
                wake.post();
            });
            // Which displays are in HDR mode decides whether the bar offers Keep HDR. DXGI can
            // stall in a driver, so it is asked on a thread of its own and the picker does not
            // wait; no answer leaves the choice open and the recorder looks for itself.
            let wake = Wake::current();
            let (hdr_tx, hdr_displays) = mpsc::channel();
            std::thread::spawn(move || {
                match mdcap_capture::Warm::hdr_outputs() {
                    Ok(displays) => drop(hdr_tx.send(displays)),
                    Err(error) => eprintln!("record picker: HDR displays: {error}"),
                }
                wake.post();
            });
            let cancel_asked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            if let Some(requests) = options.cancel {
                let (asked, wake) = (cancel_asked.clone(), Wake::current());
                std::thread::spawn(move || {
                    if requests.recv().is_ok() {
                        asked.store(true, std::sync::atomic::Ordering::SeqCst);
                        wake.post();
                    }
                });
            }
            aim.wants_last = options.mode == Mode::RecordLastRegion;
            let store =
                mdcap_settings::Store::for_run(Some(root), options.instance.as_deref()).ok();
            let initial = store
                .as_ref()
                .map_or_else(Options::default, |store| load_choices(store, root));
            let mut session = Session::new(initial);
            // From here every exit, error or panic reaches the recorder as a cancel unless accepted.
            let mut guarded = Guarded {
                inner: link,
                armed: false,
            };
            let link = &mut guarded;
            session.start(&aim, link);
            let theme = store
                .as_ref()
                .and_then(|store| store.load().ok())
                .map(|loaded| loaded.effective(None).theme);
            let mut draw = super::renderer(options.light, theme);
            let still = motion_reduced();
            let probe = |hwnd: usize, pid: u32| window_process_created(hwnd, pid);
            overlay.install_wheel()?;
            let mut last_digit = None;
            let mut pending = None;
            let mut pending_since: Option<std::time::Instant> = None;
            paint(&mut overlay, &aim, &mut draw, &mut session, 0)?;
            aim.find_works();
            let outcome = loop {
                link.ui_tick();
                if let Some(event) = link.poll() {
                    match resolve_link(event, pending) {
                        Err(reason) => {
                            overlay.hide();
                            left.problem = not_started(&mut draw, &aim, &reason, scripted, clock);
                            return Err(reason.into());
                        }
                        Ok(outcome) => break outcome,
                    }
                }
                let now = u64::from(clock.ms(visible, clock.now()));
                if let (Some(outcome), Some(started)) = (pending, pending_since) {
                    if let Some(result) = pending_timeout(outcome, started.elapsed()) {
                        if matches!(outcome, Outcome::Decision(_)) && !link.abort_pending_accept() {
                            next_event(Some(50))?;
                            continue;
                        }
                        let reason = match result {
                            Ok(outcome) => break outcome,
                            Err(reason) => reason,
                        };
                        left.problem = not_started(&mut draw, &aim, reason, scripted, clock);
                        return Err(reason.into());
                    }
                    next_event(Some(50))?;
                    continue;
                }
                // Not reached while an accept or a cancel is already pending (above).
                if cancel_asked.swap(false, std::sync::atomic::Ordering::SeqCst)
                    && let Some(out) = session.cancel(link)
                {
                    (pending, pending_since) = begin_pending(out, || overlay.hide());
                    continue;
                }
                let mut repaint = false;
                if let Ok(result) = history.try_recv() {
                    repaint |=
                        apply_history(&mut aim, &mut session, result.unwrap_or(None), &probe, link);
                }
                if let Ok(displays) = hdr_displays.try_recv() {
                    repaint |= session.set_hdr_displays(displays);
                }
                if let Some(out) = session.tick(&mut aim, now, &probe, link) {
                    (pending, pending_since) = begin_pending(out, || overlay.hide());
                    continue;
                }
                repaint |= session.take_dirty();
                let (more, next_part) = session.chrome.advance(now as u32, still);
                repaint |= more;
                if repaint {
                    paint(&mut overlay, &aim, &mut draw, &mut session, now)?;
                }
                let from_script = script.as_mut().and_then(|events| match events.front() {
                    Some((ms, _)) if u64::from(*ms) <= now => events.pop_front().map(|(_, e)| e),
                    _ => None,
                });
                let (event, now) = if let Some(event) = from_script {
                    (event, now)
                } else {
                    if script.as_ref().is_some_and(|e| e.is_empty())
                        && !session.counting()
                        && now > 1000
                    {
                        return Err("Script ended without completing the pick".into());
                    }
                    let deadline = match &script {
                        Some(events) => events
                            .front()
                            .map(|(ms, _)| ms.saturating_sub(now as u32))
                            .or(Some(50)),
                        None => None,
                    };
                    // The ring of the countdown moves between the digits.
                    let ring = (session.counting() && !still).then_some(33);
                    let deadline = [deadline, session.wait_ms(now), ring, next_part, Some(1000)]
                        .into_iter()
                        .flatten()
                        .min();
                    let (event, now) = wait_event(
                        || next_event(deadline).map_err(Into::into),
                        || u64::from(clock.ms(visible, clock.now())),
                    )?;
                    if scripted && !matches!(event, Event::Close | Event::Wake) {
                        continue;
                    }
                    (event, now)
                };
                let event = match event {
                    Event::Down(at, m) | Event::Up(at, m) if at.x == i32::MIN => {
                        let window = aim
                            .windows
                            .iter()
                            .find(|w| w.rect.w >= 120 && w.rect.h >= 80)
                            .ok_or("No test window on the desktop")?;
                        let at = Pt::new(
                            window.rect.x + window.rect.w / 2,
                            window.rect.y + window.rect.h / 2,
                        );
                        if matches!(event, Event::Down(..)) {
                            Event::Down(at, m)
                        } else {
                            Event::Up(at, m)
                        }
                    }
                    other => other,
                };
                if let Some(out) = session.event(&mut aim, event, now, &probe, link) {
                    (pending, pending_since) = begin_pending(out, || overlay.hide());
                    continue;
                }
                let turning = session.counting() && !still;
                if turning || event_needs_repaint(event, session.digit(now), last_digit) {
                    last_digit = session.digit(now);
                    paint(&mut overlay, &aim, &mut draw, &mut session, now)?;
                }
            };
            overlay.hide();
            left.follow = aim.follow.take();
            if matches!(&outcome, Outcome::Decision(_))
                && let Some(store) = &store
                && session.options != initial
            {
                save_choices(store, initial, &session.options);
            }
            Ok(outcome)
        },
    )
}

/// Keep HDR on a display that is not in HDR mode.
const HDR_OFF: &str = "HDR is off on this display";

/// The hints the picker shows as they are: its own three and every reason a pick is refused
/// ([`Reject::ALL`], so a reason added later is shown too). Any other hint from the shared
/// aiming state shows nothing.
fn shown_hint(hint: &'static str) -> Option<&'static str> {
    const OWN: [&str; 3] = ["No previous region", "Not for recording", HDR_OFF];
    (OWN.contains(&hint) || Reject::ALL.iter().any(|reject| reject.hint() == hint)).then_some(hint)
}

/// Forwards to the recorder link and cancels on drop (error exit or panic) unless the pick was
/// accepted or cancelled already.
struct Guarded<'a> {
    inner: &'a mut dyn RecorderLink,
    armed: bool,
}

impl RecorderLink for Guarded<'_> {
    fn visible(&mut self, message: FromChild) {
        self.inner.visible(message);
    }
    fn arm(&mut self, monitor: u64) {
        self.inner.arm(monitor);
        self.armed = true;
    }
    fn retarget(&mut self, target: Target) {
        self.inner.retarget(target);
    }
    fn accept(&mut self, decision: &Decision) {
        self.armed = false;
        self.inner.accept(decision);
    }
    fn cancel(&mut self) {
        self.armed = false;
        self.inner.cancel();
    }
    fn poll(&mut self) -> Option<LinkEvent> {
        self.inner.poll()
    }
    fn no_monitor(&mut self) {
        self.inner.no_monitor();
    }
    fn ui_tick(&mut self) {
        self.inner.ui_tick();
    }
    fn abort_pending_accept(&mut self) -> bool {
        self.inner.abort_pending_accept()
    }
}

impl Drop for Guarded<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.inner.cancel();
        }
    }
}

fn paint(
    overlay: &mut Overlay<'_>,
    aim: &Aim<'_>,
    draw: &mut Draw,
    session: &mut Session,
    now_ms: u64,
) -> ResultBox<()> {
    let host = session.host(aim);
    let view = View {
        live: false,
        quiet: false,
        annotation: false,
    };
    let said = aim.hint.and_then(shown_hint).map(String::from);
    let about = (view, session.count(now_ms), said);
    let scene = scene::scene(draw, aim, &host, &mut session.chrome, about, |at| {
        overlay.shown_pixel(at)
    });
    super::brighten(overlay, &scene)?;
    overlay.controls(&scene.tiles(), 255)?;
    mdcap_capture::set_pointer_shape(scene.cursor);
    if !aim.dragging() {
        overlay.spoken(&words(aim, session, now_ms));
    }
    Ok(())
}

/// What a screen reader is told of the picker, after its controls were laid out.
fn words(aim: &Aim<'_>, session: &Session, now_ms: u64) -> Spoken {
    use mdcap_draw::spoken::{MODES, RECORD_OPTIONS, sentences};
    let (stage, detail) = match (session.digit(now_ms), aim.selection.rect()) {
        (Some(digit), _) => ("starts in", digit.to_string()),
        (None, Some(rect)) => ("selected", format!("{} \u{d7} {}", rect.w, rect.h)),
        (None, None) => ("select what to record", String::new()),
    };
    let title = if aim.selection.rect().is_some() {
        RECORD_OPTIONS
    } else {
        MODES
    };
    Spoken {
        title: "mdcap recording",
        stage,
        detail,
        said: aim.hint.and_then(shown_hint).map(sentences),
        panels: session.chrome.spoken(title),
    }
}

#[cfg(test)]
mod tests {
    use super::super::chrome::{Shows, Stage};
    use super::*;
    use mdcap_capture::{Display, Modifiers, Window};
    use mdcap_model::{
        geom::Rect,
        keytable::Mode,
        recording::{Codec, FrameRate, Sound},
    };

    #[derive(Default)]
    struct Fake(Vec<String>);

    impl RecorderLink for Fake {
        fn arm(&mut self, monitor: u64) {
            self.0.push(format!("arm {monitor}"));
        }
        fn retarget(&mut self, target: Target) {
            self.0.push(format!("retarget {target:?}"));
        }
        fn accept(&mut self, decision: &Decision) {
            self.0.push(format!("accept {:?}", decision.target));
        }
        fn cancel(&mut self) {
            self.0.push("cancel".into());
        }
    }

    fn displays() -> [Display; 2] {
        [
            Display {
                rect: Rect::new(-1920, 0, 1920, 1080),
                dpi: 96,
                id: 1,
            },
            Display {
                rect: Rect::new(0, 0, 2560, 1440),
                dpi: 96,
                id: 2,
            },
        ]
    }

    fn alive(_: usize, pid: u32) -> Option<u64> {
        Some(u64::from(pid) * 10)
    }

    fn gone(_: usize, _: u32) -> Option<u64> {
        None
    }

    fn drag(aim: &mut Aim<'_>, s: &mut Session, a: Pt, b: Pt, link: &mut Fake) {
        let m = Modifiers::default();
        s.event(aim, Event::Down(a, m), 0, &alive, link);
        s.event(aim, Event::Move(b, m, true), 0, &alive, link);
        s.event(aim, Event::Up(b, m), 0, &alive, link);
    }

    fn setup<'a>(windows: &'a [Window], displays: &'a [Display]) -> Aim<'a> {
        Aim::new(
            Rect::new(-1920, 0, 4480, 1440),
            Pt::new(100, 100),
            windows,
            displays,
            &Mode::Record,
        )
    }

    #[test]
    fn a_negative_origin_drag_then_enter_counts_down_then_accepts_once() {
        let d = displays();
        let mut aim = setup(&[], &d);
        let mut link = Fake::default();
        let mut s = Session::new(Options::default());
        s.start(&aim, &mut link);
        drag(
            &mut aim,
            &mut s,
            Pt::new(-1000, 100),
            Pt::new(-701, 301),
            &mut link,
        );
        let enter = Event::Key(Key::Enter);
        assert!(s.event(&mut aim, enter, 1000, &alive, &mut link).is_none());
        assert!(s.counting());
        // A second Enter during the countdown does nothing.
        assert!(s.event(&mut aim, enter, 1100, &alive, &mut link).is_none());
        assert_eq!(s.digit(1000), Some(3));
        assert_eq!(s.digit(3999), Some(1));
        assert!(s.tick(&mut aim, 3999, &alive, &mut link).is_none());
        let out = s.tick(&mut aim, 4000, &alive, &mut link);
        assert!(matches!(out, Some(Outcome::Decision(dec))
            if dec.target == Target::Region { display: 1, rect: Rect::new(920, 100, 299, 201) }));
        assert_eq!(link.0.iter().filter(|l| l.starts_with("accept")).count(), 1);
        assert_eq!(link.0[0], "arm 2");
    }

    #[test]
    fn escape_during_the_countdown_cancels_and_nothing_is_accepted() {
        let d = displays();
        let mut aim = setup(&[], &d);
        let mut link = Fake::default();
        let mut s = Session::new(Options::default());
        drag(
            &mut aim,
            &mut s,
            Pt::new(10, 10),
            Pt::new(300, 300),
            &mut link,
        );
        s.event(&mut aim, Event::Key(Key::Enter), 0, &alive, &mut link);
        assert!(s.counting());
        let out = s.event(&mut aim, Event::Key(Key::Escape), 500, &alive, &mut link);
        assert_eq!(out, Some(Outcome::Cancelled));
        assert!(!link.0.iter().any(|l| l.starts_with("accept")));
        assert_eq!(link.0.last().unwrap(), "cancel");
    }

    #[test]
    fn escape_clears_the_selection_then_cancels() {
        let d = displays();
        let mut aim = setup(&[], &d);
        let mut link = Fake::default();
        let mut s = Session::new(Options::default());
        drag(
            &mut aim,
            &mut s,
            Pt::new(10, 10),
            Pt::new(300, 300),
            &mut link,
        );
        let esc = Event::Key(Key::Escape);
        assert!(s.event(&mut aim, esc, 0, &alive, &mut link).is_none());
        assert_eq!(
            s.event(&mut aim, esc, 0, &alive, &mut link),
            Some(Outcome::Cancelled)
        );
    }

    #[test]
    fn countdown_off_accepts_at_once_and_tiny_or_spanning_picks_are_refused() {
        let d = displays();
        let mut aim = setup(&[], &d);
        let mut link = Fake::default();
        let mut s = Session::new(Options {
            countdown: false,
            ..Options::default()
        });
        drag(
            &mut aim,
            &mut s,
            Pt::new(10, 10),
            Pt::new(20, 20),
            &mut link,
        );
        let enter = Event::Key(Key::Enter);
        assert!(s.event(&mut aim, enter, 0, &alive, &mut link).is_none());
        assert_eq!(aim.hint, Some("Selection too small"));
        let mut aim = setup(&[], &d);
        drag(
            &mut aim,
            &mut s,
            Pt::new(-100, 100),
            Pt::new(100, 300),
            &mut link,
        );
        assert!(s.event(&mut aim, enter, 0, &alive, &mut link).is_none());
        assert_eq!(aim.hint, Some("One display at a time"));
        let mut aim = setup(&[], &d);
        drag(
            &mut aim,
            &mut s,
            Pt::new(10, 10),
            Pt::new(400, 300),
            &mut link,
        );
        assert!(matches!(
            s.event(&mut aim, enter, 0, &alive, &mut link),
            Some(Outcome::Decision(_))
        ));
    }

    #[test]
    fn keys_set_the_choices_and_unsupported_ones_cannot_be_reached() {
        let d = displays();
        let mut aim = setup(&[], &d);
        let mut link = Fake::default();
        let mut s = Session::new(Options::default());
        let key = |s: &mut Session, aim: &mut Aim<'_>, name| {
            s.event(
                aim,
                Event::Key(Key::Unavailable(name)),
                0,
                &alive,
                &mut Fake::default(),
            );
        };
        key(&mut s, &mut aim, HINT_SOUND);
        assert_eq!(s.options.sound, Sound::System);
        key(&mut s, &mut aim, HINT_RATE);
        assert_eq!(s.options.frame_rate, FrameRate::Fps120);
        key(&mut s, &mut aim, HINT_POINTER);
        assert!(!s.options.cursor);
        key(&mut s, &mut aim, HINT_COUNTDOWN);
        assert!(!s.options.countdown);
        assert_eq!(s.options.codec, Codec::H264);
        // H does nothing for H.264 but say why, and V reaches every codec.
        key(&mut s, &mut aim, HINT_HDR);
        assert!(!s.options.keep_hdr);
        assert_eq!(aim.hint, Some("Keep HDR needs AV1 or HEVC"));
        key(&mut s, &mut aim, HINT_CODEC);
        assert_eq!(s.options.codec, Codec::Hevc);
        assert_eq!(aim.hint, None);
        key(&mut s, &mut aim, HINT_HDR);
        assert!(s.options.keep_hdr);
        key(&mut s, &mut aim, HINT_CODEC);
        assert_eq!((s.options.codec, s.options.keep_hdr), (Codec::Av1, true));
        assert!(s.options.supported_by_v1());
        // H.264 cannot keep HDR, so it does not take the choice along.
        key(&mut s, &mut aim, HINT_CODEC);
        assert_eq!((s.options.codec, s.options.keep_hdr), (Codec::H264, false));
        assert!(s.options.supported_by_v1());
        let _ = &mut link;
    }

    #[test]
    fn the_bar_buttons_set_choices_and_record_starts() {
        let d = displays();
        let mut aim = setup(&[], &d);
        let mut link = Fake::default();
        let mut s = Session::new(Options::default());
        drag(
            &mut aim,
            &mut s,
            Pt::new(100, 100),
            Pt::new(500, 400),
            &mut link,
        );
        use super::super::chrome::tests::{choose, click};
        let mut draw = Draw::new(true);
        let mut press = |s: &mut Session, aim: &mut Aim<'_>, choose, link: &mut Fake| {
            let mut shown = |s: &mut Session, aim: &Aim<'_>| {
                let host = s.host(aim);
                let shows = Shows {
                    modes: true,
                    dock: true,
                };
                s.chrome.stage = Stage::FULL;
                s.chrome.lay(aim, &host, &mut draw, shows);
            };
            shown(s, aim);
            let mut out = None;
            for event in click(&s.chrome, Control::Record(choose)) {
                out = s.event(aim, event, 0, &alive, link);
            }
            shown(s, aim);
            out
        };
        press(&mut s, &mut aim, Choose::Rate, &mut link);
        let rate = Row::Record(Choice::Rate(FrameRate::Display));
        for event in choose(&s.chrome, rate) {
            s.event(&mut aim, event, 0, &alive, &mut link);
        }
        assert_eq!(s.options.frame_rate, FrameRate::Display);
        press(&mut s, &mut aim, Choose::Sound, &mut link);
        for event in choose(&s.chrome, Row::Record(Choice::Sound(Sound::System))) {
            s.event(&mut aim, event, 0, &alive, &mut link);
        }
        assert_eq!(s.options.sound, Sound::System);
        press(&mut s, &mut aim, Choose::Pointer, &mut link);
        assert!(!s.options.cursor);
        assert!(press(&mut s, &mut aim, Choose::Record, &mut link).is_none());
        assert!(s.counting());
    }

    #[test]
    fn the_bars_picture_ends_the_picker_for_a_screenshot() {
        use super::super::chrome::tests::click;
        let d = displays();
        let mut aim = setup(&[], &d);
        let mut link = Fake::default();
        let mut s = Session::new(Options::default());
        s.chrome.stage = Stage::FULL;
        let host = s.host(&aim);
        let shows = Shows {
            modes: true,
            dock: true,
        };
        s.chrome.lay(&aim, &host, &mut Draw::new(false), shows);
        let [down, up] = click(&s.chrome, Control::Mode(Aiming::Picture));
        assert!(s.event(&mut aim, down, 0, &alive, &mut link).is_none());
        let out = s.event(&mut aim, up, 0, &alive, &mut link);
        assert_eq!(out, Some(Outcome::Cancelled));
        assert_eq!(aim.follow, Some(Follow::Capture(Mode::Select)));
    }

    #[test]
    fn a_window_pick_carries_its_identity_and_a_vanished_window_is_refused() {
        let d = displays();
        let windows = [Window {
            identity: (77, 5),
            rect: Rect::new(200, 200, 600, 400),
            rounded: None,
            pass_through: None,
        }];
        let mut aim = setup(&windows, &d);
        aim.pointer = Pt::new(300, 300);
        aim.pick_window();
        let mut link = Fake::default();
        let mut s = Session::new(Options {
            countdown: false,
            ..Options::default()
        });
        let enter = Event::Key(Key::Enter);
        assert!(s.event(&mut aim, enter, 0, &gone, &mut link).is_none());
        assert_eq!(aim.hint, Some("Window is gone"));
        let out = s.event(&mut aim, enter, 0, &alive, &mut link);
        assert!(
            matches!(out, Some(Outcome::Decision(dec)) if dec.target == Target::Window {
                handle: 77,
                process: ProcessIdentity { pid: 5, created_at: 50 },
            })
        );
    }

    #[test]
    fn a_window_that_vanishes_during_the_countdown_returns_to_the_choice() {
        let d = displays();
        let windows = [Window {
            identity: (77, 5),
            rect: Rect::new(200, 200, 600, 400),
            rounded: None,
            pass_through: None,
        }];
        let mut aim = setup(&windows, &d);
        aim.pointer = Pt::new(300, 300);
        aim.pick_window();
        let mut link = Fake::default();
        let mut s = Session::new(Options::default());
        s.event(&mut aim, Event::Key(Key::Enter), 0, &alive, &mut link);
        assert!(s.counting());
        assert!(s.tick(&mut aim, 3000, &gone, &mut link).is_none());
        assert!(!s.counting());
        assert!(!link.0.iter().any(|l| l.starts_with("accept")));
    }

    #[test]
    fn the_guard_cancels_on_error_exit_and_on_panic_but_not_after_accept() {
        let mut fake = Fake::default();
        {
            let mut g = Guarded {
                inner: &mut fake,
                armed: false,
            };
            g.arm(1);
        }
        assert_eq!(fake.0, ["arm 1", "cancel"]);
        let mut fake = Fake::default();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut g = Guarded {
                inner: &mut fake,
                armed: false,
            };
            g.arm(1);
            panic!("boom");
        }));
        assert_eq!(fake.0.last().unwrap(), "cancel");
        let mut fake = Fake::default();
        {
            let mut g = Guarded {
                inner: &mut fake,
                armed: false,
            };
            g.arm(1);
            g.accept(&Decision {
                target: Target::Display(1),
                options: Options::default(),
            });
        }
        assert_eq!(fake.0.len(), 2);
        // Never armed: nothing to cancel.
        let mut fake = Fake::default();
        drop(Guarded {
            inner: &mut fake,
            armed: false,
        });
        assert!(fake.0.is_empty());
    }

    #[test]
    fn unknown_hints_of_the_shared_overlay_show_nothing() {
        assert_eq!(shown_hint("Freeform"), None);
        assert_eq!(shown_hint("Colour picker"), None);
        assert_eq!(shown_hint("Not built yet"), None);
        // Astra L1: the reason a pick is refused is shown, whichever it is.
        for reject in Reject::ALL {
            assert_eq!(shown_hint(reject.hint()), Some(reject.hint()));
        }
        assert_eq!(
            shown_hint("Selection too small"),
            Some("Selection too small")
        );
        assert_eq!(
            shown_hint("One application needs a window or a smaller region"),
            Some("One application needs a window or a smaller region")
        );
        assert_eq!(shown_hint("No previous region"), Some("No previous region"));
    }

    #[test]
    fn choice_keys_and_bar_clicks_clear_an_old_hint() {
        let d = displays();
        let mut aim = setup(&[], &d);
        let mut link = Fake::default();
        let mut s = Session::new(Options::default());
        aim.hint = Some("Selection too small");
        s.event(
            &mut aim,
            Event::Key(Key::Unavailable(HINT_SOUND)),
            0,
            &alive,
            &mut link,
        );
        assert_eq!(aim.hint, None);
    }

    #[test]
    fn a_window_lost_in_the_countdown_repaints_and_retargets() {
        let d = displays();
        let windows = [Window {
            identity: (77, 5),
            rect: Rect::new(200, 200, 600, 400),
            rounded: None,
            pass_through: None,
        }];
        let mut aim = setup(&windows, &d);
        aim.pointer = Pt::new(300, 300);
        aim.pick_window();
        let mut link = Fake::default();
        let mut s = Session::new(Options::default());
        s.event(&mut aim, Event::Key(Key::Enter), 0, &alive, &mut link);
        assert!(link.0.iter().any(|l| l.starts_with("retarget")));
        let before = link.0.len();
        assert!(!s.take_dirty());
        s.tick(&mut aim, 3000, &gone, &mut link);
        assert!(s.take_dirty());
        assert!(!s.take_dirty());
        // The window pick no longer decides, so the recorder's target is dropped.
        assert_eq!(s.sent, None);
        assert!(link.0.len() >= before);
    }

    #[test]
    fn a_repeated_region_is_retargeted_when_it_arrives_late() {
        let d = displays();
        let mut aim = setup(&[], &d);
        let mut link = Fake::default();
        let mut s = Session::new(Options::default());
        aim.last = Some(mdcap_model::overlay::RepeatRegion {
            pieces: vec![Rect::new(100, 100, 300, 200)],
            bounds: Rect::new(100, 100, 300, 200),
        });
        aim.pick_last();
        s.retarget(&aim, &alive, &mut link);
        assert_eq!(
            link.0.iter().filter(|l| l.starts_with("retarget")).count(),
            1
        );
    }

    #[test]
    fn a_wait_crossing_a_digit_boundary_requests_a_repaint() {
        let d = displays();
        let mut aim = setup(&[], &d);
        let mut link = Fake::default();
        let mut s = Session::new(Options::default());
        drag(
            &mut aim,
            &mut s,
            Pt::new(10, 10),
            Pt::new(300, 300),
            &mut link,
        );
        s.event(&mut aim, Event::Key(Key::Enter), 0, &alive, &mut link);
        let clock = std::cell::Cell::new(999);
        let last = s.digit(clock.get());
        let (event, now) = wait_event(
            || {
                clock.set(1000);
                Ok(Event::Wake)
            },
            || clock.get(),
        )
        .unwrap();
        assert_eq!(s.digit(now), Some(2));
        assert!(event_needs_repaint(event, s.digit(now), last));
        assert!(!event_needs_repaint(Event::Wake, Some(2), Some(2)));
    }

    #[test]
    fn late_history_does_not_change_a_countdown_selection_or_target() {
        let d = displays();
        let mut aim = setup(&[], &d);
        let mut link = Fake::default();
        let mut s = Session::new(Options::default());
        drag(
            &mut aim,
            &mut s,
            Pt::new(10, 10),
            Pt::new(300, 300),
            &mut link,
        );
        aim.wants_last = true;
        s.event(&mut aim, Event::Key(Key::Enter), 0, &alive, &mut link);
        let selection = aim.selection.rect();
        let sent = link.0.len();
        let last = mdcap_model::overlay::RepeatRegion {
            pieces: vec![Rect::new(500, 500, 200, 200)],
            bounds: Rect::new(500, 500, 200, 200),
        };
        assert!(!apply_history(
            &mut aim,
            &mut s,
            Some(last),
            &alive,
            &mut link
        ));
        assert!(aim.last.is_some());
        assert_eq!(aim.selection.rect(), selection);
        assert_eq!(link.0.len(), sent);
    }

    #[test]
    fn manual_drag_wins_over_delayed_last_region_before_accept() {
        let d = displays();
        let mut aim = setup(&[], &d);
        let mut link = Fake::default();
        let mut s = Session::new(Options {
            countdown: false,
            ..Options::default()
        });
        aim.wants_last = true;
        drag(
            &mut aim,
            &mut s,
            Pt::new(10, 10),
            Pt::new(300, 300),
            &mut link,
        );
        let selected = aim.selection.rect().unwrap();
        let old = Rect::new(500, 500, 200, 200);
        assert!(!apply_history(
            &mut aim,
            &mut s,
            Some(mdcap_model::overlay::RepeatRegion {
                pieces: vec![old],
                bounds: old,
            }),
            &alive,
            &mut link
        ));
        let out = s.event(&mut aim, Event::Key(Key::Enter), 0, &alive, &mut link);
        assert!(
            matches!(out, Some(Outcome::Decision(dec)) if matches!(dec.target, Target::Region { rect, .. } if rect == selected))
        );
    }

    #[test]
    fn window_key_wins_over_delayed_last_region_before_accept() {
        let d = displays();
        let windows = [Window {
            identity: (77, 5),
            rect: Rect::new(200, 200, 600, 400),
            rounded: None,
            pass_through: None,
        }];
        let mut aim = setup(&windows, &d);
        aim.pointer = Pt::new(300, 300);
        aim.wants_last = true;
        let mut link = Fake::default();
        let mut s = Session::new(Options {
            countdown: false,
            ..Options::default()
        });
        s.event(&mut aim, Event::Key(Key::Window), 0, &alive, &mut link);
        let old = Rect::new(500, 500, 200, 200);
        assert!(!apply_history(
            &mut aim,
            &mut s,
            Some(mdcap_model::overlay::RepeatRegion {
                pieces: vec![old],
                bounds: old,
            }),
            &alive,
            &mut link
        ));
        let out = s.event(&mut aim, Event::Key(Key::Enter), 0, &alive, &mut link);
        assert!(
            matches!(out, Some(Outcome::Decision(dec)) if matches!(dec.target, Target::Window { handle: 77, .. }))
        );
    }

    #[test]
    fn retarget_is_sent_only_when_the_target_changes() {
        let d = displays();
        let mut aim = setup(&[], &d);
        let mut link = Fake::default();
        let mut s = Session::new(Options::default());
        drag(
            &mut aim,
            &mut s,
            Pt::new(10, 10),
            Pt::new(300, 300),
            &mut link,
        );
        s.event(
            &mut aim,
            Event::Key(Key::Unavailable(HINT_POINTER)),
            0,
            &alive,
            &mut link,
        );
        let n = link.0.iter().filter(|l| l.starts_with("retarget")).count();
        assert_eq!(n, 1);
    }

    #[test]
    fn unknown_monitor_is_not_armed() {
        let mut d = displays();
        d.iter_mut().for_each(|display| display.id = 0);
        let aim = setup(&[], &d);
        let mut link = Fake::default();
        Session::new(Options::default()).start(&aim, &mut link);
        assert!(link.0.is_empty());
    }

    #[test]
    fn copy_completes_before_show_and_arm() {
        let order = std::cell::RefCell::new(Vec::new());
        let result = with_copied(
            || {
                order.borrow_mut().push("copy");
                Ok(())
            },
            |_| {
                order.borrow_mut().push("show");
                let d = displays();
                let aim = setup(&[], &d);
                let mut link = Fake::default();
                Session::new(Options::default()).start(&aim, &mut link);
                if link.0 == ["arm 2"] {
                    order.borrow_mut().push("arm");
                }
                Ok(())
            },
        );
        assert!(result.is_ok());
        assert_eq!(*order.borrow(), ["copy", "show", "arm"]);
        let never = std::cell::Cell::new(false);
        let failed: ResultBox<()> = with_copied(
            || Err("copy failed".into()),
            |_: &()| {
                never.set(true);
                Ok(())
            },
        );
        assert!(failed.is_err());
        assert!(!never.get());
    }

    #[test]
    fn recorder_loss_ends_the_pick_with_the_notice_reason() {
        let reason = "Recorder disconnected";
        assert_eq!(
            resolve_link(LinkEvent::Failed(reason.into()), None),
            Err(reason.into())
        );
        assert_eq!(
            resolve_link(LinkEvent::Cancelled, Some(Outcome::Cancelled)),
            Ok(Outcome::Cancelled)
        );
        assert_eq!(
            resolve_link(LinkEvent::Failed("lost".into()), Some(Outcome::Cancelled)),
            Ok(Outcome::Cancelled)
        );
    }

    #[test]
    fn external_cancel_ends_visible_picker_without_error() {
        assert_eq!(
            resolve_link(LinkEvent::Cancelled, None),
            Ok(Outcome::Cancelled)
        );
    }
    #[test]
    fn external_cancel_crossing_confirmation_is_cancelled() {
        let decision = Outcome::Decision(Decision {
            target: Target::Display(1),
            options: Options::default(),
        });
        assert_eq!(
            resolve_link(LinkEvent::Cancelled, Some(decision)),
            Ok(Outcome::Cancelled)
        );
    }

    #[test]
    fn entering_pending_hides_the_overlay_immediately() {
        let hidden = std::cell::Cell::new(false);
        let (pending, started) = begin_pending(Outcome::Cancelled, || hidden.set(true));
        assert!(hidden.get());
        assert_eq!(pending, Some(Outcome::Cancelled));
        assert!(started.is_some());
        assert_eq!(
            pending_timeout(Outcome::Cancelled, std::time::Duration::from_millis(9999)),
            None
        );
        assert_eq!(
            pending_timeout(Outcome::Cancelled, std::time::Duration::from_secs(10)),
            Some(Ok(Outcome::Cancelled))
        );
        let decision = Outcome::Decision(Decision {
            target: Target::Display(1),
            options: Options::default(),
        });
        assert_eq!(
            pending_timeout(decision, std::time::Duration::from_secs(10)),
            Some(Err("The recorder did not respond in time"))
        );
    }

    #[test]
    fn retarget_cannot_change_during_countdown() {
        let d = displays();
        let mut aim = setup(&[], &d);
        let mut link = Fake::default();
        let mut session = Session::new(Options::default());
        drag(
            &mut aim,
            &mut session,
            Pt::new(10, 10),
            Pt::new(300, 300),
            &mut link,
        );
        session.event(&mut aim, Event::Key(Key::Enter), 0, &alive, &mut link);
        assert!(session.counting());
        let sent = link.0.len();
        let modifiers = Modifiers::default();
        aim.event(Event::Down(Pt::new(500, 500), modifiers));
        aim.event(Event::Move(Pt::new(800, 800), modifiers, true));
        aim.event(Event::Up(Pt::new(800, 800), modifiers));
        session.retarget(&aim, &alive, &mut link);
        assert_eq!(link.0.len(), sent);
    }
}

#[cfg(test)]
mod codec_tests {
    use super::*;
    use mdcap_capture::{Display, Window};
    use mdcap_model::recording::FrameRate;

    const DISPLAY: Rect = Rect {
        x: 0,
        y: 0,
        w: 1920,
        h: 1080,
    };

    struct Accepted(Option<Decision>);
    impl RecorderLink for Accepted {
        fn arm(&mut self, _: u64) {}
        fn retarget(&mut self, _: Target) {}
        fn accept(&mut self, decision: &Decision) {
            self.0 = Some(*decision);
        }
        fn cancel(&mut self) {}
    }

    fn hdr_hevc() -> Options {
        Options {
            codec: Codec::Hevc,
            keep_hdr: true,
            countdown: false,
            ..Options::default()
        }
    }

    /// The options the recorder is handed for `mode` on a display that is in HDR mode or not.
    fn recorded(session: &mut Session, window: bool) -> (Options, Vec<bool>) {
        let displays = [Display {
            rect: DISPLAY,
            dpi: 96,
            id: 4,
        }];
        let windows = [Window {
            identity: (77, 5),
            rect: Rect::new(200, 200, 600, 400),
            rounded: None,
            pass_through: None,
        }];
        let mut aim = Aim::new(
            DISPLAY,
            Pt::new(300, 300),
            &windows,
            &displays,
            &Mode::Record,
        );
        let mut link = Accepted(None);
        let probe = |_: usize, pid: u32| Some(u64::from(pid));
        let mut key = |session: &mut Session, aim: &mut Aim<'_>, key| {
            session.event(aim, Event::Key(key), 0, &probe, &mut link);
        };
        if window {
            aim.pick_window();
        } else {
            key(session, &mut aim, Key::Full);
        }
        let offered = vec![session.hdr_offered(&aim)];
        key(session, &mut aim, Key::Enter);
        (link.0.expect("accepted").options, offered)
    }

    #[test]
    fn keep_hdr_is_asked_of_the_recorder_only_where_the_display_has_it() {
        for (displays, window, expected) in [
            (Some(vec![DISPLAY]), false, true),
            (Some(vec![]), false, false),
            // Another display's HDR mode says nothing about this one.
            (Some(vec![Rect::new(1920, 0, 1920, 1080)]), false, false),
            // Not known yet: the recorder reads the display and warns if it is SDR.
            (None, false, true),
            (Some(vec![DISPLAY]), true, false),
            (None, true, false),
        ] {
            let mut session = Session::new(hdr_hevc());
            if let Some(displays) = displays.clone() {
                session.set_hdr_displays(displays);
            }
            let (options, offered) = recorded(&mut session, window);
            let context = format!("{displays:?} window {window}");
            assert_eq!(offered, [expected], "{context}");
            assert_eq!(options.codec, Codec::Hevc, "{context}");
            assert_eq!(options.keep_hdr, expected, "{context}");
            // The saved choice is not changed by a pick that cannot use it.
            assert!(session.options.keep_hdr, "{context}");
        }
    }

    #[test]
    fn a_late_answer_about_the_displays_repaints_once_and_not_in_the_countdown() {
        let mut session = Session::new(Options::default());
        assert!(session.set_hdr_displays(vec![DISPLAY]));
        assert!(!session.set_hdr_displays(vec![DISPLAY]));
        session.phase = Phase::Counting {
            began_ms: 0,
            decision: Decision {
                target: Target::Display(4),
                options: Options::default(),
            },
        };
        assert!(!session.set_hdr_displays(vec![]));
    }

    #[test]
    fn a_saved_codec_and_keep_hdr_load_and_a_change_is_saved() {
        let dir = std::env::temp_dir().join(format!("mdcap-pick-codec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = mdcap_settings::Store::new(&dir);
        // Nothing chosen: H.264 without HDR.
        assert_eq!(load_choices(&store, &dir), Options::default());
        store
            .update(|s| {
                s.recording.codec = Codec::Hevc;
                s.recording.keep_hdr = true;
            })
            .unwrap();
        let loaded = load_choices(&store, &dir);
        assert_eq!((loaded.codec, loaded.keep_hdr), (Codec::Hevc, true));
        // Another choice changed on the bar leaves the codec's records as they are.
        let mut changed = Options {
            frame_rate: FrameRate::Fps120,
            ..loaded
        };
        save_choices(&store, loaded, &changed);
        assert_eq!(load_choices(&store, &dir), changed);
        // Back to H.264, which takes Keep HDR off with it.
        let before = changed;
        changed.codec = Codec::H264;
        changed.keep_hdr = false;
        save_choices(&store, before, &changed);
        assert_eq!(load_choices(&store, &dir), changed);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_hand_edited_h264_with_keep_hdr_still_records() {
        let dir = std::env::temp_dir().join(format!("mdcap-pick-pair-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("settings.txt"),
            "version=1\nrecord_codec=h264\nrecord_hdr=true\n",
        )
        .unwrap();
        let store = mdcap_settings::Store::new(&dir);
        let loaded = load_choices(&store, &dir);
        assert_eq!((loaded.codec, loaded.keep_hdr), (Codec::H264, false));
        let mut hevc = loaded;
        hevc.codec = Codec::Hevc;
        save_choices(&store, loaded, &hevc);
        // Choosing HEVC on the bar must not bring back a Keep HDR the bar showed as off.
        assert_eq!(load_choices(&store, &dir), hevc);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
