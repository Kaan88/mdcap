//! File-failure diagnostics and test substitutes for the recorder's native services.

use super::*;
use mdcap_library::{QueueLimits, RecEvent, RecFileWorker};

const ABANDON_WAIT: Duration = Duration::from_secs(5);

pub(super) fn close_file(file: RecFileWorker, discard: bool) -> CloseReport {
    if discard || file.status().stalled {
        file.close(ABANDON_WAIT)
    } else {
        file.drain()
    }
}

pub(super) fn effect_failure(effect: Effect, reason: Reason) -> WorkerEvent {
    match effect {
        Effect::Reserve { .. } => WorkerEvent::ReservationFailed(reason),
        Effect::Discard | Effect::DiscardEmpty => WorkerEvent::DiscardFailed(reason),
        _ => WorkerEvent::Failed(reason),
    }
}

pub(super) fn file_failure(close: &CloseReport) -> Option<Reason> {
    if !close.finished {
        return Some(diagnostic(
            "write recording",
            "The file worker did not drain",
        ));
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
            Some(InjectedFault::DiskFull) => {
                return RecFileWorker::start_with_sink(
                    recording,
                    QueueLimits::default(),
                    Arc::new(Plenty),
                    |path| {
                        Ok(Box::new(TestSink {
                            path: path.to_owned(),
                            file: mdcap_mux::sink::FragmentFile::create(path)?,
                            written: 0,
                            slow: false,
                        }))
                    },
                );
            }
            Some(InjectedFault::SlowStop) => {
                return RecFileWorker::start_with_sink(
                    recording,
                    QueueLimits::default(),
                    Arc::new(Plenty),
                    |path| {
                        Ok(Box::new(TestSink {
                            path: path.to_owned(),
                            file: mdcap_mux::sink::FragmentFile::create(path)?,
                            written: 0,
                            slow: true,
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
    pub(super) fn slow_stop(&self) -> bool {
        matches!(self.fault, Some(InjectedFault::SlowStop))
    }

    #[cfg(test)]
    pub(super) fn stop_before_drain(&self) -> bool {
        matches!(self.fault, Some(InjectedFault::StopBeforeDrain))
    }

    #[cfg(test)]
    pub(super) fn encoder_fault(&self) -> bool {
        matches!(self.fault, Some(InjectedFault::Encoder))
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(in crate::record) enum InjectedFault {
    LowDisk,
    Encoder,
    DiskFull,
    SlowStop,
    StopBeforeDrain,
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
    slow: bool,
}

#[cfg(test)]
impl mdcap_library::BatchSink for TestSink {
    fn write(
        &mut self,
        batch: mdcap_mux::sink::FragmentBatch,
    ) -> io::Result<mdcap_mux::sink::WriteReport> {
        use std::io::Write;
        if batch.byte_len() != 0 {
            if self.slow && self.written == 1 {
                thread::sleep(Duration::from_millis(5500));
            } else if !self.slow && self.written == 2 {
                // Init and the first media fragment succeeded. Simulate an append failing
                // partway through the next moof after a successful free-space check.
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&self.path)?
                    .write_all(b"\0\0\x01\0moof")?;
                return Err(io::Error::from_raw_os_error(112)); // ERROR_DISK_FULL
            }
            self.written += 1;
        }
        self.file.write_batch(batch)
    }
}
