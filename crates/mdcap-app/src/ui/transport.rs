//! The clock of a playing recording: its pictures, its sound and the vertical blanks it wakes on.

use super::*;

pub(super) const TICKS_PER_SECOND: f64 = 10_000_000.;

pub(super) const DEFAULT_REFRESH: Duration = Duration::from_nanos(16_666_667);
/// With sound, a play holds its first picture until the device's first reading, but no
/// longer than this; then it runs on the silent clock.
pub(super) const HOLD: Duration = Duration::from_millis(500);

/// A present latency above this is a stall, not the pipeline's depth.
pub(super) const MAX_LEAD: Duration = Duration::from_millis(100);

pub(super) enum EditPlayback {
    Seek(i64),
    Stop,
    Schedule,
}

pub(super) struct Transport {
    pub(super) worker: Option<Worker>,
    pub(super) displayed: Option<Frame>,
    pub(super) queue: VecDeque<Frame>,
    pub(super) play: bool,
    pub(super) seeking: bool,
    pub(super) rebuilding_video: bool,
    pub(super) skipped_span: Option<(i64, i64)>,
    pub(super) pending_seek: Option<i64>,
    pub(super) outstanding: usize,
    pub(super) ended: bool,
    pub(super) duration: i64,
    pub(super) position: i64,
    pub(super) clock: Option<PreviewClock>,
    pub(super) cadence: Option<Cadence>,
    pub(super) next_tick: Option<Instant>,
    pub(super) bounds: (u32, u32),
    pub(super) seek_bounds: (u32, u32),
    pub(super) error: Option<String>,
    pub(super) slider: slider::Slider,
    pub(super) play_pressed: bool,
    /// The recording's sound, when it has a track the preview can play.
    pub(super) sound: Option<Sound>,
    pub(super) sound_error: Option<String>,
    pub(super) last_device: Option<PreviewClock>,
    pub(super) waiting_for_sound: bool,
    /// The measured time from a refresh that drew a picture to its scan-out, once known.
    pub(super) lead: Option<Duration>,
    /// The frame number a refresh's new picture will be presented in, and that refresh's
    /// instant, while its `Presented` report is awaited.
    pub(super) presenting: Option<(u64, Instant)>,
    /// The mapping and refresh last given to the picture worker.
    pub(super) sent: Option<(PreviewClock, Duration)>,
    pub(super) trim: Trim,
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            worker: None,
            displayed: None,
            queue: VecDeque::new(),
            play: false,
            seeking: false,
            rebuilding_video: false,
            skipped_span: None,
            pending_seek: None,
            outstanding: 0,
            ended: false,
            duration: 0,
            position: 0,
            clock: None,
            cadence: None,
            next_tick: None,
            bounds: (0, 0),
            seek_bounds: (0, 0),
            error: None,
            slider: slider::Slider::new(0., 1., 0.),
            play_pressed: false,
            sound: None,
            sound_error: None,
            last_device: None,
            waiting_for_sound: false,
            lead: None,
            presenting: None,
            sent: None,
            trim: Trim::default(),
        }
    }
}

/// The vertical blanks of the monitor the editor is on, as the compositor reports them.
/// While a recording plays, the interface wakes only on these, and only when a picture
/// is due (see [`next_tick`]).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Cadence {
    /// Where the monitor was, in device pixels: the editor reads its rate again when
    /// the window has moved to another one or the display mode changed.
    pub(super) monitor: Option<Monitor>,
    /// One vertical blank. Every `phase + n * period` is another.
    pub(super) phase: Instant,
    pub(super) period: Duration,
    /// The compositor's refresh period when this was read, `None` when it gave none. The
    /// compositor is asked again at every tick; a change here is a display mode change.
    pub(super) compositor: Option<Duration>,
}

/// A monitor by its position and size in device pixels.
pub(super) type Monitor = (i32, i32, u32, u32);

/// A monitor and its own refresh period, when its rate could be read.
pub(super) type Placement = (Monitor, Option<Duration>);

