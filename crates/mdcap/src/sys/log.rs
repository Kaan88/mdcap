//! Writing the resident's log file, with the rotation [`crate::logline`] decides.
//!
//! [`Log::line`] only stamps the line and puts it in a queue in memory; nothing touches the disk
//! there, so a hotkey's path from the counter reading to the `shot` line on the pipe has no file
//! work in it. The resident's loop calls [`Log::flush`] after it has finished handling each
//! message or child event, which hands the queued lines to a short-lived writer. The resident
//! waits on its thread handle while it runs and keeps no writer or log handle while idle.
//!
//! When the file would pass the cap it is rotated to `<name>.old.log`. If that rotation fails (the
//! old copy cannot be removed, or the file cannot be renamed, say because another program holds
//! it), lines are dropped instead of written past the cap, and the next line that can be written
//! is preceded by how many were dropped.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::WaitForSingleObject;

use crate::logline::{self, CAP, Dropped, Write};

/// The log file, its one older copy, and the lines not yet written.
pub struct Log {
    path: PathBuf,
    old: PathBuf,
    queue: Vec<String>,
    dropped: Dropped,
    worker: Option<JoinHandle<Dropped>>,
}

impl Log {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A log at `path`; the older copy is `path` with `.old.log` for its ending. The folder is
    /// made on the first write.
    pub fn new(path: PathBuf) -> Log {
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| String::from("resident"));
        let old = path.with_file_name(format!("{stem}.old.log"));
        Log {
            path,
            old,
            queue: Vec::new(),
            dropped: Dropped::default(),
            worker: None,
        }
    }

    /// Queue one line, stamped with the local time now. Nothing is written until [`Log::flush`].
    pub fn line(&mut self, text: &str) {
        self.queue.push(logline::line(super::local_stamp(), text));
    }

    /// Schedule the queued lines and collect a finished writer without waiting for disk I/O.
    pub fn flush(&mut self) {
        // SAFETY: this is a zero-time wait on our own thread handle.
        if self
            .wait_handle()
            .is_some_and(|handle| unsafe { WaitForSingleObject(handle, 0) == WAIT_OBJECT_0 })
        {
            self.join_writer();
        }
        if self.worker.is_some() || self.queue.is_empty() {
            return;
        }
        let lines = std::mem::take(&mut self.queue);
        let lost = lines.len() as u64;
        let (path, old, dropped) = (self.path.clone(), self.old.clone(), self.dropped);
        match thread::Builder::new()
            .name("resident-log".into())
            .spawn(move || Self::write_lines(&path, &old, lines, dropped))
        {
            Ok(writer) => self.worker = Some(writer),
            Err(_) => self.dropped.0 = self.dropped.0.saturating_add(lost),
        }
    }

    pub fn wait_handle(&self) -> Option<HANDLE> {
        self.worker
            .as_ref()
            .map(|worker| HANDLE(worker.as_raw_handle()))
    }

    fn join_writer(&mut self) {
        if let Some(worker) = self.worker.take()
            && let Ok(dropped) = worker.join()
        {
            self.dropped = dropped;
        }
    }

    pub fn finish(&mut self) {
        self.join_writer();
        if self.queue.is_empty() {
            return;
        }
        self.dropped = Self::write_lines(
            &self.path,
            &self.old,
            std::mem::take(&mut self.queue),
            self.dropped,
        );
    }

    fn write_lines(path: &Path, old: &Path, lines: Vec<String>, mut dropped: Dropped) -> Dropped {
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        for line in lines {
            let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            let decision = dropped.decide(size, line.len() as u64, CAP, || {
                let removed = match fs::remove_file(old) {
                    Ok(()) => true,
                    Err(e) => e.kind() == std::io::ErrorKind::NotFound,
                };
                removed && fs::rename(path, old).is_ok()
            });
            let Write::Append(note) = decision else {
                continue;
            };
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
                if let Some(note) = note {
                    let _ = f.write_all(logline::line(super::local_stamp(), &note).as_bytes());
                }
                let _ = f.write_all(line.as_bytes());
            }
        }
        dropped
    }
}
