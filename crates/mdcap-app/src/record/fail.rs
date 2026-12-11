//! File-failure diagnostics and test substitutes for the recorder's native services.

use super::*;
use mdcap_library::{QueueLimits, RecEvent, RecFileWorker};

pub(super) fn effect_failure(effect: Effect, reason: Reason) -> WorkerEvent {
    match effect {
        Effect::PrepareMedia(_) | Effect::StartAdmission | Effect::ResumeAdmission
            if reason == Reason::TargetClosed =>
        {
            WorkerEvent::TargetClosed
        }
        Effect::StartAdmission | Effect::ResumeAdmission if reason == Reason::TargetMinimized => {
            WorkerEvent::TargetMinimized
        }
        Effect::Reserve { .. } => WorkerEvent::ReservationFailed(reason),
        Effect::Discard | Effect::DiscardEmpty => WorkerEvent::DiscardFailed(reason),
        _ => WorkerEvent::Failed(reason),
    }
}

pub(super) fn file_failure(close: &CloseReport) -> Option<Reason> {
    if !close.finished {
        let detail = if close.status.stalled {
            "The recording disk stalled while draining"
        } else {
            "The file worker did not drain"
        };
        return Some(diagnostic("write recording", detail));
    }
    close
        .status
        .failed
        .as_ref()
        .map(|error| Reason::Diagnostic {
            operation: "write recording".into(),
            detail: error.clone(),
            code: close.status.failure_code,
        })
}

#[derive(Default)]
pub(super) struct Hooks {
    #[cfg(test)]
    fault: Option<InjectedFault>,
    #[cfg(test)]
    fixture: bool,
}

impl Hooks {
    pub(super) fn require_media_foundation(&self) -> Result<(), Reason> {
        #[cfg(test)]
        {
            if self.has_fault(InjectedFault::MissingMediaFoundation) {
                return Err(diagnostic(
                    "prepare recording",
                    mdcap_model::recording::MEDIA_FEATURE_PACK_REQUIRED,
                ));
            }
            if self.is_fixture() {
                return Ok(());
            }
        }
        crate::mf::require().map_err(|detail| diagnostic("prepare recording", detail))
    }

    pub(super) fn start_file(
        &self,
        recording: &StartedRecording,
    ) -> io::Result<(RecFileWorker, mpsc::Receiver<RecEvent>)> {
        #[cfg(test)]
        match self.fault {
            Some(InjectedFault::LowDisk) => {
                return RecFileWorker::start(
                    recording,
                    QueueLimits::default(),
                    Arc::new(FallingSpace::default()),
                );
            }
            Some(
                fault @ (InjectedFault::DiskFull
                | InjectedFault::SlowLiveDisk
                | InjectedFault::SlowStop
                | InjectedFault::StalledStop
                | InjectedFault::StalledCheckpoint),
            ) => {
                let mut limits = QueueLimits::default();
                if matches!(fault, InjectedFault::SlowLiveDisk) {
                    // Exercise admission refusal without shortening the production watchdog.
                    limits.max_bytes = 1;
                } else if matches!(fault, InjectedFault::StalledStop) {
                    limits.max_age = Duration::from_millis(600);
                }
                if matches!(fault, InjectedFault::StalledCheckpoint) {
                    limits.max_age = Duration::from_millis(100);
                }
                return RecFileWorker::start_with_sink(
                    recording,
                    limits,
                    Arc::new(Plenty),
                    |path| {
                        Ok(Box::new(TestSink {
                            path: path.to_owned(),
                            file: mdcap_mux::sink::FragmentFile::create(path)?,
                            written: 0,
                            fault,
                        }))
                    },
                );
            }
            _ => {}
        }
        #[cfg(test)]
        if self.fixture {
            return RecFileWorker::start(recording, QueueLimits::default(), Arc::new(Plenty));
        }
        RecFileWorker::start(recording, QueueLimits::default(), Arc::new(SystemFreeSpace))
    }

