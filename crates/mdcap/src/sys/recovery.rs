//! Startup recovery child scheduling, shared by the resident and headless integration tests.

use std::{
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
    sync::Arc,
    thread::JoinHandle,
};

pub use crate::recovery::Offer;
use mdcap_model::ids::CaptureId;
use mdcap_proto::{
    args::RECOVER_RECORDINGS,
    recovery::{ACKNOWLEDGED, Event, OFFER_ACK_ARG},
};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::WaitForSingleObject;

use super::child::{Child, Job};

pub struct StartupRecovery {
    /// The arguments of every run.
    template: Option<Vec<String>>,
    args: Option<Vec<String>>,
    library: Option<PathBuf>,
    launch: Option<JoinHandle<Result<Child, String>>>,
    worker: Option<(Child, crate::recovery::Batch)>,
}

#[derive(Default)]
pub struct Update {
    pub log: Vec<String>,
    pub exit: Option<u32>,
    pub started: Option<u32>,
    pub ready: bool,
    completed: Option<crate::recovery::Batch>,
}

impl Update {
    pub fn offer(&mut self, live: Option<CaptureId>) -> Option<Offer> {
        self.completed.take()?.offer(live)
    }
}

impl StartupRecovery {
    pub fn new(instance: Option<String>, library: Option<PathBuf>) -> Self {
        let args = match (instance, library.as_ref()) {
            (None, None) => Some(vec![RECOVER_RECORDINGS.into(), OFFER_ACK_ARG.into()]),
            (Some(instance), Some(library)) => Some(vec![
                RECOVER_RECORDINGS.into(),
                OFFER_ACK_ARG.into(),
                "--instance".into(),
                instance,
                "--library".into(),
                library.to_string_lossy().into_owned(),
            ]),
            _ => None,
        };
        Self {
            template: args.clone(),
            args,
            library,
            launch: None,
            worker: None,
        }
    }

    pub(crate) fn library(&self) -> Option<&Path> {
        self.library.as_deref()
    }

    pub(super) fn running(&self) -> bool {
        self.launch.is_some() || self.worker.is_some()
    }

    #[cfg(test)]
    pub(super) fn track_test_worker(&mut self, child: Child) {
        self.worker = Some((child, crate::recovery::Batch::default()));
    }

    /// Arm one more run, for a recorder that was ended without closing its take. Whether a
    /// run that has not started yet is armed afterwards. `false` while a run is under way
    /// (it may already be past the take; ask again when it has ended) and for a
    /// configuration that never runs recovery.
    pub fn rearm(&mut self) -> bool {
        if self.running() {
            return false;
        }
        if self.args.is_none() {
            self.args = self.template.clone();
        }
        self.args.is_some()
    }

    /// Whether this configuration runs recovery at all.
    pub fn enabled(&self) -> bool {
        self.template.is_some()
    }

    #[cfg(test)]
    fn armed(&self) -> bool {
        self.args.is_some()
    }

    pub fn standby_ready(&mut self, app: &Path, job: &Arc<Job>) -> Result<bool, String> {
        let Some(args) = self.args.take() else {
            return Ok(false);
        };
        let app = app.to_path_buf();
        let job = Arc::clone(job);
        self.launch = Some(
            std::thread::Builder::new()
                .name("recovery-launch".into())
                .spawn(move || {
                    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
                    Child::start_recovery(&app, &job, &args)
                })
                .map_err(|error| error.to_string())?,
        );
        Ok(true)
    }

    pub fn wait_handles(&self) -> impl Iterator<Item = HANDLE> {
        self.launch
            .iter()
            .map(|launch| HANDLE(launch.as_raw_handle()))
            .chain(
                self.worker.iter().flat_map(|(child, _)| {
                    child.wait_handles().into_iter().map(|(handle, _)| handle)
                }),
            )
    }

    pub fn acknowledge(&mut self) -> Result<(), String> {
        let (child, _) = self
            .worker
            .as_mut()
            .ok_or_else(|| "recovery worker already exited".to_owned())?;
        let result = child.write(ACKNOWLEDGED);
        child.close_input();
        result
    }

    pub fn poll(&mut self) -> Update {
        let mut result = Update::default();
        // SAFETY: the thread handle is owned by the pending launch. Joining a signalled
        // thread cannot wait for process creation on the resident's message thread.
        if self.launch.as_ref().is_some_and(|launch| unsafe {
            WaitForSingleObject(HANDLE(launch.as_raw_handle()), 0) == WAIT_OBJECT_0
        }) {
            match self.launch.take().unwrap().join() {
                Ok(Ok(mut child)) => {
                    child.read();
                    result.started = Some(child.pid);
                    self.worker = Some((child, crate::recovery::Batch::default()));
                }
                Ok(Err(error)) => result
                    .log
                    .push(format!("recording recovery: could not start: {error}")),
                Err(_) => result
                    .log
                    .push("recording recovery: launch worker panicked".into()),
            }
        }
        let Some((child, batch)) = &mut self.worker else {
            return result;
        };
        let exited = child.has_exited();
        let lines = if exited {
            child.drain_now()
        } else if child.read_ready() {
            child.collect()
        } else {
            Vec::new()
        };
        for line in lines {
            match Event::decode(&line) {
                Ok(Event::OfferReady) => {
                    result.ready = true;
                    result.completed = Some(std::mem::take(batch));
                }
                Ok(event) => result.log.extend(batch.receive(event)),
                Err(error) => result
                    .log
                    .push(format!("recording recovery: invalid result: {error}")),
            }
        }
        if exited {
            result.exit = Some(child.exit_code());
            self.worker = None;
        }
        result
    }
}

#[cfg(test)]
mod rearm_tests {
    use super::*;

    #[test]
    fn recovery_can_be_armed_again_only_when_it_is_neither_armed_nor_running() {
        let mut recovery = StartupRecovery::new(None, None);
        // The first run is still armed: it will run after the recorder ended, so it counts.
        assert!(recovery.armed());
        assert!(recovery.rearm());
        // It ran and is over (its arguments were taken): one more run is armed.
        recovery.args = None;
        assert!(recovery.rearm());
        assert!(recovery.armed());
        assert!(recovery.enabled());
        // A configuration that never runs recovery cannot be armed either.
        let mut none = StartupRecovery::new(Some("only-instance".into()), None);
        assert!(!none.armed());
        assert!(!none.rearm());
        assert!(!none.enabled());
    }
}
