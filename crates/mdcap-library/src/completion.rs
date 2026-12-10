//! Durable, retryable flat copies of finished recordings.
use crate::{
    CLIP_FILE, FreeSpace, append, journal_tail, recording::lock_journal, sync_dir, write_through,
};
use mdcap_model::{
    ids::CaptureId,
    journal::{self, CaptureKind, Record},
};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

const PENDING: &str = "export.pending";
const MARGIN: u64 = 64 << 20;

/// An export is either durable or has been left pending for a future attempt.
#[derive(Debug, PartialEq, Eq)]
pub enum ExportOutcome {
    Exported(PathBuf),
    Pending,
}

/// Persist the need for a folder copy before resolving or accessing the destination.
pub fn mark_export_pending(directory: &Path) -> io::Result<()> {
    let pending = directory.join(PENDING);
    if !pending.exists() {
        match write_through(directory, &pending, b"pending\n", false, false) {
            Ok(()) => sync_dir(directory)?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Finished recordings with pending completion work, for an on-demand retry.
pub fn pending_recording_exports(root: &Path) -> io::Result<Vec<(CaptureId, PathBuf)>> {
    let bytes = match fs::read(root.join("journal.txt")) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let replay = journal::replay(&String::from_utf8_lossy(&bytes));
    if replay.newer_than_known {
        return Err(io::Error::other(
            "The capture journal belongs to a newer mdcap",
        ));
    }
    let mut pending = Vec::new();
    for capture in replay
        .captures
        .iter()
        .filter(|c| c.kind == CaptureKind::Recording && c.finished.is_some())
    {
        if let Some(clip) = crate::recording_clip(root, capture.id)?
            && clip.is_file()
            && let Some(directory) = clip.parent()
            && (directory.join(PENDING).is_file() || !directory.join("thumb.png").is_file())
        {
            pending.push((capture.id, directory.to_owned()));
        }
    }
    Ok(pending)
}

/// Copy a finished recording to an injected destination. Call on a worker.
/// `stem` is the desired filename without the `.mp4` extension.
pub fn export_recording(
    root: &Path,
    directory: &Path,
    id: CaptureId,
    destination: &Path,
    stem: &str,
    space: &dyn FreeSpace,
) -> io::Result<ExportOutcome> {
    export_with(root, directory, id, destination, stem, space, || Ok(()))
}

fn export_with(
    root: &Path,
    directory: &Path,
    id: CaptureId,
    destination: &Path,
    stem: &str,
    space: &dyn FreeSpace,
    after_publish: impl Fn() -> io::Result<()>,
) -> io::Result<ExportOutcome> {
    if stem.is_empty() || stem.contains(['/', '\\', '\n', '\r', '\0']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid recording name",
        ));
    }
    let _lock = lock_journal(root)?;
    if crate::recording::discard_pending(root, id)? {
        return Err(io::Error::other("Recording discard is pending"));
    }
    let (_, bytes) = crate::journal(root)?;
    let replay = journal::replay(&String::from_utf8_lossy(&bytes));
    if replay.newer_than_known {
        return Err(io::Error::other(
            "The capture journal belongs to a newer mdcap",
        ));
    }
    let capture = replay
        .get(id)
        .filter(|c| c.kind == CaptureKind::Recording && c.finished.is_some())
        .ok_or_else(|| io::Error::other("Finished recording not found"))?;
    let pending = directory.join(PENDING);
    if let Some(path) = &capture.copied_to {
        let _ = fs::remove_file(&pending);
        return Ok(ExportOutcome::Exported(PathBuf::from(path)));
    }
    let clip = directory.join(CLIP_FILE);
    let length = fs::metadata(&clip)?.len();
    mark_export_pending(directory)?;
    fs::create_dir_all(destination)?;
    let data = fs::read_to_string(&pending)?;
    let mut intent = Intent::parse(&data)?;
    if intent.is_none() {
        if space.free_bytes(destination)? < length.saturating_add(MARGIN) {
            return Ok(ExportOutcome::Pending);
        }
        let (stage, mut output) =
            crate::create_sibling_temp(destination, false, &crate::NEXT_TEMP)?;
        let copy = (|| {
            let mut input = File::open(&clip)?;
            io::copy(&mut input, &mut output)?;
            output.sync_all()?;
            Ok::<_, io::Error>(())
        })();
        if let Err(e) = copy {
            let _ = fs::remove_file(&stage);
            return Err(e);
        }
        let identity = identity(&output)?;
        drop(output);
        sync_dir(destination)?;
        let stage_name = stage
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| io::Error::other("Invalid stage name"))?
            .to_owned();
        intent = Some(Intent {
            stage: stage_name,
            target: String::new(),
            identity,
        });
    }
    let mut intent = intent.expect("created above");
    let stage = destination.join(&intent.stage);
    loop {
        if !intent.target.is_empty() {
            let target = destination.join(&intent.target);
            if let Ok(file) = File::open(&target)
                && identity(&file)? == intent.identity
            {
                let (mut journal, tail) = journal_tail(root)?;
                append(
                    &mut journal,
                    &tail,
                    [Record::Exported {
                        id,
                        path: target.to_string_lossy().into_owned(),
                        extra: vec![],
                    }],
                )?;
                let _ = fs::remove_file(&stage);
                let _ = fs::remove_file(&pending);
                return Ok(ExportOutcome::Exported(target));
            }
        }
        let file = File::open(&stage)?;
        if identity(&file)? != intent.identity {
            return Err(io::Error::other("Export stage changed"));
        }
        drop(file);
        let mut n = 1u32;
        let target = loop {
            let name = if n == 1 {
                format!("{stem}.mp4")
            } else {
                format!("{stem} ({n}).mp4")
            };
            if !destination.join(&name).exists() {
                break name;
            }
            n = n
                .checked_add(1)
                .ok_or_else(|| io::Error::other("Too many recording copies"))?;
        };
        intent.target = target;
        write_through(directory, &pending, intent.encode().as_bytes(), true, false)?;
        sync_dir(directory)?;
        match crate::publish(&stage, &destination.join(&intent.target), false) {
            Ok(()) => {
                sync_dir(destination)?;
                after_publish()?;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

struct Intent {
    stage: String,
    target: String,
    identity: (u64, u128),
}
impl Intent {
    fn encode(&self) -> String {
        format!(
            "{}\n{}\n{}\n{}\n",
            self.stage, self.target, self.identity.0, self.identity.1
        )
    }
    fn parse(data: &str) -> io::Result<Option<Self>> {
        if data == "pending\n" {
            return Ok(None);
        }
        let mut lines = data.lines();
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "Invalid export intent");
        let stage = lines.next().ok_or_else(bad)?.to_owned();
        let target = lines.next().ok_or_else(bad)?.to_owned();
        let volume = lines.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
        let file = lines.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
        if lines.next().is_some()
            || !stage.starts_with(".mdcap-")
            || [&stage, &target]
                .iter()
                .any(|s| s.contains(['/', '\\', '\0']))
        {
            return Err(bad());
        }
        Ok(Some(Self {
            stage,
            target,
            identity: (volume, file),
        }))
    }
}

#[cfg(windows)]
fn identity(file: &File) -> io::Result<(u64, u128)> {
    crate::disk::file_identity(file)
}
#[cfg(not(windows))]
fn identity(file: &File) -> io::Result<(u64, u128)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok((meta.dev(), u128::from(meta.ino())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RecordingStart, start_recording};
    use mdcap_model::{geom::Rect, names::Fields};
    use std::sync::atomic::{AtomicU32, Ordering};
    struct Space(u64);
    impl FreeSpace for Space {
        fn free_bytes(&self, _: &Path) -> io::Result<u64> {
            Ok(self.0)
        }
    }
    struct Fixture {
        root: PathBuf,
        dir: PathBuf,
        dest: PathBuf,
        id: CaptureId,
    }
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let root = std::env::temp_dir().join(format!(
                "mdcap-export-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let start = start_recording(
                &root,
                &RecordingStart {
                    time_ms: 100,
                    fields: Fields::default(),
                    region: Rect::new(0, 0, 10, 10),
                    source: "test",
                    extra_meta: "",
                },
            )
            .unwrap();
            fs::write(start.directory.join(CLIP_FILE), b"recording bytes").unwrap();
            {
                let _lock = lock_journal(&root).unwrap();
                let (mut journal, tail) = journal_tail(&root).unwrap();
                append(
                    &mut journal,
                    &tail,
                    [Record::Finished {
                        id: start.id,
                        duration_ms: 100,
                        bytes: 15,
                        extra: vec![],
                    }],
                )
                .unwrap();
            }
            Self {
                dest: root.join("destination"),
                root,
                dir: start.directory.clone(),
                id: start.id,
            }
        }
        fn run(&self, space: u64) -> io::Result<ExportOutcome> {
            export_recording(
                &self.root,
                &self.dir,
                self.id,
                &self.dest,
                "Screen Recording 2026-12-10 120000",
                &Space(space),
            )
        }
        fn count_events(&self) -> usize {
            fs::read_to_string(self.root.join("journal.txt")).unwrap().lines().filter(|line| matches!(journal::decode_line(line), Ok(Record::Exported { id, .. }) if id == self.id)).count()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
    #[test]
    fn low_space_is_pending_then_retries() {
        let f = Fixture::new();
        assert_eq!(f.run(0).unwrap(), ExportOutcome::Pending);
        assert!(f.dir.join(PENDING).is_file());
        assert_eq!(
            pending_recording_exports(&f.root).unwrap(),
            vec![(f.id, f.dir.clone())]
        );
        assert_eq!(f.count_events(), 0);
        assert!(matches!(
            f.run(u64::MAX).unwrap(),
            ExportOutcome::Exported(_)
        ));
        assert_eq!(f.count_events(), 1);
    }
    #[test]
    fn existing_name_is_not_overwritten_and_repeated_completion_exports_once() {
        let f = Fixture::new();
        fs::create_dir_all(&f.dest).unwrap();
        let existing = f.dest.join("Screen Recording 2026-12-10 120000.mp4");
        fs::write(&existing, b"other").unwrap();
        let first = f.run(u64::MAX).unwrap();
        assert!(
            matches!(&first, ExportOutcome::Exported(p) if p.ends_with("Screen Recording 2026-12-10 120000 (2).mp4"))
        );
        assert_eq!(f.run(u64::MAX).unwrap(), first);
        assert_eq!(fs::read(existing).unwrap(), b"other");
        assert_eq!(f.count_events(), 1);
    }
    #[test]
    fn publication_before_journal_is_reconciled_without_second_copy() {
        let f = Fixture::new();
        let result = export_with(
            &f.root,
            &f.dir,
            f.id,
            &f.dest,
            "clip",
            &Space(u64::MAX),
            || Err(io::Error::other("crash")),
        );
        assert!(result.is_err());
        assert_eq!(f.count_events(), 0);
        assert!(matches!(
            export_recording(&f.root, &f.dir, f.id, &f.dest, "clip", &Space(u64::MAX)).unwrap(),
            ExportOutcome::Exported(_)
        ));
        assert_eq!(f.count_events(), 1);
        assert_eq!(fs::read_dir(&f.dest).unwrap().count(), 1);
    }
    #[test]
    fn inaccessible_destination_preserves_original_and_pending() {
        let f = Fixture::new();
        fs::write(&f.dest, b"not a directory").unwrap();
        assert!(f.run(u64::MAX).is_err());
        assert_eq!(fs::read(f.dir.join(CLIP_FILE)).unwrap(), b"recording bytes");
        assert!(f.dir.join(PENDING).is_file());
        assert_eq!(f.count_events(), 0);
    }
    #[test]
    fn access_denied_is_left_pending_for_retry() {
        struct Denied;
        impl FreeSpace for Denied {
            fn free_bytes(&self, _: &Path) -> io::Result<u64> {
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
            }
        }
        let f = Fixture::new();
        let error = export_recording(&f.root, &f.dir, f.id, &f.dest, "clip", &Denied).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(f.dir.join(PENDING).is_file());
        assert_eq!(fs::read(f.dir.join(CLIP_FILE)).unwrap(), b"recording bytes");
        assert_eq!(f.count_events(), 0);
        assert!(matches!(
            f.run(u64::MAX).unwrap(),
            ExportOutcome::Exported(_)
        ));
    }
}
