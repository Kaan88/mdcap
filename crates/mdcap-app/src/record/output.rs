//! The recording's mux, durable file queue, and progress acknowledgments.

use super::*;
use mdcap_audio::AacPacket;
use mdcap_library::{RecEvent, RecFileWorker};
use mdcap_media::encoder::EncodedFrame;
use mdcap_model::recording::DurableProgress;
use mdcap_mux::{
    fragment::{AudioOutcome, FragmentWriter, VIDEO_TIMESCALE, VideoSample},
    movie::to_100ns,
    sink::FragmentBatch,
};

// Twenty seconds of whole AAC blocks while waiting for the first video key.
const STARTUP_AUDIO_PACKETS: usize = 20 * mdcap_audio::RATE as usize / mdcap_audio::AAC_BLOCK;

pub(super) struct Output {
    mux: FragmentWriter,
    file: RecFileWorker,
    events: mpsc::Receiver<RecEvent>,
    durable: DurableProgress,
    startup_audio: Vec<AacPacket>,
    audio_through: Option<i64>,
    fragment_video_bytes: usize,
}

impl Output {
    pub(super) fn new(
        mux: FragmentWriter,
        file: RecFileWorker,
        events: mpsc::Receiver<RecEvent>,
    ) -> Self {
        Self {
            // Finalization scans the durable file for its index. Every batch goes through
            // the file worker's sink, which applies the edits a batch can carry.
            mux: mux.with_index_tail().with_colour_edits(),
            file,
            events,
            durable: DurableProgress::default(),
            startup_audio: Vec::new(),
            audio_through: None,
            fragment_video_bytes: 0,
        }
    }

    pub(super) fn durable(&self) -> DurableProgress {
        self.durable
    }

    pub(super) fn set_file_waker(&mut self, wake: impl Fn() + Send + 'static) {
        self.file.set_waker(wake);
    }

    pub(super) fn stall_wait(&self) -> Option<Duration> {
        self.file.stall_wait()
    }

    pub(super) fn admit_frame(&self) -> bool {
        self.file.admit_frame()
    }

    pub(super) fn skipped(&self) -> u64 {
        self.mux.skipped()
    }

    pub(super) fn has_video(&self) -> bool {
        self.mux.movie().video().is_some()
    }

    pub(super) fn writable(&self) -> bool {
        let status = self.file.status();
        status.failed.is_none() && !status.stalled
    }

    pub(super) fn push(&mut self, frame: &EncodedFrame, cut_here: bool) -> Result<(), Reason> {
        // Prevent a driver that stops producing keys from growing the current GOP indefinitely.
        const MAX_FRAGMENT_VIDEO_BYTES: usize = 64 * 1024 * 1024;
        if !(frame.key && cut_here)
            && self.fragment_video_bytes.saturating_add(frame.data.len()) > MAX_FRAGMENT_VIDEO_BYTES
        {
            return Err(diagnostic(
                "mux video",
                "No key frame before the fragment size limit",
            ));
        }
        let bytes = self
            .mux
            .push_video(VideoSample {
                data: &frame.data,
                time: frame.time,
                decode_time: None,
                key: frame.key,
                cut_here,
            })
            .map_err(|e| diagnostic("mux video", e))?;
        if !bytes.is_empty() {
            self.fragment_video_bytes = 0;
        }
        self.fragment_video_bytes += frame.data.len();
        self.queue(bytes)?;
        if self.has_video() {
            for packet in std::mem::take(&mut self.startup_audio) {
                self.push_audio(packet)?;
            }
        }
        Ok(())
    }

    pub(super) fn push_audio(&mut self, packet: AacPacket) -> Result<bool, Reason> {
        if !self.has_video() {
            if self.startup_audio.len() == STARTUP_AUDIO_PACKETS {
                return Err(diagnostic(
                    "stage AAC",
                    "The first video key has not arrived",
                ));
            }
            self.startup_audio.push(packet);
            return Ok(false);
        }
        Ok(match self.mux.push_audio(&packet.data, packet.time_100ns) {
            AudioOutcome::Accepted => {
                self.audio_through = Some(packet.time_100ns);
                true
            }
            AudioOutcome::Dropped(reason) => {
                let drops = self.mux.dropped_audio();
                if drops.is_power_of_two() {
                    eprintln!(
                        "record: {drops} AAC packets dropped by mux; last reason: {reason:?}"
                    );
                }
                false
            }
            AudioOutcome::Trimmed | AudioOutcome::Ignored => false,
        })
    }

    pub(super) fn audio_through(&self) -> Option<i64> {
        self.audio_through
    }

