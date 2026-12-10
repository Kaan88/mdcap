//! Startup recovery child scheduling, shared by the resident and headless integration tests.

use std::path::{Path, PathBuf};

pub use crate::recovery::Offer;
use mdcap_model::ids::CaptureId;
use mdcap_proto::{args::RECOVER_RECORDINGS, recovery::Event};
use windows::Win32::Foundation::HANDLE;

use super::child::{Child, Job};

pub struct StartupRecovery {
    args: Option<Vec<String>>,
    worker: Option<(Child, crate::recovery::Batch)>,
}

#[derive(Default)]
pub struct Update {
    pub log: Vec<String>,
    pub exit: Option<u32>,
    completed: Option<crate::recovery::Batch>,
}

impl Update {
    pub fn offer(&mut self, live: Option<CaptureId>) -> Option<Offer> {
        self.completed.take()?.offer(live)
    }
}

impl StartupRecovery {
    pub fn new(instance: Option<String>, library: Option<PathBuf>) -> Self {
        let args = match (instance, library) {
            (None, None) => Some(vec![RECOVER_RECORDINGS.into()]),
            (Some(instance), Some(library)) => Some(vec![
                RECOVER_RECORDINGS.into(),
                "--instance".into(),
                instance,
                "--library".into(),
                library.to_string_lossy().into_owned(),
            ]),
            _ => None,
        };
        Self { args, worker: None }
    }

    pub fn standby_ready(&mut self, app: &Path, job: &Job) -> Result<Option<u32>, String> {
        let Some(args) = self.args.take() else {
            return Ok(None);
        };
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        let child = Child::start_recovery(app, job, &args)?;
        let pid = child.pid;
        self.worker = Some((child, crate::recovery::Batch::default()));
        Ok(Some(pid))
    }

    pub fn wait_handles(&self) -> impl Iterator<Item = HANDLE> {
        self.worker
            .iter()
            .flat_map(|(child, _)| child.wait_handles().into_iter().map(|(handle, _)| handle))
    }

    pub fn poll(&mut self) -> Update {
        let Some((child, batch)) = &mut self.worker else {
            return Update::default();
        };
        let mut result = Update::default();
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
                Ok(event) => result.log.extend(batch.receive(event)),
                Err(error) => result
                    .log
                    .push(format!("recording recovery: invalid result: {error}")),
            }
        }
        if exited {
            result.exit = Some(child.exit_code());
            result.completed = Some(std::mem::take(batch));
            self.worker = None;
        }
        result
    }
}
