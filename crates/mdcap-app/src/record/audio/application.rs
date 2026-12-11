//! Application sound: one process tree's loopback on the recorder's active timeline.
//!
//! The track is driven by the clock, not by the capture. [`AppTrack`] turns each packet's
//! QPC stamp into a position on the active timeline and hands it to
//! [`mdcap_dsp::SampleTimeline`]; on every wake it also moves the timeline's floor to
//! `now - window`, which writes silence wherever no sound was placed. Nothing the target
//! does is an error here: an exit, a stall, stale, overlapping or stampless packets, a
//! failed activation or a missing supervisor all end as silence on the same timeline, with
//! the reason in the capture's state. The only failures are the AAC encoder's and a
//! recorder that went away.

use super::*;
use mdcap_audio::{
    ApplicationLoopback, ApplicationPhase, ApplicationState, ApplicationStatus, PROCESS_WINDOW,
    PROCESS_WINDOW_MIN, application_unavailable,
};
use mdcap_dsp::{Pushed, SampleTimeline};
use mdcap_model::recording::{
    APPLICATION_SOUND_INTERRUPTED, APPLICATION_SOUND_LATE, APPLICATION_SOUND_PENDING,
    APPLICATION_SOUND_UNTIMED, ApplicationIdentity,
};

/// Chooses a region's application when capture starts.
pub(in super::super) type Choice = Box<dyn FnOnce() -> Result<ApplicationIdentity, String> + Send>;

/// The worker wakes at least this often to keep silence flowing.
const TICK: Duration = Duration::from_millis(20);
/// How often a paused worker empties the capture ring.
const PAUSED_TICK: Duration = Duration::from_millis(100);
/// The furthest a loopback stamp may lead the packet's delivery, 100 ns. An endpoint
/// stamps a packet with the time its sound reaches the output, which is at most its buffer
/// later: 10 to 25 ms was measured, and 210 ms is the largest buffer accepted from the
/// virtual device. The same on every machine, whatever window a device reports.
const MAX_STAMP_LEAD: i64 = 2_100_000;
/// How much sound delivered during a pause is kept, by its stamps, 100 ns. The resume
/// point is read before the capture is refreshed and before this worker hears of it, and
/// stamps lead delivery, so sound that belongs after the resume arrives while still
/// paused. Five seconds of 48 kHz stereo is at most 1.9 MB. A resume that reaches the
/// worker later than this loses the oldest sound after its resume point, and that loss
/// is counted.
const PAUSE_BACKLOG: i64 = 50_000_000;

/// The stamped end of a packet, 100 ns, if its stamp is usable at all.
fn stamped_end(packet: &mdcap_audio::Packet) -> Option<i64> {
    let stamp = i64::try_from(packet.qpc?).ok()?;
    Some(stamp + i64::from(packet.frames) * 10_000_000 / i64::from(RATE))
}

fn hns(duration: Duration) -> i64 {
    (duration.as_nanos() / 100) as i64
}

/// The recorder's view of an application capture: its state and what the worker found.
pub(in super::super) struct ApplicationAudio {
    state: ApplicationState,
    /// Sound arrived that could not be placed for lack of usable stamps.
    untimed: Arc<AtomicBool>,
    /// The last sound before Stop may not have been read from Windows.
    tail_lost: Arc<AtomicBool>,
    /// Whether the capture was running when the common gate opened. `None` before it.
    gate: Option<bool>,
    ended: AtomicBool,
}

impl ApplicationAudio {
    pub(super) fn open_gate(&mut self) -> bool {
        let capturing = self.capturing();
        self.gate = Some(capturing);
        capturing
    }

    pub(super) fn end(&self) {
        self.ended.store(true, Ordering::Release);
    }

    pub(super) fn capturing(&self) -> bool {
        self.state.status().phase == ApplicationPhase::Capturing
    }

    pub(super) fn name(&self) -> Option<String> {
        self.state.status().name
    }

    pub(super) fn warning(&self) -> Option<String> {
        application_warning(
            &self.state.status(),
            self.gate,
            self.untimed.load(Ordering::Acquire),
            self.tail_lost.load(Ordering::Acquire),
            self.ended.load(Ordering::Acquire),
        )
    }
}

/// Why application sound is missing or incomplete, as a function of the state alone.
/// A terminal state wins over everything and is reported before the gate too.
fn application_warning(
    status: &ApplicationStatus,
    gate: Option<bool>,
    untimed: bool,
    tail_lost: bool,
    ended: bool,
) -> Option<String> {
    match (&status.phase, gate) {
        (ApplicationPhase::Silent(reason), _) => Some(reason.clone()),
        (_, None) => None,
        // Capture is being retried: the reason says so until it runs again. A take that
        // ends like this was interrupted; nothing is being retried any more.
        (ApplicationPhase::Interrupted(_), Some(_)) if ended => {
            Some(APPLICATION_SOUND_INTERRUPTED.into())
        }
        (ApplicationPhase::Interrupted(reason), Some(_)) => Some(reason.clone()),
        (ApplicationPhase::Opening, Some(_)) if ended => Some(application_unavailable(
            "it did not open during the recording",
        )),
        (ApplicationPhase::Opening, Some(_)) => Some(APPLICATION_SOUND_PENDING.into()),
        (ApplicationPhase::Capturing, Some(_)) if tail_lost => Some(application_unavailable(
            "capture did not stop in time; the end may be silent",
        )),
        (ApplicationPhase::Capturing, Some(_)) if untimed => Some(APPLICATION_SOUND_UNTIMED.into()),
        (ApplicationPhase::Capturing, Some(_)) if status.interruptions > 0 => {
            Some(APPLICATION_SOUND_INTERRUPTED.into())
        }
        (ApplicationPhase::Capturing, Some(false)) => Some(APPLICATION_SOUND_LATE.into()),
        (ApplicationPhase::Capturing, Some(true)) => None,
    }
}

/// The last sound before Stop may be missing when either drain gave up while the capture
/// was running: the worker's wait for the ring to close, or the supervisor's own drain.
fn tail_lost(ring_closed_in_time: bool, supervisor_timed_out: bool, capturing: bool) -> bool {
    capturing && (!ring_closed_in_time || supervisor_timed_out)
}

/// Application packets on the recorder's active timeline.
pub(super) struct AppTrack {
    timeline: SampleTimeline,
    /// QPC at which output sample 0 is due. Moves at each resume, which cuts the pause out.
    origin: i64,
    /// The gate or the last resume: sound stamped before it is not part of the take.
    epoch: i64,
    /// How long after its stamp a packet can still arrive, 100 ns.
    window: i64,
    /// Start of the current one-second tally, and the placed and dropped frame counts
    /// when it began.
    tally: (i64, u64, u64),
    /// Frames stamped before the epoch that arrived after its delivery window had passed.
    stale_before_epoch: u64,
    untimed: bool,
    /// Shortest and longest delay from a packet's stamped end to its processing, 100 ns.
    delay: Option<(i64, i64)>,
    before_epoch: u64,
    bad_stamps: u64,
    /// Packets delivered during a pause, with their arrival time.
    backlog: VecDeque<(i64, Entry)>,
    /// The latest stamped end among packets pruned from the backlog in this pause.
    pruned_until: i64,
    /// Frames stamped after a resume point that the backlog had already let go.
    lost_at_resume: u64,
}