    pub(super) fn checkpoint(&mut self, end: i64) -> Result<(), Reason> {
        let bytes = self
            .mux
            .checkpoint(end)
            .map_err(|e| diagnostic("pause MP4", e))?;
        self.fragment_video_bytes = 0;
        self.queue(bytes)
    }

    pub(super) fn pause_counters(&self) -> (u64, u64) {
        (self.mux.late_resumes(), self.mux.dropped_audio())
    }

    pub(super) fn poll_paused(
        &mut self,
        notify: &mut dyn FnMut(WorkerEvent),
    ) -> Result<bool, Reason> {
        // status() drives the stall detector even with admission closed.
        self.file.status();
        self.poll(notify)
    }

    pub(super) fn finish(&mut self, end: Option<i64>) -> Result<(), Reason> {
        let tail = self.mux.finish(end);
        self.queue(tail)
    }

    pub(super) fn poll(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<bool, Reason> {
        file_events(&self.events, &mut self.durable, notify)
    }

    /// For a test fault that strikes after earlier writes: waits until every queued batch
    /// is written and its ack taken, so the durable progress reported before the fault is
    /// complete and the test can count exactly what comes after it.
    #[cfg(test)]
    pub(super) fn settle_writes(
        &mut self,
        notify: &mut dyn FnMut(WorkerEvent),
    ) -> Result<(), Reason> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.poll(notify)?;
            let status = self.file.status();
            if status.pending_batches == 0 && status.durable_bytes == self.durable.bytes {
                return Ok(());
            }
            if status.failed.is_some() || Instant::now() >= deadline {
                return Err(diagnostic("settle test writes", format!("{status:?}")));
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    pub(super) fn close(self, notify: &mut dyn FnMut(WorkerEvent), discard: bool) -> CloseReport {
        let Self {
            file,
            events,
            mut durable,
            ..
        } = self;
        let mut poll_events = || {
            let _ = file_events(&events, &mut durable, notify);
        };
        if discard {
            let report = file.close(Duration::from_secs(5));
            poll_events();
            report
        } else {
            file.drain(poll_events)
        }
    }

    fn queue(&mut self, bytes: Vec<u8>) -> Result<(), Reason> {
        let end = self
            .mux
            .movie()
            .video()
            .map_or(0, |track| to_100ns(track.end(), VIDEO_TIMESCALE));
        self.file
            .submit(FragmentBatch::take(&mut self.mux, bytes), end)
            .map_err(|e| io_diagnostic("queue fragment", e))
    }
}

fn file_events(
    events: &mpsc::Receiver<RecEvent>,
    durable: &mut DurableProgress,
    notify: &mut dyn FnMut(WorkerEvent),
) -> Result<bool, Reason> {
    let mut error = None;
    let mut stop = false;
    for event in events.try_iter() {
        match event {
            RecEvent::Flushed(ack) => {
                durable.bytes += ack.bytes as u64;
                if ack.end_time > 0 {
                    durable.fragments += 1;
                    durable.end_100ns = durable.end_100ns.max(ack.end_time as u64);
                }
                notify(WorkerEvent::Flushed(*durable));
            }
            RecEvent::WriteFailed {
                error: detail,
                code,
                ..
            } => {
                error = Some(Reason::Diagnostic {
                    operation: "write recording".into(),
                    detail,
                    code,
                });
            }
            RecEvent::LowDisk { free } => {
                notify(WorkerEvent::DiskLow { free_bytes: free });
                stop = true;
            }
            RecEvent::Stalled { age } => {
                error.get_or_insert_with(|| {
                    diagnostic(
                        "write recording",
                        format!("Recording disk stalled for {age:?}"),
                    )
                });
            }
        }
    }
    error.map_or(Ok(stop), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_mux::{
        fragment::{Codec, Cutting, VideoFormat},
        reader_frag::read_fragmented_index,
    };

    fn test_output() -> (PathBuf, StartedRecording, Output) {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("mdcap-r16-startup-{}-{nonce}", std::process::id()));
        let recording = reserve(
            &root,
            None,
            Rect::new(0, 0, 1280, 720),
            Options::default(),
            mdcap_capture::Source::default(),
        )
        .unwrap();
        let (file, events) = fail::Hooks::fixture(None).start_file(&recording).unwrap();
        let mux = FragmentWriter::new_at(
            VideoFormat {
                codec: Codec::H264,
                colour: Default::default(),
            },
            Some(&[0x11, 0x90]),
            Cutting::Caller,
            0,
        )
        .unwrap();
        (root, recording, Output::new(mux, file, events))
    }

    fn packet(start: i64) -> AacPacket {
        AacPacket {
            data: include_bytes!("../../../mdcap-mux/tests/fixtures/aac-lc.raw").to_vec(),
            start_sample: start,
            time_100ns: audio::block_time(start as u64),
        }
    }

    fn key(time: i64) -> EncodedFrame {
        EncodedFrame {
            data: [
                include_bytes!("../../../mdcap-mux/tests/fixtures/h264-720.header").as_slice(),
                include_bytes!("../../../mdcap-mux/tests/fixtures/h264-720-idr.annexb").as_slice(),
            ]
            .concat(),
            time,
            key: true,
            key_requested: true,
        }
    }

    #[test]
    fn recorder_keeps_a_bounded_sample_index_until_the_file_is_scanned() {
        let (root, recording, mut output) = test_output();
        let step = mdcap_audio::AAC_BLOCK as i64;
        for n in 0..32 {
            let at = n * step;
            output
                .push(&key(audio::block_time(at as u64)), n % 8 == 0)
                .unwrap();
            assert!(output.push_audio(packet(at)).unwrap());
            if n == 15 {
                output
                    .checkpoint(audio::block_time((at + step) as u64))
                    .unwrap();
            }
        }
        let end = audio::block_time((32 * step) as u64);
        output.finish(Some(end)).unwrap();
        let retained: Vec<_> = output
            .mux
            .movie()
            .tracks
            .iter()
            .map(|track| track.samples.len())
            .collect();
        assert!(output.close(&mut |_| {}, false).finished);
        let index = read_fragmented_index(&mut std::fs::File::open(recording.part_path()).unwrap())
            .unwrap();
        drop(recording);
        std::fs::remove_dir_all(&root).unwrap();

        assert_eq!(retained, [1, 1]);
        for track in index.movie.tracks {
            assert_eq!(track.samples.len(), 32);
            assert_eq!(track.end_100ns(), end);
        }
    }

    #[test]
    fn pause_before_first_idr_keeps_early_aac_and_video_start_delay() {
        let (root, recording, mut output) = test_output();
        let boundary = audio::block_time(2048);
        assert!(!output.push_audio(packet(0)).unwrap());
        assert_eq!(output.audio_through(), None);
        output.checkpoint(boundary).unwrap();
        output.push(&key(boundary), true).unwrap();
        assert_eq!(output.audio_through(), Some(0));
        output.push_audio(packet(1024)).unwrap();
        output.push_audio(packet(2048)).unwrap();
        output.finish(Some(audio::block_time(3072))).unwrap();
        assert_eq!(output.pause_counters(), (0, 0));
        assert_eq!(output.mux.trimmed_audio(), 0);
        assert!(output.close(&mut |_| {}, false).finished);
        let file = std::fs::File::open(recording.part_path()).unwrap();
        let index = read_fragmented_index(&mut std::io::BufReader::new(file)).unwrap();
        assert_eq!(index.movie.video().unwrap().samples[0].time, 3840);
        let audio = &index.movie.tracks[1];
        assert_eq!(
            audio
                .samples
                .iter()
                .map(|sample| sample.time)
                .collect::<Vec<_>>(),
            [0, 1024, 2048]
        );
        drop(recording);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn full_startup_audio_buffer_disables_sound_and_keeps_video_recording() {
        let (root, recording, mut output) = test_output();
        let block = mdcap_audio::AAC_BLOCK as i64;
        for n in 0..STARTUP_AUDIO_PACKETS {
            output.push_audio(packet(n as i64 * block)).unwrap();
        }
        let end_sample = STARTUP_AUDIO_PACKETS as i64 * block;
        let (worker, send, _) = audio::fake_audio();
        send.send(audio::Message::Packet(packet(end_sample)))
            .unwrap();
        let mut worker = Some(worker);
        let mut loss = audio::SoundLoss::default();
        audio::poll(
            &mut worker,
            &mut loss,
            &mut Instant::now(),
            Instant::now(),
            |packet| output.push_audio(packet).map(|_| ()),
        );
        assert!(worker.is_none());
        assert_eq!(output.startup_audio.len(), STARTUP_AUDIO_PACKETS);
        assert!(
            matches!(loss.report(), Some(Reason::Diagnostic { operation, .. }) if operation == "stage AAC")
        );
        assert!(loss.report().is_none());

        let first_key = audio::block_time(end_sample as u64);
        output.push(&key(first_key), true).unwrap();
        let end = first_key + 2_000_000;
        output.finish(Some(end)).unwrap();
        assert!(output.close(&mut |_| {}, false).finished);
        let index = read_fragmented_index(&mut std::fs::File::open(recording.part_path()).unwrap())
            .unwrap();
        assert_eq!(index.movie.video().unwrap().end_100ns(), end);
        assert_eq!(index.movie.tracks[1].end(), end_sample as u64);
        drop(recording);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