impl Cadence {
    /// The grid for the monitor the editor is on. `monitor` is its position and size in
    /// device pixels and, when its rate was read, that rate in one refresh.
    pub(super) fn read(
        now: Instant,
        monitor: Option<Placement>,
        compositor: Option<(Instant, Duration)>,
    ) -> Self {
        let (location, nominal) = monitor.unzip();
        let nominal = nominal.flatten();
        let (phase, period) = composition_grid(now, nominal, compositor);
        Self {
            monitor: location,
            phase,
            period,
            compositor: compositor.map(|(_, period)| period),
        }
    }

    pub(super) fn stale(self, monitor: Option<Monitor>, compositor: Option<Duration>) -> bool {
        self.monitor != monitor || self.compositor != compositor
    }

    /// The first vertical blank at or after `at`: `at` itself when it is on the grid,
    /// so a picture due at a blank is not shown one refresh late.
    pub(super) fn vblank(self, at: Instant) -> Instant {
        if at <= self.phase {
            return self.phase;
        }
        let since = at.duration_since(self.phase).as_nanos();
        let period = self.period.as_nanos();
        let into = since % period;
        if into == 0 {
            return at;
        }
        // A period is nanoseconds of a refresh, far below 2^64.
        at + Duration::from_nanos((period - into) as u64)
    }
}

/// The grid the editor wakes on: the compositor's own when it agrees with the monitor's
/// rate, else the monitor's rate from now, else the default. The compositor is asked for
/// the whole desktop, so on a monitor it does not time its phase would be wrong.
pub(super) fn composition_grid(
    now: Instant,
    nominal: Option<Duration>,
    compositor: Option<(Instant, Duration)>,
) -> (Instant, Duration) {
    if let Some((phase, period)) = compositor.filter(|(_, period)| !period.is_zero())
        && nominal.is_none_or(|nominal| period.abs_diff(nominal) < Duration::from_micros(500))
    {
        return (phase, period);
    }
    (now, nominal.unwrap_or(DEFAULT_REFRESH))
}

/// One reading of the present latency folded into the running one: from the refresh at
/// `tick` to the blank after the one following the present that returned at `presented`.
pub(super) fn measure_lead(
    lead: Option<Duration>,
    cadence: Cadence,
    tick: Instant,
    presented: Instant,
) -> Duration {
    let seen = cadence.vblank(presented) + cadence.period;
    let sample = seen.saturating_duration_since(tick).min(MAX_LEAD);
    lead.map_or(sample, |lead| (lead * 3 + sample) / 4)
}

/// When to wake for the picture due at `due` (the end of the recording when none is
/// queued): the first vertical blank at or after it, so 30 pictures a second on a 144 Hz
/// display wake about 30 times a second, and never before `now`.
pub(super) fn next_tick(now: Instant, cadence: Cadence, due: Instant) -> Instant {
    cadence.vblank(due.max(now)).max(now)
}

impl Transport {
    /// Has the pictures made for the box `preview`, and the first one asked for.
    pub(super) fn dimensions(&mut self, cx: &mut Cx<'_, Msg>, preview: Rect) {
        let bounds = device_bounds(preview, cx.scale());
        if !self.resize(bounds, cx.now()) {
            return;
        }
        self.schedule(cx);
        cx.request_redraw_all();
    }

    pub(super) fn resize(&mut self, bounds: (u32, u32), now: Instant) -> bool {
        if self.bounds == bounds {
            return false;
        }
        self.bounds = bounds;
        self.queue.clear();
        // Rebuild from the current time so pictures prefetched at the old size
        // are decoded again. An in-flight seek applies the latest size on reply.
        if !self.seeking {
            if self.clock.is_some() || self.displayed.is_some() {
                self.rebuild_video(now);
            } else {
                self.request_seek(self.position);
            }
        }
        true
    }

    pub(super) fn resize_target(&self, now: Instant) -> i64 {
        if let Some(clock) = self.clock {
            self.seek_target(clock.shown(now))
        } else {
            self.displayed
                .as_ref()
                .map_or(self.position, |frame| frame.pts)
        }
    }

    pub(super) fn rebuild_video(&mut self, now: Instant) {
        // Geometry changes replace only the video generation. The playback
        // clock keeps running and will still stop at the exclusive out point.
        self.request_video_seek(self.resize_target(now), true);
    }