    #[cfg(test)]
    pub(super) fn inject(fault: InjectedFault) -> Self {
        Self {
            fault: Some(fault),
            fixture: false,
        }
    }

    #[cfg(test)]
    pub(super) fn fixture(fault: Option<InjectedFault>) -> Self {
        Self {
            fault,
            fixture: true,
        }
    }

    #[cfg(test)]
    pub(super) fn is_fixture(&self) -> bool {
        self.fixture
    }

    #[cfg(test)]
    pub(super) fn queue_at_stop(&self) -> bool {
        matches!(
            self.fault,
            Some(InjectedFault::SlowStop | InjectedFault::StalledStop)
        )
    }

    #[cfg(test)]
    pub(super) fn stop_before_drain(&self) -> bool {
        matches!(self.fault, Some(InjectedFault::StopBeforeDrain))
    }

    #[cfg(test)]
    pub(super) fn encoder_fault(&self) -> bool {
        matches!(self.fault, Some(InjectedFault::Encoder))
    }

    #[cfg(test)]
    pub(super) fn close_before_start(&self) -> bool {
        matches!(self.fault, Some(InjectedFault::PreparedTargetClosed))
    }

    #[cfg(test)]
    pub(super) fn has_fault(&self, fault: InjectedFault) -> bool {
        self.fault == Some(fault)
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::record) enum InjectedFault {
    LowDisk,
    Encoder,
    DiskFull,
    SlowStop,
    StalledStop,
    StalledCheckpoint,
    SlowPauseSeal,
    StopBeforeDrain,
    PreparedTargetClosed,
    SlowLiveDisk,
    NoInitialIdr,
    InvalidAudioConfig,
    FinalAudioFailure,
    MissingMediaFoundation,
    /// The requested codec takes its time to fail during preparation and H.264 takes over.
    SlowCodecFallback,
}

#[cfg(test)]
#[derive(Default)]
struct FallingSpace(std::sync::atomic::AtomicU32);

#[cfg(test)]
impl mdcap_library::FreeSpace for FallingSpace {
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        let check = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(if check == 0 {
            u64::MAX
        } else {
            mdcap_library::LOW_DISK_BYTES - 1
        })
    }
}

#[cfg(test)]
struct Plenty;

#[cfg(test)]
impl mdcap_library::FreeSpace for Plenty {
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        Ok(u64::MAX)
    }
}

#[cfg(test)]
struct TestSink {
    path: PathBuf,
    file: mdcap_mux::sink::FragmentFile,
    written: u8,
    fault: InjectedFault,
}

#[cfg(test)]
impl mdcap_library::BatchSink for TestSink {
    fn recording_file(&self) -> Option<&std::fs::File> {
        Some(self.file.file())
    }

    fn write(
        &mut self,
        batch: mdcap_mux::sink::FragmentBatch,
    ) -> io::Result<mdcap_mux::sink::WriteReport> {
        use std::io::Write;
        if batch.byte_len() != 0 {
            match (self.fault, self.written) {
                (InjectedFault::SlowLiveDisk, 2) => thread::sleep(Duration::from_secs(12)),
                (InjectedFault::SlowStop, 1) => thread::sleep(Duration::from_millis(5500)),
                (InjectedFault::StalledStop, 2) => loop {
                    thread::park();
                },
                (InjectedFault::StalledCheckpoint, 2) => thread::sleep(Duration::from_millis(1400)),
                (InjectedFault::DiskFull, 2) => {
                    // Init and the first media fragment succeeded. Simulate an append failing
                    // partway through the next moof after a successful free-space check.
                    std::fs::OpenOptions::new()
                        .append(true)
                        .open(&self.path)?
                        .write_all(b"\0\0\x01\0moof")?;
                    return Err(io::Error::from_raw_os_error(112)); // ERROR_DISK_FULL
                }
                _ => {}
            }
            self.written += 1;
        }
        self.file.write_batch(batch)
    }
}
