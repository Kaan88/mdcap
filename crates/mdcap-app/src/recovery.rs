//! One startup pass in a separate process from the tray and recorder.

use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

use mdcap_library::{
    SystemFreeSpace, acknowledge_recovery_offers, pending_recovery_offers,
    recover_startup_recordings,
};
use mdcap_model::ids::CaptureId;
use mdcap_proto::{
    exit,
    recovery::{ACKNOWLEDGED, Event, OFFER_ACK_ARG},
};

const BUDGET: Duration = Duration::from_secs(300);
const ACK_WAIT: Duration = Duration::from_secs(30);

pub fn run(mut args: impl Iterator<Item = OsString>) -> i32 {
    let mut library = None;
    let mut instance = None;
    let mut offer_ack = false;
    let mut no_completion = false;
    while let Some(flag) = args.next() {
        if flag == OFFER_ACK_ARG && !offer_ack {
            offer_ack = true;
            continue;
        }
        if flag == "--no-completion" && !no_completion {
            no_completion = true;
            continue;
        }
        match (flag.to_str(), args.next()) {
            (Some("--library"), Some(value)) if library.is_none() => {
                library = Some(PathBuf::from(value))
            }
            (Some("--instance"), Some(value)) if instance.is_none() => match value.into_string() {
                Ok(value) => instance = Some(value),
                Err(_) => return exit::BAD_ARGUMENTS,
            },
            _ => return exit::BAD_ARGUMENTS,
        }
    }
    // A named helper is for isolated tests and must be given its own library.
    if instance.is_some() && library.is_none() || no_completion && (instance.is_none() || offer_ack)
    {
        return exit::BAD_ARGUMENTS;
    }
    // Recovered clips are copied to the user's Videos folder only for the user's own library
    // (or, for a test instance, into its own library). Another library named without an
    // instance is recovered but not completed.
    let complete = !no_completion && (instance.is_some() || library.is_none());
    let mut out = io::stdout().lock();
    let result = library
        .map_or_else(mdcap_library::default_root, Ok)
        .and_then(|root| recover(&root, instance.as_deref(), complete, &mut out, offer_ack));
    match result {
        Ok(()) => exit::OK,
        Err(error) => {
            let _ = emit(&mut out, Event::Diagnostic(error.to_string()));
            exit::FAILED
        }
    }
}

fn recover(
    root: &Path,
    instance: Option<&str>,
    complete: bool,
    out: &mut impl Write,
    offer_ack: bool,
) -> io::Result<()> {
    let controls_notice = root.join("controls-failsafe-notice");
    let controls_pending = offer_ack && valid_controls_notice(&controls_notice).unwrap_or(false);
    let (mutex, pipe) = mdcap_capture::recorder_names(instance)?;
    if mdcap_capture::recorder_exists(&mutex)? {
        if controls_pending {
            return offer_controls_notice(out, &controls_notice);
        }
        return emit(
            out,
            Event::Diagnostic(
                "startup recovery deferred while the recorder singleton is live".into(),
            ),
        );
    }
    // Honor a live pipe even during process teardown or when the singleton is unavailable.
    match mdcap_capture::connect_recorder(&pipe, 0) {
        Ok(_) => {
            if controls_pending {
                return offer_controls_notice(out, &controls_notice);
            }
            return emit(
                out,
                Event::Diagnostic(
                    "startup recovery deferred while the recorder control pipe is live".into(),
                ),
            );
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) if error.kind() == io::ErrorKind::TimedOut => {
            if controls_pending {
                return offer_controls_notice(out, &controls_notice);
            }
            return emit(
                out,
                Event::Diagnostic(
                    "startup recovery deferred while the recorder control pipe is busy".into(),
                ),
            );
        }
        Err(error) => return Err(error),
    }
    // A recorder can start after the probes. R3b's exclusive per-take marker lease is the
    // authority for each take, including takes held in another instance or Windows session.
    let report = recover_startup_recordings(root, &SystemFreeSpace, BUDGET)?;
    let mut offered = Vec::new();
    let mut labels = BTreeSet::new();
    let pending = pending_recovery_offers(root)?;
    // A finished take whose completion launcher failed has no recovery offer. Its export
    // obligation (and any cleanup receipt) is still eligible for a quiet retry.
    if complete
        && pending.is_empty()
        && let Err(error) = crate::completion::spawn_retry(root, instance)
    {
        emit(
            out,
            Event::Diagnostic(format!("cannot start completion retry: {error}")),
        )?;
    }
    for (id, captured_at) in pending {
        // An earlier startup may have recovered this clip and exited before starting
        // completion. Replaying the offer also retries completion, without opening an editor.
        if complete && let Err(error) = crate::completion::spawn(root, id, instance, false) {
            emit(
                out,
                Event::Diagnostic(format!("{id}: cannot start completion: {error}")),
            )?;
        }
        if !offer_ack {
            continue;
        }
        let mut label = mdcap_library::local_fields(captured_at).map_or_else(
            |_| id.to_text(),
            |local| {
                format!(
                    "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                    local.year, local.month, local.day, local.hour, local.minute, local.second
                )
            },
        );
        if !labels.insert(label.clone()) {
            label.push_str(&format!(" ({id})"));
        }
        emit(out, Event::Recovered(id, label))?;
        offered.push(id);
    }
    for (id, detail) in report.retry {
        emit(
            out,
            Event::Diagnostic(format!("{id}: retry needed: {detail}")),
        )?;
    }
    for detail in report.diagnostics {
        emit(out, Event::Diagnostic(detail))?;
    }
    if report.timed_out {
        emit(
            out,
            Event::Diagnostic("startup recovery reached its deadline".into()),
        )?;
    }
    if !offer_ack {
        // A legacy resident has no acknowledgement path. Leave the offers for a capable tray.
        return Ok(());
    }
    let warnings = emit_new_issues(root, report.unrecoverable, out)?;
    if controls_pending {
        emit(out, Event::ControlsUnavailableStop)?;
    }
    if offered.is_empty() && warnings.is_empty() && !controls_pending {
        return Ok(());
    }
    emit(out, Event::OfferReady)?;
    if wait_for_acknowledgement(ACK_WAIT, read_acknowledgement)? {
        acknowledge_recovery_offers(root, &offered)?;
        if !warnings.is_empty() {
            update_seen_issues(root, &warnings)?;
        }
        if controls_pending {
            remove_controls_notice_best_effort(out, &controls_notice);
        }
    }
    Ok(())
}