    pub(super) fn request_video_seek(&mut self, target: i64, rebuilding: bool) {
        let Some(worker) = &self.worker else { return };
        worker.request(Action::Seek(target), self.bounds);
        self.seek_bounds = self.bounds;
        self.queue.clear();
        self.ended = false;
        self.seeking = true;
        self.rebuilding_video = rebuilding;
        self.pending_seek = None;
        self.outstanding = 0;
        self.error = None;
    }

    pub(super) fn seek(&mut self, cx: &mut Cx<'_, Msg>, target: i64) {
        if self.worker.is_none() {
            return;
        }
        self.stop_clock(cx, false);
        self.request_seek(target);
        cx.request_redraw_all();
    }

    pub(super) fn request_seek(&mut self, target: i64) {
        self.position = self.seek_target(target);
        if let Some(frame) = &self.displayed
            && !self.accepts_picture(frame.pts)
        {
            self.displayed = None;
        }
        self.request_video_seek(self.position, false);
    }

    pub(super) fn resubmit_seek(&mut self, cx: &mut Cx<'_, Msg>) {
        self.resubmit_video_seek(cx.now());
        self.schedule(cx);
        cx.request_redraw_all();
    }

    pub(super) fn resubmit_video_seek(&mut self, now: Instant) {
        if let Some(target) = self.pending_seek.take() {
            self.request_seek(target);
        } else if self.rebuilding_video {
            self.rebuild_video(now);
        } else {
            self.request_seek(self.position);
        }
    }

    pub(super) fn seek_thumb(&mut self, cx: &mut Cx<'_, Msg>) {
        let target = (f64::from(self.slider.fraction()) * self.duration as f64).round() as i64;
        self.seek_latest(cx, target);
    }

    /// A seek that follows a drag or a key held down: it does not cancel the seek in
    /// flight, which still shows its picture, and only the latest target goes out once that
    /// has answered.
    pub(super) fn seek_latest(&mut self, cx: &mut Cx<'_, Msg>, target: i64) {
        if self.seeking && !self.rebuilding_video {
            self.pending_seek = Some(self.seek_target(target));
        } else {
            self.seek(cx, target);
        }
    }

    /// The outer edges of the trim: where playback starts and stops, and the range the
    /// preview sound (R24) is muted outside. Pieces cut from the middle are jumped over
    /// ([`Trim::resume_at`]); the export reads the kept pieces.
    pub(super) fn kept(&self) -> Range {
        self.trim.range()
    }

    pub(super) fn seek_target(&self, target: i64) -> i64 {
        let kept = self.kept();
        if self.play && kept.end > kept.start {
            let target = target.clamp(kept.start, kept.end - 1);
            self.trim.resume_at(target).unwrap_or(target)
        } else {
            target.clamp(0, self.duration)
        }
    }

    pub(super) fn accepts_picture(&self, pts: i64) -> bool {
        !self.play || self.trim.keeps(pts)
    }

    /// Where the kept piece playing at `t` ends: playback is timed to stop or jump there.
    pub(super) fn piece_end(&self, t: i64) -> i64 {
        self.trim
            .kept()
            .iter()
            .find(|piece| piece.end > t)
            .map_or(self.kept().end, |piece| piece.end)
    }

    /// The picture a key acts on: the one on screen, or the target of the seek on its way,
    /// so quick presses of an arrow key add up.
    pub(super) fn current_pts(&self) -> i64 {
        self.pending_seek.unwrap_or_else(|| {
            if self.seeking && !self.rebuilding_video {
                self.position
            } else {
                self.displayed
                    .as_ref()
                    .map_or(self.position, |frame| frame.pts)
            }
        })
    }

    /// A seek has been answered. Gives the target a drag held back for that moment,
    /// which goes out next, or `None` when the clock should simply resume.
    pub(super) fn answered(&mut self) -> Option<i64> {
        self.seeking = false;
        self.rebuilding_video = false;
        self.pending_seek.take()
    }

    pub(super) fn seek_answer(&mut self, frame: &Frame) {
        // The requested time may be inside this picture's span or precede the
        // first decoded picture (a late track start or damaged GOP).
        self.position = self.position.max(frame.pts).clamp(0, self.duration);
    }

