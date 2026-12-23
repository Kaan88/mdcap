//! Runs the one-shot library cleanup role for the resident, which never loads the library.
//!
//! The decision and the events are [`crate::cleanup::Due`]. Here is the single slot of the
//! cleaner process: started on a thread of its own (creating a process can wait on a virus
//! scanner), read without waiting, and cleared when the process has exited. Nothing here has a
//! timer: the loop is woken by the handles in [`Cleanup::wait_handles`] and by the events that
//! ask for a pass.
//!
//! None of this is needed for safety. The role reads the user's decision itself before it
//! deletes anything, yields to every foreground role, and may be killed at any point.

use std::{
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
    sync::Arc,
    thread::JoinHandle,
};

use windows::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0},
    System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
};

use super::{
    Owned,
    child::{Child, Job},
};
use crate::cleanup::Due;

/// The resident's cleaner.
pub struct Cleanup {
    pub due: Due,
    /// The role's arguments; `None` for a named run without a library, which cleans nothing.
    args: Option<Vec<String>>,
    launch: Option<JoinHandle<Result<Child, String>>>,
    worker: Option<Child>,
    /// A recorder that is still leaving. The pass that is owed waits for its exit.
    recorder: Option<Owned>,
}

impl Cleanup {
    /// The cleaner of the default resident, or of a named one with its own library.
    pub fn new(instance: Option<&str>, library: Option<&Path>) -> Self {
        let clean = || vec![String::from(mdcap_proto::args::CLEAN)];
        let args = match (instance, library) {
            (None, None) => Some(clean()),
            (Some(instance), Some(library)) => library.to_str().map(|library| {
                let mut args = clean();
                args.extend(["--library", library, "--instance", instance].map(String::from));
                args
            }),
            _ => None,
        };
        Self {
            due: Due::default(),
            args,
            launch: None,
            worker: None,
            recorder: None,
        }
    }

    /// The process of the cleaner that runs now.
    pub fn pid(&self) -> Option<u32> {
        self.worker.as_ref().map(|child| child.pid)
    }

    /// Whether the slot is taken.
    pub fn running(&self) -> bool {
        self.launch.is_some() || self.worker.is_some()
    }

    /// Whether a pass is owed and the slot is free for it.
    pub fn ready(&self) -> bool {
        self.due.wanted() && self.args.is_some() && !self.running()
    }

    /// The handles the loop waits on: none unless a pass runs or is held up by a recorder.
    pub fn wait_handles(&self) -> impl Iterator<Item = HANDLE> {
        self.launch
            .iter()
            .map(|launch| HANDLE(launch.as_raw_handle()))
            .chain(
                self.worker
                    .iter()
                    .flat_map(|child| child.wait_handles().into_iter().map(|(handle, _)| handle)),
            )
            .chain(self.recorder.iter().map(Owned::raw))
    }

    /// Hold the pass that is owed until this recorder process has exited. A recorder closes
    /// its pipe before it has left, so its last snapshot comes too early.
    pub fn wait_for_recorder(&mut self, pid: Option<u32>) {
        if self.recorder.is_none() {
            // SAFETY: only asks for permission to wait on the process.
            self.recorder = pid
                .and_then(|pid| unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.ok())
                .map(Owned)
                // One that has exited already would wake the loop over and over.
                .filter(|process| !signalled(process));
        }
    }

    /// Start the pass that is owed. Call it only with a free slot.
    pub fn start(&mut self, app: &Path, job: &Arc<Job>) -> Result<(), String> {
        self.recorder = None;
        self.due.take();
        let Some(args) = self.args.clone() else {
            return Ok(());
        };
        let app: PathBuf = app.to_path_buf();
        let job = Arc::clone(job);
        self.launch = Some(
            std::thread::Builder::new()
                .name("cleanup-launch".into())
                .spawn(move || {
                    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
                    Child::start_recovery(&app, &job, &args)
                })
                .map_err(|error| error.to_string())?,
        );
        Ok(())
    }