impl AppTrack {
    pub(super) fn new(gate: i64) -> Self {
        Self {
            timeline: SampleTimeline::new(CHANNELS, RATE),
            origin: gate,
            epoch: gate,
            window: hns(PROCESS_WINDOW),
            tally: (gate, 0, 0),
            stale_before_epoch: 0,
            untimed: false,
            delay: None,
            before_epoch: 0,
            bad_stamps: 0,
            backlog: VecDeque::new(),
            pruned_until: i64::MIN,
            lost_at_resume: 0,
        }
    }

    /// Samples written so far.
    pub(super) fn position(&self) -> u64 {
        self.timeline.position()
    }

    /// The sample position of a QPC time on the active timeline (negative before the gate).
    fn position_at(&self, qpc: i64) -> i64 {
        (i128::from(qpc - self.origin) * i128::from(RATE)).div_euclid(10_000_000) as i64
    }

    /// QPC at which `sample` is due.
    pub(super) fn due(&self, sample: u64) -> i64 {
        self.origin + mdcap_mux::movie::to_100ns(sample, RATE)
    }

    #[cfg(test)]
    fn window(&self) -> i64 {
        self.window
    }

    /// How far behind now the track is written when no sound arrives. A boundary waits
    /// the same time, so sound that idle silence would still have admitted is not cut.
    pub(super) fn lag(&self) -> i64 {
        self.window.max(IDLE)
    }

    /// QPC at which everything stamped before the boundary `end` has had its time to
    /// arrive.
    pub(super) fn settled(&self, end: u64) -> i64 {
        self.due(end) + self.lag()
    }

    /// Frames placed, and frames that arrived and could not be: stale, overlapping or
    /// without a usable stamp. Sound from before the gate or from a pause is not counted
    /// unless it arrives after that sound's delivery window.
    fn counts(&self) -> (u64, u64) {
        let stats = self.timeline.stats();
        (
            stats.placed_frames,
            stats.trimmed_frames
                + stats.unplaceable_frames
                + self.stale_before_epoch
                + self.lost_at_resume,
        )
    }

    /// Once a second: if more sound was dropped than placed, and at least a quarter of a
    /// second of it, the track is mostly silence while the application plays and the
    /// recording says so. The next second decides again, so one late packet in a quiet
    /// second raises nothing and a stream that recovers stops raising it.
    fn tally(&mut self, now: i64) {
        let (since, placed, dropped) = self.tally;
        if now - since < UNUSABLE_STAMPS_TIMEOUT {
            return;
        }
        let (placed_now, dropped_now) = self.counts();
        let (placed, dropped) = (placed_now - placed, dropped_now - dropped);
        self.untimed = dropped > placed && dropped >= u64::from(RATE) / 4;
        self.tally = (now, placed_now, dropped_now);
    }

    pub(super) fn untimed(&self) -> bool {
        self.untimed
    }

    /// The whole AAC block at or after both the request and the sound already written.
    pub(super) fn boundary(&self, requested: u64) -> u64 {
        requested
            .max(self.position())
            .next_multiple_of(AAC_BLOCK as u64)
    }

    /// Places what the capture delivered. Output never passes `limit`.
    pub(super) fn captured(
        &mut self,
        entries: Vec<Entry>,
        now: i64,
        limit: u64,
        sink: &mut PcmSink<'_>,
    ) -> Result<(), Reason> {
        for entry in entries {
            let packet = match entry {
                Entry::Packet(packet) => packet,
                Entry::DeliveryLatency(window) => {
                    self.window = hns(window.clamp(PROCESS_WINDOW_MIN, PROCESS_WINDOW));
                    continue;
                }
                // Device positions and the system path's segments play no part here.
                Entry::Break(_) | Entry::Endpoint { .. } => continue,
            };
            let frames = packet.samples.len() / CHANNELS;
            let length = frames as i64 * 10_000_000 / i64::from(RATE);
            // A stamp may lead its delivery by the endpoint's buffer. Further in the
            // future it is not this packet's time, and the packet counts as stampless.
            let stamp = packet
                .qpc
                .and_then(|stamp| i64::try_from(stamp).ok())
                .filter(|&stamp| stamp <= now + MAX_STAMP_LEAD);
            self.bad_stamps += u64::from(packet.qpc.is_some() && stamp.is_none());
            let (target, skip) = match stamp {
                Some(stamp) if stamp + length <= self.epoch => {
                    // Played before the gate or during the pause. Long after either, a
                    // stamp this old (zero, for one) is not that sound any more.
                    self.before_epoch += frames as u64;
                    if now > self.epoch + self.lag() {
                        self.stale_before_epoch += frames as u64;
                    }
                    continue;
                }
                Some(stamp) => {
                    let delay = now - stamp - length;
                    self.delay = Some(
                        self.delay
                            .map_or((delay, delay), |(lo, hi)| (lo.min(delay), hi.max(delay))),
                    );
                    let start = stamp.max(self.epoch);
                    let skip = ((i128::from(start - stamp) * i128::from(RATE) + 9_999_999)
                        / 10_000_000) as usize;
                    (Some(self.position_at(start)), skip.min(frames))
                }
                None => (None, 0),
            };
            let samples = &packet.samples[skip * CHANNELS..];
            let _: Pushed = self.timeline.push(target, samples, limit, sink)?;
        }
        self.tally(now);
        Ok(())
    }

    /// Writes silence up to what the delivery window has passed. The clock alone decides
    /// this, so it holds whatever the capture delivers or fails to deliver.
    pub(super) fn idle(
        &mut self,
        now: i64,
        limit: u64,
        sink: &mut PcmSink<'_>,
    ) -> Result<(), Reason> {
        let floor = self.position_at(now - self.lag());
        self.timeline.advance(floor, limit, sink)
    }

    /// Ends the active span at exactly `end` samples.
    pub(super) fn seal(&mut self, end: u64, sink: &mut PcmSink<'_>) -> Result<(), Reason> {
        self.timeline.seal(end, sink)?;
        if self.position() != end {
            return Err(diagnostic(
                "fill AAC boundary",
                format!("Expected {end} samples, produced {}", self.position()),
            ));
        }
        Ok(())
    }

    /// Keeps what the capture delivers during a pause while its stamps are within
    /// [`PAUSE_BACKLOG`] of now. Most of it is the pause's own sound and is dropped at the
    /// resume; the last of it can be stamped after the resume point and then belongs to
    /// the take. What is pruned is remembered by its latest stamp, so a resume point that
    /// turns out to lie before it knows what it lost.
    pub(super) fn hold(&mut self, entries: Vec<Entry>, now: i64) {
        self.backlog
            .extend(entries.into_iter().map(|entry| (now, entry)));
        while let Some((arrived, entry)) = self.backlog.front() {
            // A packet without a usable stamp is kept by its arrival instead.
            let end = match entry {
                Entry::Packet(packet) => stamped_end(packet).unwrap_or(*arrived),
                _ => *arrived,
            };
            if now - end <= PAUSE_BACKLOG {
                break;
            }
            self.pruned_until = self.pruned_until.max(end);
            self.backlog.pop_front();
        }
    }