    pub(super) fn show(&mut self, frame: Frame) {
        if let Some(span) = frame.skipped_span {
            self.skipped_span = Some(span);
        }
        if !self.slider.dragging() && self.duration > 0 {
            self.slider
                .set((frame.pts as f64 / self.duration as f64) as f32);
        }
        self.displayed = Some(frame);
    }

    /// The present latency video leads by: measured, or two refreshes until it is; zero
    /// without sound (see [`PreviewClock`]).
    pub(super) fn lead(&self) -> Duration {
        if self.sound.is_none() {
            return Duration::ZERO;
        }
        self.lead.unwrap_or_else(|| {
            2 * self
                .cadence
                .map_or(DEFAULT_REFRESH, |cadence| cadence.period)
        })
    }

    /// Moves the clock toward the sound device's newest reading for this play, when there
    /// is one ([`PreviewClock::follow`]: no judder, never back), with the current lead.
    /// Without one the clock runs on as it is: held at play until the device speaks, then
    /// from play or from the device's last reading after a failure.
    pub(super) fn sync_clock(&mut self, now: Instant) {
        let Some(clock) = self.clock else { return };
        let mut next = PreviewClock {
            lead: self.lead(),
            ..clock
        };
        if let Some(device) = self.sound.as_ref().and_then(Sound::clock)
            && self.last_device != Some(device)
        {
            next = next.follow(device, now, self.waiting_for_sound);
            self.last_device = Some(device);
            self.waiting_for_sound = false;
        }
        self.clock = Some(next);
    }

    /// The device's first reading of a play is out: the next tick is planned on it.
    pub(super) fn sound_heard(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.clock.is_some() {
            self.schedule(cx);
        }
    }

    /// A device may report failure or recovery just as the user seeks elsewhere.
    pub(super) fn sound_status(
        &mut self,
        generation: Option<u64>,
        result: Result<(), String>,
    ) -> bool {
        if generation.is_some_and(|g| !self.sound.as_ref().is_some_and(|s| s.is_current(g))) {
            return false;
        }
        self.sound_error = result
            .err()
            .map(|error| format!("Preview sound unavailable. {error}"));
        true
    }

    /// Half a refresh: a picture due this close after a tick is shown at that tick.
    pub(super) fn half_refresh(&self) -> Duration {
        if self.sound.is_some() {
            self.cadence
                .map_or(DEFAULT_REFRESH, |cadence| cadence.period)
                / 2
        } else {
            Duration::ZERO
        }
    }

    /// A present ended. The first one that shows the picture a refresh chose measures the
    /// lead: from that refresh to the blank after the one following the present (the
    /// compositor takes the window's pixels at a blank and shows them at the next).
    pub(super) fn presented(&mut self, report: &Presented) {
        let Some((frame, tick)) = self.presenting else {
            return;
        };
        if report.frame < frame {
            return;
        }
        self.presenting = None;
        let Some(cadence) = self.cadence.filter(|_| report.ok && report.on_screen) else {
            return;
        };
        self.lead = Some(measure_lead(self.lead, cadence, tick, report.at));
    }

    pub(super) fn media_time_now(&self, now: Instant) -> i64 {
        self.clock
            .map_or(self.position, |clock| clock.media_time_now(now))
            .clamp(0, self.duration)
    }

    pub(super) fn heard_position(&self, now: Instant) -> i64 {
        self.sound
            .as_ref()
            .and_then(Sound::clock)
            .map_or_else(
                || self.media_time_now(now),
                |clock| clock.media_time_now(now),
            )
            .clamp(0, self.duration)
    }

    pub(super) fn pause_position(&self, now: Instant) -> i64 {
        if (self.seeking && !self.rebuilding_video) || self.clock.is_none() {
            self.pending_seek.unwrap_or(self.position)
        } else if self.sound.is_some() {
            self.heard_position(now).min(self.kept().end)
        } else {
            self.current_pts().clamp(0, self.duration)
        }
    }