fn offer_controls_notice(out: &mut impl Write, path: &Path) -> io::Result<()> {
    emit(out, Event::ControlsUnavailableStop)?;
    emit(out, Event::OfferReady)?;
    if wait_for_acknowledgement(ACK_WAIT, read_acknowledgement)? {
        remove_controls_notice_best_effort(out, path);
    }
    Ok(())
}

fn remove_controls_notice(path: &Path) -> io::Result<()> {
    if !valid_controls_notice(path)? {
        return Ok(());
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn valid_controls_notice(path: &Path) -> io::Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    const CONTENT: &[u8] = b"controls-unavailable-stop\n";
    if !metadata.is_file() || metadata.len() != CONTENT.len() as u64 {
        return Ok(false);
    }
    Ok(fs::read(path)? == CONTENT)
}

fn remove_controls_notice_best_effort(out: &mut impl Write, path: &Path) {
    if let Err(error) = remove_controls_notice(path) {
        let _ = emit(
            out,
            Event::Diagnostic(format!("could not remove controls notice: {error}")),
        );
    }
}

fn read_acknowledgement() -> io::Result<bool> {
    let mut ack = [0; ACKNOWLEDGED.len()];
    match io::stdin().lock().read_exact(&mut ack) {
        Ok(()) if ack == ACKNOWLEDGED.as_bytes() => Ok(true),
        Ok(()) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid recovery acknowledgement",
        )),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error),
    }
}

fn wait_for_acknowledgement(
    timeout: Duration,
    read: impl FnOnce() -> io::Result<bool> + Send + 'static,
) -> io::Result<bool> {
    let (send, receive) = mpsc::channel();
    // This is a one-shot child. On timeout the role returns and process exit closes stdin.
    std::thread::Builder::new()
        .name("recovery-ack".into())
        .spawn(move || {
            let _ = send.send(read());
        })?;
    match receive.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Ok(false),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(io::Error::other("recovery acknowledgement reader exited"))
        }
    }
}

#[cfg(test)]
#[test]
fn acknowledgement_wait_ends_even_when_the_input_stays_open() {
    let (release, blocked) = mpsc::channel();
    let acknowledged = wait_for_acknowledgement(Duration::from_millis(20), move || {
        let _ = blocked.recv();
        Ok(true)
    })
    .unwrap();
    assert!(!acknowledged);
    release.send(()).unwrap();
}

fn emit(out: &mut impl Write, event: Event) -> io::Result<()> {
    out.write_all(event.encode().as_bytes())?;
    out.flush()
}

fn emit_new_issues(
    root: &Path,
    issues: Vec<(CaptureId, String)>,
    out: &mut impl Write,
) -> io::Result<Vec<CaptureId>> {
    if issues.is_empty() && !root.join("recording-recovery-notices.txt").try_exists()? {
        return Ok(Vec::new());
    }
    let seen = match update_seen_issues(root, &[]) {
        Ok(seen) => seen,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            emit(out, Event::Diagnostic(error.to_string()))?;
            // No state was acknowledged. Leave these conditions eligible for the next pass.
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    let mut announced = BTreeSet::new();
    for (id, detail) in issues {
        if !seen.contains(&id) && announced.insert(id) {
            emit(out, Event::Unrecoverable { id, detail })?;
        }
    }
    Ok(announced.into_iter().collect())
}

fn update_seen_issues(root: &Path, acknowledged: &[CaptureId]) -> io::Result<BTreeSet<CaptureId>> {
    let path = root.join("recording-recovery-notices.txt");
    // A separate lock keeps the deduplication serialized across a state-file replacement.
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "recording recovery notice state is busy; warnings remain pending",
            ));
        }
        Err(std::fs::TryLockError::Error(error)) => return Err(error),
    }
    let old = match fs::read_to_string(&path) {
        Ok(old) => old,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let mut seen = BTreeSet::new();
    let tmp = root.join("tmp");
    for line in old.lines() {
        if let Some(id) = CaptureId::parse(line)
            && id.to_text() == line
            && tmp.join(format!("{id}.recording")).try_exists()?
        {
            seen.insert(id);
        }
    }
    for &id in acknowledged {
        if tmp.join(format!("{id}.recording")).try_exists()? {
            seen.insert(id);
        }
    }
    let new: String = seen.iter().map(|id| format!("{id}\n")).collect();
    if new != old {
        // The lock serializes writers. Create a new file so a stale temporary file
        // cannot redirect writes, and publish it with the library's write-through rename.
        let mut attempt = 0u64;
        let (temp, mut file) = loop {
            let temp = path.with_extension(format!("{}-{attempt}.new", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&temp) {
                Ok(file) => break (temp, file),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => attempt += 1,
                Err(error) => return Err(error),
            }
        };
        let written = file
            .write_all(new.as_bytes())
            .and_then(|()| file.sync_all());
        drop(file);
        if let Err(error) = written.and_then(|()| mdcap_library::replace_file(&temp, &path)) {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
    }
    Ok(seen)
}