    /// Continues at the sealed cut: that sample is now due at `at` (or at its old due time
    /// if that is later), and sound stamped earlier belongs to the pause. Returns the
    /// packets held during the pause that reach past `at`, to be placed first.
    #[must_use]
    pub(super) fn resume(&mut self, at: i64) -> Vec<Entry> {
        let cut = self.position();
        let at = at.max(self.due(cut));
        self.origin = at - mdcap_mux::movie::to_100ns(cut, RATE);
        self.epoch = at;
        self.timeline.cut();
        let (placed, dropped) = self.counts();
        self.tally = (at, placed, dropped);
        // Sound stamped after the resume point that the backlog no longer holds is a
        // hole in the take. It counts as dropped, after the tally was reset, so the
        // first second after the resume weighs it.
        let lost = std::mem::replace(&mut self.pruned_until, i64::MIN).saturating_sub(at);
        if lost > 0 {
            self.lost_at_resume += (i128::from(lost) * i128::from(RATE) / 10_000_000) as u64;
        }
        std::mem::take(&mut self.backlog)
            .into_iter()
            .map(|(_, entry)| entry)
            .filter(|entry| match entry {
                // The pause's own sound, and stampless sound that nothing could place,
                // go here, so they do not count as sound the take lost.
                Entry::Packet(packet) => stamped_end(packet).is_some_and(|end| end > at),
                _ => true,
            })
            .collect()
    }

    pub(super) fn summary(&self) -> String {
        let ms = |hns: i64| hns as f64 / 10_000.0;
        let (lo, hi) = self.delay.unwrap_or_default();
        let stats = self.timeline.stats();
        format!(
            "application sound delivered {:+.1} to {:+.1} ms after the stamped packet end, \
             window {:.0} ms; {} frames placed, {} holes ({} frames){}, {} frames trimmed, \
             {} stampless frames dropped, {} bad stamps, {} jitter holds released, \
             {} forced decisions, {} frames before the gate or a resume, {:+.1} ppm slew",
            ms(lo),
            ms(hi),
            ms(self.window),
            stats.placed_frames,
            stats.gaps,
            stats.gap_frames,
            self.timeline
                .gaps()
                .iter()
                .map(|&(at, frames)| format!(
                    " [{:.3} s: {:.1} ms]",
                    at as f64 / f64::from(RATE),
                    frames as f64 * 1_000.0 / f64::from(RATE)
                ))
                .collect::<String>(),
            stats.trimmed_frames,
            stats.unplaceable_frames,
            self.bad_stamps,
            stats.refuted,
            stats.forced,
            self.before_epoch,
            self.timeline.slew_ppm(),
        )
    }
}

/// Starts the application sound worker. `open` runs on the worker and cannot fail: a
/// capture that could not start is a silent source that says why.
pub(super) fn begin(
    clock: Clock,
    open: impl FnOnce() -> ApplicationLoopback + Send + 'static,
) -> Result<AudioSetup, Reason> {
    let started = Instant::now();
    let (ready, setup) = mpsc::sync_channel(1);
    let (gate, start) = mpsc::channel::<VideoGate>();
    let (control, commands) = mpsc::channel();
    let (send, packets) = mpsc::sync_channel(PACKET_QUEUE);
    thread::Builder::new()
        .name("mdcap-record-audio".into())
        .spawn(move || {
            let capture = open();
            let result = (|| {
                let encoder = AacEncoder::new().map_err(|e| diagnostic("prepare AAC", e))?;
                let status =
                    capture.wait_settled(FIRST_OPEN_WAIT.saturating_sub(started.elapsed()));
                eprintln!(
                    "record: AAC ready, application sound {:?} after {} ms",
                    status.phase,
                    started.elapsed().as_millis()
                );
                let untimed = Arc::new(AtomicBool::new(false));
                let tail_lost = Arc::new(AtomicBool::new(false));
                let prepared = PreparedAudio {
                    config: encoder.audio_specific_config().to_vec(),
                    level: capture.level(),
                    ring: capture.ring(),
                    device_changed: Arc::default(),
                    available: Arc::default(),
                    opened: Arc::default(),
                    application: Some(ApplicationAudio {
                        state: capture.state(),
                        untimed: untimed.clone(),
                        tail_lost: tail_lost.clone(),
                        gate: None,
                        ended: AtomicBool::new(false),
                    }),
                };
                if ready.send(Ok(prepared)).is_err() {
                    return Ok(());
                }
                // The bounded capture ring stages sound while video opens its gate.
                let Ok((gate, _)) = start.recv() else {
                    return Ok(());
                };
                Worker {
                    clock,
                    capture: &capture,
                    ring: capture.ring(),
                    closed: false,
                    track: AppTrack::new(gate),
                    encoder,
                    send: &send,
                    untimed: &untimed,
                    tail_lost: &tail_lost,
                }
                .run(&commands)
            })();
            if let Err(reason) = result {
                let _ = ready.try_send(Err(reason.clone()));
                let _ = send.send(Message::Failed(reason));
            }
        })
        .map_err(|e| io_diagnostic("start audio worker", e))?;
    Ok(AudioSetup {
        gate,
        control,
        packets,
        ready: setup,
    })
}

struct Worker<'a> {
    clock: Clock,
    capture: &'a ApplicationLoopback,
    ring: Ring,
    /// The ring closed before Stop: the supervisor is gone and nothing more will come.
    closed: bool,
    track: AppTrack,
    encoder: AacEncoder,
    send: &'a mpsc::SyncSender<Message>,
    untimed: &'a AtomicBool,
    tail_lost: &'a AtomicBool,
}

