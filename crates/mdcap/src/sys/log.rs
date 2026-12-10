//! Writing the resident's log file, with the rotation [`crate::logline`] decides.
//!
//! [`Log::line`] only stamps the line and puts it in a queue in memory; nothing touches the disk
//! there, so a hotkey's path from the counter reading to the `shot` line on the pipe has no file
//! work in it. The resident's loop calls [`Log::flush`] after it has finished handling each
//! message or child event, which writes the queued lines (opening, appending and closing the file,
//! so no handle is held while idle). Lines therefore still appear only when something happened;
//! there is no timer and no writer thread.
//!
//! When the file would pass the cap it is rotated to `<name>.old.log`. If that rotation fails (the
//! old copy cannot be removed, or the file cannot be renamed, say because another program holds
//! it), lines are dropped instead of written past the cap, and the next line that can be written
//! is preceded by how many were dropped.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::logline::{self, CAP, Dropped, Write};

/// The log file, its one older copy, and the lines not yet written.
pub struct Log {
    path: PathBuf,
    old: PathBuf,
    queue: Vec<String>,
    dropped: Dropped,
    cap: u64,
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
            cap: CAP,
        }
    }

    /// Queue one line, stamped with the local time now. Nothing is written until [`Log::flush`].
    pub fn line(&mut self, text: &str) {
        self.queue.push(logline::line(super::local_stamp(), text));
    }

    /// Write the queued lines. A failure to write is ignored: the log must never stop the
    /// resident. The queue's memory is given back afterwards.
    pub fn flush(&mut self) {
        if self.queue.is_empty() {
            return;
        }
        let lines = std::mem::take(&mut self.queue);
        if let Some(dir) = self.path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        for line in lines {
            let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let (path, old) = (&self.path, &self.old);
            let decision = self.dropped.decide(size, line.len() as u64, self.cap, || {
                let removed = match fs::remove_file(old) {
                    Ok(()) => true,
                    Err(e) => e.kind() == std::io::ErrorKind::NotFound,
                };
                removed && fs::rename(path, old).is_ok()
            });
            let Write::Append(note) = decision else { continue };
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&self.path) {
                if let Some(note) = note {
                    let _ = f.write_all(logline::line(super::local_stamp(), &note).as_bytes());
                }
                let _ = f.write_all(line.as_bytes());
            }
        }
    }
}
