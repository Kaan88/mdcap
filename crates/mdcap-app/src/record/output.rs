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

pub(super) struct Output {
    mux: FragmentWriter,
    file: RecFileWorker,
    events: mpsc::Receiver<RecEvent>,
    durable: DurableProgress,
    fragment_video_bytes: usize,
}

impl Output {
    pub(super) fn new(
        mux: FragmentWriter,
        file: RecFileWorker,
        events: mpsc::Receiver<RecEvent>,
    ) -> Self {
        Self {
            mux,
            file,
            events,
            durable: DurableProgress::default(),
            fragment_video_bytes: 0,
        }
    }

    pub(super) fn durable(&self) -> DurableProgress {
        self.durable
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
        self.queue(bytes)
    }

    pub(super) fn push_audio(&mut self, packet: &AacPacket) -> bool {
        match self.mux.push_audio(&packet.data, packet.time_100ns) {
            AudioOutcome::Accepted => true,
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
        }
    }

    pub(super) fn finish(&mut self, end: Option<i64>) -> Result<(), Reason> {
        let tail = self.mux.finish(end);
        self.queue(tail)
    }

    pub(super) fn poll(&mut self, notify: &mut dyn FnMut(WorkerEvent)) -> Result<bool, Reason> {
        file_events(&self.events, &mut self.durable, notify)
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