impl Worker<'_> {
    /// What the capture delivered within `wait`. A closed ring delivers nothing more; the
    /// worker then keeps time by its own waits.
    fn take(&mut self, wait: Duration) -> Vec<Entry> {
        if self.closed {
            return Vec::new();
        }
        let batch = self.ring.wait(wait);
        if batch.closed {
            self.closed = true;
            self.capture.fail("the capture supervisor stopped");
        }
        batch.entries
    }

    /// Places `entries` and lets the clock write silence, up to `limit`.
    fn feed(&mut self, entries: Vec<Entry>, limit: u64) -> Result<(), Reason> {
        let now = qpc(self.clock);
        let (encoder, send) = (&mut self.encoder, self.send);
        let mut sink = |pcm: &[f32]| {
            let packets = encoder.push(pcm).map_err(|e| diagnostic("encode AAC", e))?;
            send_packets(send, packets)
        };
        self.track.captured(entries, now, limit, &mut sink)?;
        self.track.idle(now, limit, &mut sink)?;
        self.untimed.store(self.track.untimed(), Ordering::Release);
        Ok(())
    }

    fn seal(&mut self, end: u64) -> Result<(), Reason> {
        let (encoder, send) = (&mut self.encoder, self.send);
        self.track.seal(end, &mut |pcm: &[f32]| {
            let packets = encoder.push(pcm).map_err(|e| diagnostic("encode AAC", e))?;
            send_packets(send, packets)
        })
    }

    /// Runs the take to its end. `Ok` without `Done` means the recorder went away.
    fn run(mut self, commands: &mpsc::Receiver<Control>) -> Result<(), Reason> {
        let mut paused: Option<u64> = None;
        let end = loop {
            let command = if paused.is_some() || self.closed {
                // Nothing wakes this worker but a command or its own tick.
                let tick = if paused.is_some() { PAUSED_TICK } else { TICK };
                match commands.recv_timeout(tick) {
                    Ok(command) => Some(command),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                }
            } else {
                match commands.try_recv() {
                    Ok(command) => Some(command),
                    Err(mpsc::TryRecvError::Empty) => None,
                    Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                }
            };
            match (command, paused) {
                (Some(Control::Cancel), _) => return Ok(()),
                #[cfg(test)]
                (Some(Control::OutputForTest(reply)), _) => {
                    let _ = reply.send(self.track.position());
                }
                (
                    Some(Control::Resume {
                        at,
                        #[cfg(test)]
                        ack,
                    }),
                    Some(_),
                ) => {
                    let held = self.track.resume(at);
                    paused = None;
                    self.feed(held, u64::MAX)?;
                    #[cfg(test)]
                    if let Some(ack) = ack {
                        let _ = ack.send(());
                    }
                }
                (Some(Control::Resume { .. }), None) => {}
                (Some(Control::Pause(_)), Some(cut)) => send_paused(self.send, cut)?,
                (Some(Control::Stop(_)), Some(cut)) => break cut,
                (Some(Control::Pause(requested)), None) => {
                    let end = self.reach(requested)?;
                    self.seal(end)?;
                    let end = checked_pause_block(self.encoder.pause(), end)?;
                    send_paused(self.send, end)?;
                    paused = Some(end);
                }
                (Some(Control::Stop(requested)), None) => break self.reach(requested)?,
                (None, Some(_)) => {
                    // Sound captured during the pause is not part of the take, except
                    // the last of it, which the resume point decides.
                    let entries = self.take(Duration::ZERO);
                    self.track.hold(entries, qpc(self.clock));
                }
                (None, None) => {
                    let entries = self.take(TICK);
                    self.feed(entries, u64::MAX)?;
                }
            }
        };

        self.capture.request_stop();
        if paused.is_none() {
            let capturing = self.capture.status().phase == ApplicationPhase::Capturing;
            let deadline = Instant::now() + FINAL_CAPTURE_WAIT;
            while !self.closed && Instant::now() < deadline {
                let batch = self
                    .ring
                    .wait(deadline.saturating_duration_since(Instant::now()));
                self.closed = batch.closed;
                self.feed(batch.entries, end)?;
            }
            let in_time = self.closed;
            self.feed(self.ring.take(), end)?;
            self.seal(end)?;
            if tail_lost(in_time, self.capture.final_drain_timed_out(), capturing) {
                eprintln!("record: final application loopback drain timed out");
                self.tail_lost.store(true, Ordering::Release);
            }
        }
        finish_encoder(&mut self.encoder, self.send)?;
        eprintln!("record: {}", self.track.summary());
        let _ = self.send.send(Message::Done(end, None));
        Ok(())
    }

    /// Runs up to the block boundary at or after `requested` and waits out the delivery
    /// window, so sound stamped before the boundary is in. Returns the boundary.
    fn reach(&mut self, requested: u64) -> Result<u64, Reason> {
        let end = self.track.boundary(requested);
        let until = self.track.settled(end);
        loop {
            let left = until - qpc(self.clock);
            if left <= 0 {
                break;
            }
            let wait = Duration::from_nanos(left as u64 * 100).min(TICK);
            if self.closed {
                thread::sleep(wait);
            }
            let entries = self.take(wait);
            self.feed(entries, end)?;
        }
        if !self.closed {
            let entries = self.ring.take();
            self.feed(entries, end)?;
        }
        Ok(end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_audio::{Packet, TestSource, application_exited};
    use mdcap_model::recording::{APPLICATION_SOUND_EXITED, APPLICATION_SOUND_UNAVAILABLE};

    const GATE: i64 = 100_000_000;

    fn packet(stamp: Option<i64>, value: f32) -> Entry {
        Entry::Packet(Packet {
            frames: 480,
            device_frame: 0,
            qpc: stamp.map(|stamp| stamp as u64),
            discontinuity: false,
            silent: value == 0.0,
            samples: vec![value; 960],
        })
    }

    struct Pcm {
        track: AppTrack,
        samples: Vec<f32>,
    }

    impl Pcm {
        fn new() -> Self {
            Self {
                track: AppTrack::new(GATE),
                samples: Vec::new(),
            }
        }

        fn captured(&mut self, entries: Vec<Entry>, now: i64, limit: u64) {
            let samples = &mut self.samples;
            let mut sink = |pcm: &[f32]| {
                samples.extend_from_slice(pcm);
                Ok(())
            };
            self.track.captured(entries, now, limit, &mut sink).unwrap();
            self.track.idle(now, limit, &mut sink).unwrap();
        }

        fn seal(&mut self, end: u64) {
            let samples = &mut self.samples;
            self.track
                .seal(end, &mut |pcm: &[f32]| {
                    samples.extend_from_slice(pcm);
                    Ok(())
                })
                .unwrap();
            assert_eq!(self.samples.len() as u64, end * CHANNELS as u64);
        }

        /// The first and one past the last sample louder than `level`.
        fn sounding(&self, level: f32) -> (usize, usize) {
            let frames = self.samples.as_chunks::<2>().0;
            let first = frames.iter().position(|f| f[0].abs() > level).unwrap();
            let last = frames.iter().rposition(|f| f[0].abs() > level).unwrap();
            (first, last + 1)
        }
    }

    #[test]
    fn the_gate_trims_staged_sound_and_zero_device_positions_follow_the_stamps() {
        let mut pcm = Pcm::new();
        // Sound was already playing 15 ms before the gate. The virtual device reports
        // position zero for every packet.
        let entries = (0..21)
            .map(|i| packet(Some(GATE - 150_000 + i * 100_000), 0.5))
            .collect();
        pcm.captured(entries, GATE + 2_100_000, u64::MAX);
        pcm.seal(12_288);
        let (first, last) = pcm.sounding(0.25);
        assert!(first <= 2, "sound starts at the gate, found {first}");
        // 210 ms of sound minus the 15 ms before the gate.
        assert!(last.abs_diff(9_360) <= 2, "sound ends at {last}");
        assert!(pcm.samples[9_500 * 2..].iter().all(|&s| s == 0.0));
    }

    #[test]
    fn a_batched_fifty_ms_gap_keeps_the_marker_onset() {
        let mut pcm = Pcm::new();
        // Original finding 3: explicitly silent packets on both sides of a 50 ms hole and
        // a marker, all drained in one wake without a discontinuity flag.
        let entries = [(0, 0.0), (100_000, 0.0), (700_000, 0.0), (800_000, 0.75)]
            .into_iter()
            .chain((9..14).map(|i| (i * 100_000, 0.75)))
            .map(|(offset, value)| packet(Some(GATE + offset), value))
            .collect();
        pcm.captured(entries, GATE + 1_500_000, u64::MAX);
        pcm.seal(8_192);
        let (first, _) = pcm.sounding(0.38);
        assert!(
            first.abs_diff(3_840) <= 2,
            "marker at {first}, expected 3840"
        );
    }

    #[test]
    fn a_pause_cuts_exactly_and_resumed_sound_follows_the_new_origin() {
        let mut pcm = Pcm::new();
        let entries = (0..10)
            .map(|i| packet(Some(GATE + i * 100_000), 0.5))
            .collect();
        let cut = pcm.track.boundary(1_024);
        pcm.captured(entries, GATE + 1_100_000, cut);
        pcm.seal(cut);
        assert_eq!(cut, AAC_BLOCK as u64);
        // Ten seconds later the take resumes. Sound stamped during the pause is dropped;
        // a marker 30 ms after the resume lands 30 ms after the cut.
        let resume = pcm.track.due(cut) + 100_000_000;
        let held = pcm.track.resume(resume);
        assert!(held.is_empty());
        assert_eq!(pcm.track.due(cut), resume);
        let entries = (-5..0)
            .map(|i| packet(Some(resume + i * 100_000), -0.9))
            .chain((3..10).map(|i| packet(Some(resume + i * 100_000), 0.9)))
            .collect();
        pcm.captured(entries, resume + 1_100_000, u64::MAX);
        pcm.seal(cut + 8_192);
        let after = &pcm.samples[cut as usize * 2..];
        assert!(after.iter().all(|&s| s > -0.5), "paused sound was recorded");
        let onset = after
            .as_chunks::<2>()
            .0
            .iter()
            .position(|f| f[0] > 0.45)
            .unwrap();
        assert!(onset.abs_diff(1_440) <= 2, "resumed onset {onset}");
    }

    #[test]
    fn stamps_from_the_future_or_out_of_range_are_treated_as_missing() {
        let mut pcm = Pcm::new();
        let mut entries: Vec<Entry> = (0..10)
            .map(|i| packet(Some(GATE + i * 100_000), 0.5))
            .collect();
        entries.push(Entry::Packet(Packet {
            frames: 480,
            device_frame: 0,
            qpc: Some(u64::MAX),
            discontinuity: false,
            silent: false,
            samples: vec![0.5; 960],
        }));
        entries.push(packet(Some(GATE + 900_000_000), 0.5));
        entries.push(packet(Some(GATE + 1_200_000), 0.5));
        pcm.captured(entries, GATE + 1_400_000, u64::MAX);
        pcm.seal(8_192);
        assert_eq!(pcm.track.bad_stamps, 2);
        // Thirteen contiguous packets: the two bad stamps cost nothing.
        let (first, last) = pcm.sounding(0.25);
        assert!(
            first <= 2 && last.abs_diff(13 * 480) <= 2,
            "{first}..{last}"
        );
    }

    /// Laptop run D: the endpoint's loopback stamps lead delivery by 10 to 20 ms. Such
    /// stamps are the sound's time and place it; they are not bad stamps.
    #[test]
    fn stamps_that_lead_delivery_within_the_window_place_the_sound() {
        let mut pcm = Pcm::new();
        for i in 0..40i64 {
            // Each packet is delivered 35 ms before its stamped start.
            let stamp = GATE + 1_000_000 + i * 100_000;
            pcm.captured(vec![packet(Some(stamp), 0.5)], stamp - 350_000, u64::MAX);
        }
        pcm.seal(30_720);
        assert_eq!(pcm.track.bad_stamps, 0);
        let (first, last) = pcm.sounding(0.25);
        assert!(first.abs_diff(4_800) <= 2, "sound starts at {first}");
        assert!(last.abs_diff(4_800 + 40 * 480) <= 2, "sound ends at {last}");
    }

    #[test]
    fn a_stamp_that_leads_delivery_beyond_the_bound_is_a_bad_stamp() {
        let mut pcm = Pcm::new();
        let now = GATE + 1_000_000;
        // At the bound the stamp is the sound's time; one tick beyond it is not.
        pcm.captured(vec![packet(Some(now + MAX_STAMP_LEAD), 0.5)], now, u64::MAX);
        assert_eq!(pcm.track.bad_stamps, 0);
        pcm.captured(
            vec![packet(Some(now + MAX_STAMP_LEAD + 1), 0.5)],
            now,
            u64::MAX,
        );
        assert_eq!(pcm.track.bad_stamps, 1);
        // The bound does not follow the window a device reports.
        pcm.captured(
            vec![Entry::DeliveryLatency(Duration::from_millis(60))],
            now,
            u64::MAX,
        );
        pcm.captured(
            vec![packet(Some(now + MAX_STAMP_LEAD - 100_000), 0.5)],
            now,
            u64::MAX,
        );
        assert_eq!(pcm.track.bad_stamps, 1);
    }

    /// Review L5: the resume point is read before this worker hears of the resume, and
    /// stamps lead delivery. Sound stamped after the resume point that was delivered
    /// while still paused belongs to the take; discarding it left a hole at the start of
    /// the resumed span.
    #[test]
    fn sound_delivered_during_the_pause_but_stamped_after_the_resume_is_kept() {
        let mut pcm = Pcm::new();
        let cut = AAC_BLOCK as u64;
        let entries = (0..10)
            .map(|i| packet(Some(GATE + i * 100_000), 0.5))
            .collect();
        pcm.captured(entries, GATE + 1_100_000, cut);
        pcm.seal(cut);
        // Two seconds into the pause the take resumes at `at`. The worker processes the
        // resume 90 ms later; until then it is paused and holds what arrives, in ticks.
        let at = pcm.track.due(cut) + 20_000_000;
        for tick in [-9, -6, -3, 0, 3, 6] {
            let now = at + tick * 100_000;
            // Each packet is delivered 20 ms before its stamped start.
            let entries = (0..3)
                .map(|i| packet(Some(now + 200_000 + i * 100_000), 0.5))
                .collect();
            pcm.track.hold(entries, now);
        }
        let now = at + 900_000;
        let held = pcm.track.resume(at);
        // Of the eighteen packets held, the eleven stamped from the resume point on
        // come back; the seven before it were the pause's own sound.
        assert_eq!(held.len(), 11);
        pcm.captured(held, now, u64::MAX);
        let later = (0..20)
            .map(|i| packet(Some(at + 1_100_000 + i * 100_000), 0.5))
            .collect();
        pcm.captured(later, at + 3_500_000, u64::MAX);
        pcm.seal(cut + 16_384);
        let resumed = &pcm.samples[cut as usize * 2..];
        let first = resumed
            .as_chunks::<2>()
            .0
            .iter()
            .position(|f| f[0] > 0.25)
            .unwrap();
        assert!(first <= 60, "sound starts {first} samples after the resume");
        assert_eq!(
            pcm.track.timeline.stats().gap_frames,
            0,
            "a hole at the resume"
        );
        assert!(!pcm.track.untimed());
    }

    /// A slow capture refresh: the resume reaches the worker 1.5 s after its resume
    /// point. Everything stamped from that point on is still held, so there is no hole.
    /// Beyond the backlog's five seconds the oldest of it is gone, and that is counted.
    #[test]
    fn a_resume_that_arrives_late_keeps_its_sound_or_counts_what_it_lost() {
        let paused_take = || {
            let mut pcm = Pcm::new();
            let cut = AAC_BLOCK as u64;
            let entries = (0..10)
                .map(|i| packet(Some(GATE + i * 100_000), 0.5))
                .collect();
            pcm.captured(entries, GATE + 1_100_000, cut);
            pcm.seal(cut);
            (pcm, cut)
        };
        // Held in 100 ms ticks from half a second before the resume point until the
        // worker hears of the resume, `late` after it.
        let resume_late = |pcm: &mut Pcm, cut: u64, late: i64| {
            let at = pcm.track.due(cut) + 30_000_000;
            let mut now = at - 5_000_000;
            while now < at + late {
                let entries = (0..10)
                    .map(|i| packet(Some(now + i * 100_000), 0.5))
                    .collect();
                now += 1_000_000;
                pcm.track.hold(entries, now);
            }
            let held = pcm.track.resume(at);
            pcm.captured(held, now, u64::MAX);
            at
        };

        let (mut pcm, cut) = paused_take();
        resume_late(&mut pcm, cut, 15_000_000);
        pcm.seal(cut + 81_920);
        let resumed = &pcm.samples[cut as usize * 2..];
        let first = resumed
            .as_chunks::<2>()
            .0
            .iter()
            .position(|f| f[0] > 0.25)
            .unwrap();
        assert!(first <= 60, "sound starts {first} samples after the resume");
        assert_eq!(
            pcm.track.timeline.stats().gap_frames,
            0,
            "a hole at the resume"
        );
        // One frame can go to the rounding of the cut; nothing else is lost.
        let (placed, dropped) = pcm.track.counts();
        assert!(dropped <= 1, "{dropped} frames lost");
        assert!(
            placed.abs_diff(4_800 + 72_000) <= 1,
            "{placed} frames placed"
        );
        assert_eq!(pcm.track.lost_at_resume, 0);

        // Seven seconds late: the first two seconds after the resume point are gone.
        let (mut pcm, cut) = paused_take();
        resume_late(&mut pcm, cut, 70_000_000);
        let lost = pcm.track.counts().1;
        assert!((91_000..=101_000).contains(&lost), "{lost} frames counted");
        // The backlog never holds more than its five seconds and what one tick adds.
        assert!(pcm.track.backlog.is_empty());
        let mut pcm = Pcm::new();
        for tick in 0..300i64 {
            let now = GATE + tick * 1_000_000;
            let entries = (0..10)
                .map(|i| packet(Some(now + i * 100_000), 0.5))
                .collect();
            pcm.track.hold(entries, now + 1_000_000);
            assert!(
                pcm.track.backlog.len() <= 510,
                "{}",
                pcm.track.backlog.len()
            );
        }
    }

    #[test]
    fn the_delivery_window_accepts_only_the_validated_range() {
        let mut pcm = Pcm::new();
        assert_eq!(pcm.track.window(), 2_100_000);
        for (reported, expected) in [(0, 600_000), (110, 1_100_000), (86_400_000, 2_100_000)] {
            pcm.captured(
                vec![Entry::DeliveryLatency(Duration::from_millis(reported))],
                GATE,
                u64::MAX,
            );
            assert_eq!(pcm.track.window(), expected);
        }
    }

    /// Review finding 4: with a 60 ms window idle silence still admits sound for 200 ms,
    /// so a boundary must wait as long.
    #[test]
    fn a_boundary_waits_as_long_as_idle_silence_would() {
        let mut pcm = Pcm::new();
        pcm.captured(
            vec![Entry::DeliveryLatency(Duration::from_millis(60))],
            GATE,
            u64::MAX,
        );
        assert_eq!(pcm.track.window(), 600_000);
        assert_eq!(pcm.track.settled(4_800), GATE + 1_000_000 + IDLE);
        // Sound stamped just before the boundary, delivered 150 ms late, is still in.
        let end = 4_800;
        let entries = (0..10)
            .map(|i| packet(Some(GATE + i * 100_000), 0.5))
            .collect();
        let now = pcm.track.settled(end) - 400_000;
        pcm.captured(entries, now, end);
        pcm.seal(end);
        let (first, last) = pcm.sounding(0.25);
        assert!(first <= 2 && last >= 4_790, "{first}..{last}");
    }

    /// Review finding 2: stamps that are valid to Windows but useless (stale, or zero)
    /// leave a silent track. Within about a second the recording says why.
    #[test]
    fn sound_that_is_mostly_dropped_raises_the_reason() {
        for stamp in [|now: i64| now - 30_000_000, |_: i64| 0] {
            let mut pcm = Pcm::new();
            let mut now = GATE + 40_000_000;
            pcm.captured(Vec::new(), now, u64::MAX);
            for _ in 0..130 {
                now += 100_000;
                pcm.captured(vec![packet(Some(stamp(now)), 0.5)], now, u64::MAX);
            }
            assert!(pcm.track.untimed(), "no reason for a silent track");
            assert!(pcm.samples.iter().all(|&s| s == 0.0));
        }
        // One late packet in an otherwise quiet second is not a silent track, and a
        // stream that recovers stops raising the reason.
        let mut pcm = Pcm::new();
        let mut now = GATE + 40_000_000;
        pcm.captured(Vec::new(), now, u64::MAX);
        pcm.captured(vec![packet(Some(now - 30_000_000), 0.5)], now, u64::MAX);
        now += 11_000_000;
        pcm.captured(Vec::new(), now, u64::MAX);
        assert!(!pcm.track.untimed(), "one trimmed packet raised the reason");
        for _ in 0..110 {
            now += 100_000;
            pcm.captured(vec![packet(Some(now - 30_000_000), 0.5)], now, u64::MAX);
        }
        assert!(pcm.track.untimed());
        for _ in 0..220 {
            now += 100_000;
            pcm.captured(vec![packet(Some(now - 100_000), 0.5)], now, u64::MAX);
        }
        assert!(!pcm.track.untimed(), "the reason outlived the recovery");
        // Healthy sound, a few trims and the sound staged before the gate raise nothing.
        let mut pcm = Pcm::new();
        let staged = (-40..0)
            .map(|i| packet(Some(GATE + i * 100_000), 0.5))
            .collect();
        pcm.captured(staged, GATE + 50_000, u64::MAX);
        for i in 0..400i64 {
            let now = GATE + (i + 2) * 100_000;
            pcm.captured(vec![packet(Some(GATE + i * 100_000), 0.5)], now, u64::MAX);
        }
        assert!(!pcm.track.untimed());
    }

    fn status(phase: ApplicationPhase) -> ApplicationStatus {
        ApplicationStatus {
            phase,
            name: None,
            interruptions: 0,
        }
    }

    #[test]
    fn the_warning_is_a_function_of_the_state_and_terminal_reasons_win() {
        use ApplicationPhase::{Capturing, Opening, Silent};
        let warn = |phase, gate, untimed, tail, ended| {
            application_warning(&status(phase), gate, untimed, tail, ended)
        };
        // Before the gate only a terminal state is a warning.
        assert_eq!(warn(Opening, None, false, false, false), None);
        assert_eq!(warn(Capturing, None, false, false, false), None);
        let exited = application_exited();
        for gate in [None, Some(false), Some(true)] {
            for flags in [false, true] {
                assert_eq!(
                    warn(Silent(exited.clone()), gate, flags, flags, flags),
                    Some(exited.clone())
                );
            }
        }
        assert_eq!(
            warn(Opening, Some(false), false, false, false).as_deref(),
            Some(APPLICATION_SOUND_PENDING)
        );
        assert!(
            warn(Opening, Some(false), false, false, true)
                .unwrap()
                .starts_with(APPLICATION_SOUND_UNAVAILABLE)
        );
        assert_eq!(
            warn(Capturing, Some(false), false, false, false).as_deref(),
            Some(APPLICATION_SOUND_LATE)
        );
        assert_eq!(warn(Capturing, Some(true), false, false, true), None);
        assert_eq!(
            warn(Capturing, Some(true), true, false, false).as_deref(),
            Some(APPLICATION_SOUND_UNTIMED)
        );
        assert!(
            warn(Capturing, Some(true), true, true, true)
                .unwrap()
                .contains("did not stop in time")
        );
    }

    #[test]
    fn a_retried_capture_shows_its_reason_and_then_that_it_was_interrupted() {
        use mdcap_audio::application_retrying;
        let retrying = application_retrying();
        let mut state = status(ApplicationPhase::Interrupted(retrying.clone()));
        state.interruptions = 1;
        assert_eq!(application_warning(&state, None, false, false, false), None);
        assert_eq!(
            application_warning(&state, Some(true), false, false, false),
            Some(retrying)
        );
        // A take that ends while capture is still being retried was interrupted.
        assert_eq!(
            application_warning(&state, Some(true), false, false, true).as_deref(),
            Some(APPLICATION_SOUND_INTERRUPTED)
        );
        state.phase = ApplicationPhase::Capturing;
        assert_eq!(
            application_warning(&state, Some(true), false, false, false).as_deref(),
            Some(APPLICATION_SOUND_INTERRUPTED)
        );
    }

    #[test]
    fn either_drain_timeout_marks_the_tail_of_a_running_capture() {
        assert!(!tail_lost(true, false, true));
        assert!(tail_lost(false, false, true), "the worker's wait gave up");
        assert!(
            tail_lost(true, true, true),
            "the supervisor's drain gave up"
        );
        assert!(
            !tail_lost(false, true, false),
            "a silent source has no tail"
        );
    }

    struct Take {
        clock: Clock,
        audio: Option<Audio>,
        source: TestSource,
        loss: SoundLoss,
        media: Vec<i64>,
    }

    /// A worker over `open`'s capture, in production order: prepared, not yet gated.
    fn prepare(clock: Clock, open: impl FnOnce() -> ApplicationLoopback + Send + 'static) -> Audio {
        begin(clock, open).unwrap().complete().unwrap()
    }

    impl Take {
        fn start(capturing: bool) -> Self {
            let (capture, source) = ApplicationLoopback::test_source();
            if capturing {
                source.capturing(r"C:\Apps\Player.exe");
            }
            let clock = Clock::new().unwrap();
            let mut audio = prepare(clock, move || capture);
            audio.start(qpc(clock)).unwrap();
            Self {
                clock,
                audio: Some(audio),
                source,
                loss: SoundLoss::default(),
                media: Vec::new(),
            }
        }

        fn audio(&self) -> &Audio {
            self.audio.as_ref().expect("the sound worker")
        }

        fn warning(&mut self) -> Option<String> {
            let Self { audio, loss, .. } = self;
            audio.as_ref().unwrap().report_capture_loss(loss);
            loss.report().map(|reason| match reason {
                Reason::Diagnostic { detail, .. } => detail,
                reason => panic!("{reason:?}"),
            })
        }

        /// Takes AAC through the recorder's ordinary poller, watchdog included.
        fn poll(&mut self) {
            let Self {
                audio, loss, media, ..
            } = self;
            let mut progress = Instant::now();
            poll(audio, loss, &mut progress, Instant::now(), |packet| {
                media.push(packet.start_sample);
                Ok(())
            });
            assert!(audio.is_some(), "the recorder dropped its sound worker");
        }

        fn run(&mut self, time: Duration) {
            let deadline = Instant::now() + time;
            while Instant::now() < deadline {
                self.poll();
                thread::sleep(Duration::from_millis(5));
            }
        }

        /// Delivers a 10 ms packet every 10 ms, stamped by `stamp` from its capture time.
        fn push_for(&mut self, time: Duration, stamp: impl Fn(i64) -> Option<i64>) {
            let deadline = Instant::now() + time;
            while Instant::now() < deadline {
                let captured = qpc(self.clock) - 100_000;
                self.audio().ring.push(packet(stamp(captured), 0.5));
                self.poll();
                thread::sleep(Duration::from_millis(10));
            }
        }

        fn pause(&mut self) -> u64 {
            let cut = (sync_output(self.audio()) + 2 * AAC_BLOCK as u64)
                .next_multiple_of(AAC_BLOCK as u64);
            self.audio().begin_pause(cut).unwrap();
            loop {
                match self.audio().packets.recv_timeout(BOUNDARY_TIMEOUT).unwrap() {
                    Message::Packet(packet) => self.media.push(packet.start_sample),
                    Message::Paused(end) => return end,
                    _ => panic!("the AAC track ended at a pause"),
                }
            }
        }

        fn resume(&self) {
            let (ack, resumed) = mpsc::channel();
            self.audio()
                .control
                .send(Control::Resume {
                    at: qpc(self.clock),
                    ack: Some(ack),
                })
                .unwrap();
            resumed.recv_timeout(BOUNDARY_TIMEOUT).unwrap();
        }

        /// Stops at a boundary past the current position and checks that one unbroken
        /// AAC track covers the take to that final block. Returns a new warning, if any.
        fn stop(mut self) -> Option<String> {
            let requested = sync_output(self.audio()) + 3 * AAC_BLOCK as u64;
            let (requested, _) = stop_boundary(block_time(requested));
            self.audio().begin_stop(requested);
            let Self { audio, media, .. } = &mut self;
            let (end, warning) = audio
                .as_ref()
                .unwrap()
                .drain(|packet| {
                    media.push(packet.start_sample);
                    Ok(())
                })
                .expect("application sound must reach the final boundary");
            assert_eq!(warning, None);
            assert!(end >= requested);
            assert_eq!(
                self.media,
                (0..end as i64).step_by(AAC_BLOCK).collect::<Vec<_>>(),
                "the AAC track must cover the take without a break"
            );
            self.warning()
        }
    }

    fn sync_output(audio: &Audio) -> u64 {
        let (reply, output) = mpsc::channel();
        audio.control.send(Control::OutputForTest(reply)).unwrap();
        audio.ring.wake();
        output.recv_timeout(BOUNDARY_TIMEOUT).unwrap()
    }

    #[test]
    fn healthy_capture_keeps_the_track_through_pause_resume_and_stop_without_a_warning() {
        let mut take = Take::start(true);
        assert_eq!(take.audio().application_name().as_deref(), Some("Player"));
        take.push_for(Duration::from_millis(150), Some);
        assert_eq!(take.warning(), None);
        take.pause();
        take.resume();
        take.push_for(Duration::from_millis(100), Some);
        assert!(take.audio().take_level().is_some());
        assert_eq!(take.stop(), None);
    }

    /// Re-check finding 1 through the recorder's ordinary packet poller: valid-looking
    /// stamps behind a cursor that silence has already passed.
    #[test]
    fn stale_stamps_do_not_stop_silence_through_the_poller_a_pause_and_the_final_block() {
        let mut take = Take::start(true);
        take.run(Duration::from_millis(450));
        let before = take.media.len();
        take.push_for(Duration::from_millis(700), |captured| {
            Some(captured - 3_000_000)
        });
        // Blocks kept arriving at the clock's pace: about 33 in 700 ms.
        let blocks = take.media.len() - before;
        assert!(blocks >= 20, "{blocks} blocks while stale packets arrived");
        take.pause();
        take.resume();
        // The track is silent while the application plays: the recording says why.
        assert_eq!(take.stop().as_deref(), Some(APPLICATION_SOUND_UNTIMED));
    }

    #[test]
    fn stampless_sound_is_silence_with_a_reason_and_the_track_survives() {
        let mut take = Take::start(true);
        let started = Instant::now();
        let warning = loop {
            if let Some(warning) = take.warning() {
                break warning;
            }
            assert!(started.elapsed() < BOUNDARY_TIMEOUT, "no warning");
            take.push_for(Duration::from_millis(100), |_| None);
        };
        assert_eq!(warning, APPLICATION_SOUND_UNTIMED);
        assert!(started.elapsed() >= Duration::from_millis(900));
        take.pause();
        take.resume();
        // Stamps return: sound is placed again. The reason was reported once.
        take.push_for(Duration::from_millis(100), Some);
        assert_eq!(take.warning(), None);
        assert_eq!(take.stop(), None);
    }

    #[test]
    fn the_target_exiting_while_running_or_paused_never_ends_the_track() {
        for while_paused in [false, true] {
            let mut take = Take::start(true);
            take.push_for(Duration::from_millis(80), Some);
            if while_paused {
                take.pause();
            }
            take.source.exit();
            assert!(!take.audio().capture_ended());
            assert_eq!(take.audio().take_level(), None);
            let warning = take.warning().expect("the exit is reported");
            assert!(warning.starts_with(APPLICATION_SOUND_EXITED), "{warning}");
            assert_eq!(take.warning(), None, "reported once");
            if !while_paused {
                take.run(Duration::from_millis(100));
                take.pause();
            }
            take.resume();
            assert_eq!(take.stop(), None);
        }
    }

    #[test]
    fn a_supervisor_that_dies_becomes_warned_silence_to_the_final_block() {
        let mut take = Take::start(true);
        take.push_for(Duration::from_millis(80), Some);
        // The supervisor thread ended by itself: its ring closes without a Stop.
        take.audio().ring.close();
        let started = Instant::now();
        let warning = loop {
            if let Some(warning) = take.warning() {
                break warning;
            }
            assert!(started.elapsed() < BOUNDARY_TIMEOUT);
            take.poll();
            thread::sleep(Duration::from_millis(5));
        };
        assert!(
            warning.starts_with(APPLICATION_SOUND_UNAVAILABLE),
            "{warning}"
        );
        assert!(warning.contains("supervisor stopped"), "{warning}");
        take.run(Duration::from_millis(200));
        take.pause();
        take.resume();
        assert_eq!(take.stop(), None);
    }

    /// Re-check finding 6: nothing of the supervisor could be created. The worker's own
    /// clock still writes a whole silent track.
    #[test]
    fn a_capture_that_could_not_be_set_up_records_continuous_silence_with_its_reason() {
        let clock = Clock::new().unwrap();
        let mut audio = prepare(clock, || {
            ApplicationLoopback::silent("create the capture event: denied")
        });
        let mut loss = SoundLoss::default();
        // Re-check finding 7, in production order: media preparation reports the terminal
        // reason before admission, and the gate does not replace it with "opening".
        audio.report_capture_loss(&mut loss);
        let Some(Reason::Diagnostic { detail, .. }) = loss.report() else {
            panic!("the setup failure was not reported at preparation");
        };
        assert!(
            detail.starts_with(APPLICATION_SOUND_UNAVAILABLE),
            "{detail}"
        );
        assert!(detail.contains("denied"), "{detail}");
        let gate = qpc(clock);
        audio.start(gate).unwrap();
        audio.report_capture_loss(&mut loss);
        assert_eq!(
            loss.report(),
            None,
            "the gate must not change a terminal reason"
        );
        thread::sleep(Duration::from_millis(400));
        // Stop as the pipeline does: at the block after the current video end.
        let (requested, _) = stop_boundary(qpc(clock) - gate);
        audio.begin_stop(requested);
        let mut media = Vec::new();
        let (end, warning) = audio
            .drain(|packet| {
                media.push(packet.start_sample);
                Ok(())
            })
            .unwrap();
        assert_eq!(warning, None);
        assert!(end >= 400 * 48, "{end} samples after 400 ms");
        assert_eq!(
            media,
            (0..end as i64).step_by(AAC_BLOCK).collect::<Vec<_>>()
        );
        audio.report_capture_loss(&mut loss);
        assert_eq!(loss.report(), None);
    }

    #[test]
    fn an_open_pending_at_the_gate_is_reported_and_becomes_late_on_readiness() {
        let mut take = Take::start(false);
        assert_eq!(take.warning().as_deref(), Some(APPLICATION_SOUND_PENDING));
        assert_eq!(take.audio().take_level(), None);
        let (woken, wake) = mpsc::channel();
        take.audio().wake_on_capture_event(move || {
            let _ = woken.send(());
        });
        take.source.capturing(r"C:\Apps\Player.exe");
        wake.recv_timeout(BOUNDARY_TIMEOUT).unwrap();
        assert!(take.audio().take_level().is_some());
        assert_eq!(take.warning().as_deref(), Some(APPLICATION_SOUND_LATE));
        assert_eq!(take.warning(), None);
        assert_eq!(take.stop(), None);
    }

    #[test]
    fn a_source_that_never_opens_ends_as_unavailable_not_as_still_opening() {
        let mut take = Take::start(false);
        assert_eq!(take.warning().as_deref(), Some(APPLICATION_SOUND_PENDING));
        take.run(Duration::from_millis(100));
        let warning = take.stop().expect("the final reason");
        assert!(
            warning.starts_with(APPLICATION_SOUND_UNAVAILABLE),
            "{warning}"
        );
    }

    #[test]
    fn a_supervisor_drain_timeout_is_reported_even_when_the_ring_closed_in_time() {
        let mut take = Take::start(true);
        take.push_for(Duration::from_millis(60), Some);
        assert_eq!(take.warning(), None);
        take.source.final_drain_timed_out();
        let warning = take
            .stop()
            .expect("the supervisor's timeout must reach the recording");
        assert!(warning.contains("did not stop in time"), "{warning}");
    }
}