    /// Take in what the cleaner did, without waiting; the lines for the log.
    pub fn poll(&mut self) -> Vec<String> {
        let mut log = Vec::new();
        if self.recorder.as_ref().is_some_and(signalled) || !self.due.wanted() {
            self.recorder = None;
        }
        // SAFETY: the thread handle is owned by the pending launch. Joining a signalled thread
        // does not wait.
        if self.launch.as_ref().is_some_and(|launch| unsafe {
            WaitForSingleObject(HANDLE(launch.as_raw_handle()), 0) == WAIT_OBJECT_0
        }) {
            self.adopt(&mut log);
        }
        let Some(child) = &mut self.worker else {
            return log;
        };
        let exited = child.has_exited();
        if exited {
            log.extend(child.drain_now());
        } else if child.read_ready() {
            log.extend(child.collect());
        }
        if exited {
            let code = child.exit_code();
            log.push(format!(
                "cleanup: pid {} exited with code {code}",
                child.pid
            ));
            self.worker = None;
        }
        log
    }

    /// Finish the launch: this waits for the process to be created.
    fn adopt(&mut self, log: &mut Vec<String>) {
        match self.launch.take().map(JoinHandle::join) {
            Some(Ok(Ok(mut child))) => {
                child.close_input();
                child.read();
                log.push(format!("cleanup: started pid {}", child.pid));
                self.worker = Some(child);
            }
            Some(Ok(Err(error))) => log.push(format!("cleanup: could not start: {error}")),
            Some(Err(_)) => log.push("cleanup: the launch thread panicked".into()),
            None => {}
        }
    }

    /// End a running pass because the resident quits. A deletion it was in the middle of is
    /// finished or dropped by the next pass.
    pub fn stop(&mut self) -> Vec<String> {
        let mut log = Vec::new();
        self.recorder = None;
        self.adopt(&mut log);
        if let Some(mut child) = self.worker.take()
            && !child.has_exited()
        {
            child.kill();
            child.close_and_wait(1_000);
            log.push(format!("cleanup: ended pid {} to quit", child.pid));
        }
        log
    }
}

fn signalled(process: &Owned) -> bool {
    // SAFETY: a zero-time wait on a handle we own.
    unsafe { WaitForSingleObject(process.raw(), 0) == WAIT_OBJECT_0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_run_cleans_only_the_library_it_was_given() {
        let args =
            |instance, library: Option<&str>| Cleanup::new(instance, library.map(Path::new)).args;
        assert_eq!(args(None, None).unwrap(), ["clean"]);
        assert_eq!(
            args(Some("run"), Some("a library")).unwrap(),
            ["clean", "--library", "a library", "--instance", "run"]
        );
        // Never the user's own library for a run that was not given one.
        assert_eq!(args(Some("run"), None), None);
        assert_eq!(args(None, Some("a library")), None);
    }

    #[test]
    fn nothing_is_waited_on_while_no_pass_is_owed() {
        let mut cleanup = Cleanup::new(None, None);
        assert_eq!(cleanup.wait_handles().count(), 0);
        cleanup.due.ask();
        cleanup.due.decide(true);
        assert!(cleanup.ready());
        assert_eq!(cleanup.wait_handles().count(), 0);
        cleanup.wait_for_recorder(Some(std::process::id()));
        assert_eq!(cleanup.wait_handles().count(), 1);
        // Turned off: the recorder is not waited for any longer.
        cleanup.due.decide(false);
        assert!(cleanup.poll().is_empty());
        assert_eq!(cleanup.wait_handles().count(), 0);
    }

    #[test]
    fn a_pass_that_cannot_start_leaves_the_slot_free() {
        let job = Arc::new(Job::new().unwrap());
        let mut cleanup = Cleanup::new(None, None);
        cleanup.due.decide(true);
        cleanup.due.ask();
        cleanup
            .start(Path::new("mdcap-nonexistent-cleanup-fixture.exe"), &job)
            .unwrap();
        assert!(cleanup.running());
        // Asked again while the slot is taken: owed, but not ready.
        cleanup.due.ask();
        assert!(!cleanup.ready());
        let log = cleanup.stop();
        assert!(log[0].contains("could not start"), "{log:?}");
        assert!(!cleanup.running());
        assert!(cleanup.ready());
    }
}
