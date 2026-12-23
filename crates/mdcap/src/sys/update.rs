//! Runs the one-shot update check for the resident, which never uses the network itself.
//!
//! The decision is [`crate::update::Once`]. Here is the slot of the child: started on a thread
//! of its own, read without waiting, cleared when it has exited. There is no timer, and once the
//! look is over nothing is left of it.

use std::{os::windows::io::AsRawHandle, path::Path, sync::Arc, thread::JoinHandle};

use mdcap_proto::update::{CHECK_ARG, Event};
use windows::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0},
    System::Threading::WaitForSingleObject,
};

use super::child::{Child, Job};
use crate::update::Once;

/// The resident's look for a newer release.
#[derive(Default)]
pub struct UpdateCheck {
    pub once: Once,
    launch: Option<JoinHandle<Result<Child, String>>>,
    worker: Option<Child>,
}

/// What one look at the child brought.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Heard {
    /// A newer version to announce.
    pub newer: Option<String>,
    pub log: Vec<String>,
}

impl UpdateCheck {
    /// `new` as for [`Once::new`].
    pub fn new(new: bool) -> Self {
        Self {
            once: Once::new(new),
            ..Self::default()
        }
    }

    /// The process of the check that runs now.
    pub fn pid(&self) -> Option<u32> {
        self.worker.as_ref().map(|child| child.pid)
    }

    pub fn running(&self) -> bool {
        self.launch.is_some() || self.worker.is_some()
    }

    pub fn wait_handles(&self) -> impl Iterator<Item = HANDLE> {
        self.launch
            .iter()
            .map(|launch| HANDLE(launch.as_raw_handle()))
            .chain(
                self.worker
                    .iter()
                    .flat_map(|child| child.wait_handles().into_iter().map(|(handle, _)| handle)),
            )
    }

    /// Start the look. It is the only one, whatever comes of it.
    pub fn start(&mut self, app: &Path, job: &Arc<Job>) -> Result<(), String> {
        self.once.take();
        let (app, job) = (app.to_path_buf(), Arc::clone(job));
        self.launch = Some(
            std::thread::Builder::new()
                .name("update-launch".into())
                .spawn(move || {
                    Child::start_recovery(&app, &job, &[mdcap_proto::args::UPDATE, CHECK_ARG])
                })
                .map_err(|error| error.to_string())?,
        );
        Ok(())
    }

    /// Take in what the child said, without waiting.
    pub fn poll(&mut self) -> Heard {
        let mut heard = Heard::default();
        // SAFETY: the thread handle is owned by the pending launch. Joining a signalled thread
        // does not wait.
        if self.launch.as_ref().is_some_and(|launch| unsafe {
            WaitForSingleObject(HANDLE(launch.as_raw_handle()), 0) == WAIT_OBJECT_0
        }) {
            self.adopt(&mut heard);
        }
        let Some(child) = &mut self.worker else {
            return heard;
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
            hear(&line, &mut heard);
        }
        if exited {
            let code = child.exit_code();
            if code != 0 {
                heard
                    .log
                    .push(format!("update check: exited with code {code}"));
            }
            self.worker = None;
        }
        heard
    }

    /// Finish the launch: this waits for the process to be created.
    fn adopt(&mut self, heard: &mut Heard) {
        match self.launch.take().map(JoinHandle::join) {
            Some(Ok(Ok(mut child))) => {
                child.close_input();
                child.read();
                self.worker = Some(child);
            }
            Some(Ok(Err(error))) => heard
                .log
                .push(format!("update check: could not start: {error}")),
            Some(Err(_)) => heard
                .log
                .push("update check: the launch thread panicked".into()),
            None => {}
        }
    }

    /// End the look because the resident quits.
    pub fn stop(&mut self) {
        self.once.take();
        self.adopt(&mut Heard::default());
        if let Some(mut child) = self.worker.take()
            && !child.has_exited()
        {
            child.kill();
            child.close_and_wait(1_000);
        }
    }
}

fn hear(line: &str, heard: &mut Heard) {
    match Event::decode(line) {
        Ok(Event::Newer(version)) => heard.newer = Some(version),
        Ok(Event::Diagnostic(detail)) => heard.log.push(detail),
        Err(error) => heard
            .log
            .push(format!("update check: an unreadable line: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_childs_lines_become_a_version_and_a_log() {
        let mut heard = Heard::default();
        hear(&Event::Newer("0.5.1".into()).encode(), &mut heard);
        hear(
            &Event::Diagnostic("Update check: x".into()).encode(),
            &mut heard,
        );
        hear("newer 0.5.2", &mut heard);
        assert_eq!(heard.newer.as_deref(), Some("0.5.1"));
        assert_eq!(heard.log.len(), 2);
        assert_eq!(heard.log[0], "Update check: x");
    }

    #[test]
    fn a_look_that_cannot_start_is_over_and_nothing_is_waited_on() {
        let job = Arc::new(Job::new().unwrap());
        let mut check = UpdateCheck::default();
        assert_eq!(check.wait_handles().count(), 0);
        check.once.decide(Some(true), true);
        check
            .start(Path::new("mdcap-nonexistent-update-fixture.exe"), &job)
            .unwrap();
        assert!(check.running() && !check.once.wanted());
        assert_eq!(check.wait_handles().count(), 1);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut log = Vec::new();
        while check.running() {
            assert!(std::time::Instant::now() < until);
            log.extend(check.poll().log);
        }
        assert!(log[0].contains("could not start"), "{log:?}");
        assert_eq!(check.wait_handles().count(), 0);
        check.stop();
    }
}