    /// Re-prime a running audio preview without disturbing the picture decoder. The
    /// displayed picture can lead what was heard, so a new in point can be ahead of
    /// the audio. The new range's envelope supplies silence until that in point.
    pub(super) fn edit_playback(&mut self, now: Instant) -> EditPlayback {
        let kept = self.kept();
        if let (Some(sound), Some(clock)) = (&self.sound, self.clock) {
            let heard = self.heard_position(now);
            if heard >= kept.end {
                self.position = kept.end;
                self.play = false;
                return EditPlayback::Stop;
            }
            // A cut can move the in point past the picture on screen, or take away the piece
            // that is playing: go there rather than wait through silence. A new in point
            // between the sound and the picture (the picture leads it) is left to the
            // envelope below.
            if self.current_pts() < kept.start {
                return EditPlayback::Seek(kept.start);
            }
            if let Some(next) = self.trim.resume_at(heard) {
                return EditPlayback::Seek(next);
            }
            let started = if self.waiting_for_sound {
                clock.started.max(now)
            } else {
                now
            };
            sound.reprime(
                PreviewClock {
                    pts: heard,
                    started,
                    ..clock
                },
                kept,
            );
            self.last_device = None;
        } else if !kept.contains(self.current_pts()) {
            return EditPlayback::Seek(kept.start);
        } else if let Some(next) = self.trim.resume_at(self.current_pts()) {
            return EditPlayback::Seek(next);
        }
        EditPlayback::Schedule
    }

    pub(super) fn toggle(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.worker.is_none() {
            return;
        }
        if self.play {
            self.pause(cx);
        } else {
            self.play = true;
            // From outside the kept range (before the in point, or at the out point where a
            // play stopped) playback starts at the in point. From inside, it goes on from
            // where it is.
            let kept = self.kept();
            let inside = kept.contains(self.position);
            let excluded = self
                .displayed
                .as_ref()
                .is_some_and(|frame| !self.accepts_picture(frame.pts));
            if !inside || excluded || self.error.is_some() {
                self.seek(cx, if inside { self.position } else { kept.start });
            } else {
                self.start_clock(cx);
            }
        }
        cx.request_redraw_all();
    }

    pub(super) fn pause(&mut self, cx: &mut Cx<'_, Msg>) {
        self.pause_at(cx.now(), true);
        cx.cancel_timer(PRESENT);
    }

    pub(super) fn pause_at(&mut self, now: Instant, fade: bool) {
        if self.play && (!self.seeking || self.rebuilding_video) {
            self.position = self.pause_position(now);
        }
        self.play = false;
        self.clear_clock(fade);
    }

    pub(super) fn stop_clock(&mut self, cx: &mut Cx<'_, Msg>, fade: bool) {
        self.clear_clock(fade);
        cx.cancel_timer(PRESENT);
    }

    pub(super) fn clear_clock(&mut self, fade: bool) {
        self.clock = None;
        self.next_tick = None;
        self.cadence = None;
        self.presenting = None;
        self.sent = None;
        self.last_device = None;
        self.waiting_for_sound = false;
        if let Some(sound) = &self.sound {
            sound.pause(fade);
        }
        if let Some(worker) = &self.worker {
            worker.set_clock(None);
        }
    }

    pub(super) fn start_clock(&mut self, cx: &mut Cx<'_, Msg>) {
        if !self.play || self.seeking || self.slider.dragging() || self.displayed.is_none() {
            return;
        }
        if self.clock.is_none() {
            // With sound the first picture is held until the device's first reading
            // (`sync_clock`), so the picture does not run ahead while the device starts.
            let hold = if self.sound.is_some() {
                HOLD
            } else {
                Duration::ZERO
            };
            let clock = PreviewClock {
                started: cx.now() + hold,
                pts: self.position,
                lead: self.lead(),
            };
            self.clock = Some(clock);
            if let Some(sound) = &self.sound {
                self.waiting_for_sound = true;
                sound.play(clock, self.kept());
            }
        }
        self.refill();
        self.schedule(cx);
    }

    pub(super) fn refill(&mut self) {
        // Credits cover queued and outstanding pictures together.
        if self.clock.is_some()
            && !self.seeking
            && !self.ended
            && let Some(worker) = &self.worker
        {
            self.outstanding +=
                worker.prefetch(QUEUE_DEPTH.saturating_sub(self.queue.len() + self.outstanding));
        }
    }

