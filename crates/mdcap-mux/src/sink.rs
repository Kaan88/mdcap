//! Ordered file writes for the recorder. One disk worker owns a [`FragmentFile`].
//! Take a [`FragmentBatch`] after each writer operation and send it on the same queue,
//! including batches with edits and no bytes.

use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;

use crate::fragment::{FragmentWriter, VideoDurationPatch};

/// The append bytes and any pending edits produced by one muxer operation.
pub struct FragmentBatch {
    bytes: Vec<u8>,
    patches: Vec<VideoDurationPatch>,
    remove_avc_colr: Option<u64>,
}

impl FragmentBatch {
    pub fn take(writer: &mut FragmentWriter, bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            patches: writer.take_video_duration_patches(),
            remove_avc_colr: writer.take_avc_colour_removal(),
        }
    }

    /// The bytes this batch appends (not counting its edits).
    pub fn byte_len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty() && self.patches.is_empty() && self.remove_avc_colr.is_none()
    }
}

/// The append and its timing boundaries are durable when the batch succeeds. Patch failures
/// can be logged and recording can continue. Scan derives the duration from those boundaries.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct WriteReport {
    pub failed_patches: usize,
    pub patch_sync_failed: bool,
}

/// Owns a new recording file. It uses an explicit write cursor for both appends and edits.
pub struct FragmentFile {
    file: File,
    end: u64,
    queued_patches: Vec<VideoDurationPatch>,
    append_failed: bool,
}

impl FragmentFile {
    /// Creates a new file, leaving any existing file alone.
    pub fn create(path: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self {
            file: OpenOptions::new().write(true).create_new(true).open(path)?,
            end: 0,
            queued_patches: Vec::new(),
            append_failed: false,
        })
    }

    /// The file handle originally created for this sink.
    pub fn file(&self) -> &File {
        &self.file
    }

    /// Writes and syncs the new boxes before applying their duration edits. A patch-only
    /// batch waits for the next append, which carries its replacement timing boundary.
    /// After an append or append-sync failure, the file can be recovered and the sink must
    /// be discarded.
    pub fn write_batch(&mut self, batch: FragmentBatch) -> io::Result<WriteReport> {
        if self.append_failed {
            return Err(io::Error::other(
                "recording file previously failed to append",
            ));
        }
        self.queued_patches.extend(batch.patches);
        if let Some(offset) = batch.remove_avc_colr {
            // The first byte already hides the colour box, even if a kill interrupts the
            // rename. Keep its size and payload so no previously written offsets move.
            // Flush the rename before publishing any newly incompatible samples.
            let edit = if offset.checked_add(4).is_some_and(|end| end <= self.end) {
                self.file
                    .seek(SeekFrom::Start(offset))
                    .and_then(|_| self.file.write_all(b"free"))
                    .and_then(|_| self.file.sync_data())
            } else {
                Err(io::Error::other("H.264 colour edit lies outside the file"))
            };
            if let Err(error) = edit {
                self.append_failed = true;
                return Err(error);
            }
        }
        if batch.bytes.is_empty() {
            return Ok(WriteReport::default());
        }
        let prior_end = self.end;
        let next_end = prior_end
            .checked_add(batch.bytes.len() as u64)
            .ok_or_else(|| io::Error::other("recording file length overflow"))?;
        let append = self
            .file
            .seek(SeekFrom::Start(prior_end))
            .and_then(|_| self.file.write_all(&batch.bytes))
            .and_then(|_| self.file.sync_data());
        if let Err(err) = append {
            self.append_failed = true;
            return Err(err);
        }
        self.end = next_end;

        let mut report = WriteReport::default();
        let mut attempted = false;
        for patch in self.queued_patches.drain(..) {
            if patch
                .offset
                .checked_add(4)
                .is_none_or(|end| end > prior_end)
            {
                report.failed_patches += 1;
                continue;
            }
            attempted = true;
            let edit = self
                .file
                .seek(SeekFrom::Start(patch.offset))
                .and_then(|_| self.file.write_all(&patch.duration.to_be_bytes()));
            report.failed_patches += usize::from(edit.is_err());
        }
        report.patch_sync_failed = attempted && self.file.sync_data().is_err();
        Ok(report)
    }
}

#[cfg(test)]
#[path = "sink_tests.rs"]
mod tests;
