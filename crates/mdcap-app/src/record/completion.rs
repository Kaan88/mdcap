//! One-shot work after the finished clip is durable.
use mdcap_library::{ExportOutcome, SystemFreeSpace};
use mdcap_model::ids::CaptureId;
use std::{
    io,
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

pub(super) fn complete(root: &Path, directory: &Path, id: CaptureId) -> io::Result<()> {
    let mut errors = Vec::new();
    let thumbnail_dir = directory.to_owned();
    let (tx, rx) = mpsc::sync_channel(1);
    match std::thread::Builder::new()
        .name("record-thumbnail".into())
        .spawn(move || {
            let _ = tx.send(mdcap_library::recording_thumbnail(&thumbnail_dir));
        }) {
        Ok(_) => match rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => errors.push(format!("thumbnail: {error}")),
            Err(error) => errors.push(format!("thumbnail: {error}")),
        },
        Err(error) => errors.push(format!("thumbnail: {error}")),
    }
    let exported = export(root, directory, id);
    match exported {
        Ok(ExportOutcome::Exported(_)) => {}
        Ok(ExportOutcome::Pending) => {
            errors.push("folder copy is pending because space is low".into())
        }
        Err(error) => errors.push(format!("folder copy: {error}")),
    }
    let launch = (|| {
        // The UI is independent of the recorder and inherits no standard handles.
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        Command::new(std::env::current_exe()?)
            .arg("ui")
            .arg("--open")
            .arg(id.to_text())
            .arg("--library")
            .arg(root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS)
            .spawn()?;
        Ok::<_, io::Error>(())
    })();
    if let Err(error) = launch {
        errors.push(format!("editor: {error}"));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(errors.join("; ")))
    }
}

fn export(root: &Path, directory: &Path, id: CaptureId) -> io::Result<ExportOutcome> {
    mdcap_library::mark_export_pending(directory)?;
    let capture = mdcap_library::capture_by_id(root, id)?
        .ok_or_else(|| io::Error::other("Recording missing"))?;
    let f = mdcap_library::local_fields(capture.time_ms)?;
    let stem = format!(
        "Screen Recording {:04}-{:02}-{:02} {:02}{:02}{:02}",
        f.year, f.month, f.day, f.hour, f.minute, f.second
    );
    let destination = mdcap_library::default_recording_folder()?;
    mdcap_library::export_recording(root, directory, id, &destination, &stem, &SystemFreeSpace)
}

/// Retry on recorder startup, once, without a timer or poll loop.
#[cfg(not(test))]
pub(super) fn retry_pending(root: &Path) {
    match mdcap_library::pending_recording_exports(root) {
        Ok(pending) => {
            for (id, directory) in pending {
                if !directory.join("thumb.png").is_file()
                    && let Err(error) = mdcap_library::recording_thumbnail(&directory)
                {
                    eprintln!("record: pending thumbnail: {error}");
                }
                if let Err(error) = export(root, &directory, id) {
                    eprintln!("record: pending folder copy: {error}");
                }
            }
        }
        Err(error) => eprintln!("record: cannot list pending folder copies: {error}"),
    }
}