    pub(super) fn refresh(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.next_tick.take().is_none() {
            return;
        }
        let now = cx.now();
        self.sync_clock(now);
        let reached = self.media_time_now(now);
        let end = self.kept().end;
        let shown = self.clock.map_or(self.position, |clock| {
            clock.shown(now + self.half_refresh())
        });
        // Nothing at or after the end of the piece playing is shown, so the last picture
        // before a cut is not passed over with the cut pictures due in the same tick. In a
        // cut piece only pictures before it are shown: the seek below brings the next
        // piece's first picture, and a later one shown now would step back.
        let (play, trim) = (self.play, &self.trim);
        let hole_start = (play && trim.resume_at(reached).is_some())
            .then(|| {
                trim.kept()
                    .iter()
                    .take_while(|piece| piece.end <= reached)
                    .last()
                    .map(|piece| piece.end)
            })
            .flatten();
        let limit = hole_start.unwrap_or_else(|| self.piece_end(reached));
        let wanted = shown.min(limit.saturating_sub(1));
        let due = latest_kept_due(
            &mut self.queue,
            wanted,
            |frame| frame.pts,
            |pts| !play || trim.keeps(pts),
        );
        if let Some(frame) = due {
            self.show(frame);
            let (w, h) = cx.size();
            let top = shell::TITLE_H + shell::BAR_H;
            cx.request_redraw(Rect::new(0., top, w, h - top));
            if self.sound.is_some() {
                self.presenting = Some((cx.next_frame(), now));
            }
        }
        if reached >= end {
            // Playback stops at the out point, on its last kept picture.
            self.position = end;
            self.play = false;
            self.stop_clock(cx, false);
            cx.request_redraw_all();
        } else if let Some(next) = self.trim.resume_at(reached) {
            // A piece cut from the middle is jumped over to the next kept piece.
            self.seek(cx, next);
        } else {
            self.refill();
            self.schedule(cx);
        }
    }

    /// The monitor the editor is on, by position and size in device pixels. Cheap enough
    /// to ask at every tick, unlike its rate.
    pub(super) fn monitor(cx: &Cx<'_, Msg>) -> Option<Monitor> {
        cx.window().current_monitor().map(|monitor| {
            let position = monitor.position();
            let size = monitor.size();
            (position.x, position.y, size.width, size.height)
        })
    }

    pub(super) fn schedule(&mut self, cx: &mut Cx<'_, Msg>) {
        let now = cx.now();
        self.sync_clock(now);
        let Some(clock) = self.clock else { return };
        let compositor = composition_timing();
        let period = compositor.map(|(_, period)| period);
        let monitor = Self::monitor(cx);
        if self
            .cadence
            .is_none_or(|cadence| cadence.stale(monitor, period))
        {
            // The monitor's rate is the dearer read, so it is made only here: when
            // playback starts, the window has moved to another monitor, or the display
            // mode changed (which shows in the compositor's period).
            let rate = cx
                .window()
                .current_monitor()
                .and_then(|monitor| monitor.refresh_rate_millihertz())
                .filter(|rate| *rate >= 1000)
                .map(|rate| Duration::from_secs_f64(1000. / f64::from(rate)));
            self.cadence = Some(Cadence::read(now, monitor.map(|at| (at, rate)), compositor));
        }
        let cadence = self.cadence.expect("the cadence was just read");
        // The worker reads the mapping this uses: given again when it or the refresh moved.
        let given = Some((clock, cadence.period));
        if self.sent != given
            && let Some(worker) = &self.worker
        {
            worker.set_clock(given);
            self.sent = given;
        }
        // The stop is when the out point (or the end of the playing piece, before a cut) is
        // heard, not `lead` before it.
        let end = self.piece_end(clock.media_time_now(now).clamp(0, self.duration));
        let stop = clock.at(end);
        let half = self.half_refresh();
        let due = self
            .queue
            .front()
            .filter(|frame| frame.pts < end)
            .map_or(stop, |frame| {
                let due = clock.due(frame.pts);
                due.checked_sub(half).unwrap_or(due)
            });
        let next = next_tick(now, cadence, due.min(stop));
        if self.next_tick != Some(next) {
            self.next_tick = Some(next);
            cx.timer_at(PRESENT, next);
        }
    }
}
