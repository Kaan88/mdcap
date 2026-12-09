//! One startup pass in a separate process from the tray and recorder.

use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs::OpenOptions,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use mdcap_library::{SystemFreeSpace, recover_recordings};
use mdcap_model::ids::CaptureId;
use mdcap_proto::{exit, recovery::Event};

const BUDGET: Duration = Duration::from_secs(300);

pub fn run(mut args: impl Iterator<Item = OsString>) -> i32 {
    let mut library = None;
    let mut instance = None;
    while let Some(flag) = args.next() {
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
    if instance.is_some() && library.is_none() {
        return exit::BAD_ARGUMENTS;
    }
    let mut out = io::stdout().lock();
    let result = library
        .map_or_else(mdcap_library::default_root, Ok)
        .and_then(|root| recover(&root, instance.as_deref(), &mut out));
    match result {
        Ok(()) => exit::OK,
        Err(error) => {
            let _ = emit(&mut out, Event::Diagnostic(error.to_string()));
            exit::FAILED
        }
    }
}

fn recover(root: &Path, instance: Option<&str>, out: &mut impl Write) -> io::Result<()> {
    let (mutex, pipe) = mdcap_capture::recorder_names(instance)?;
    if mdcap_capture::recorder_exists(&mutex)? {
        return Ok(());
    }
    // Honor a live pipe even during process teardown or when the singleton is unavailable.
    match mdcap_capture::connect_recorder(&pipe, 0) {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) if error.kind() == io::ErrorKind::TimedOut => return Ok(()),
        Err(error) => return Err(error),
    }
    // A recorder can start after the probes. R3b's exclusive per-take marker lease is the
    // authority for each take, including takes held in another instance or Windows session.
    let report = recover_recordings(root, &SystemFreeSpace, Instant::now() + BUDGET)?;
    for item in report.recovered {
        emit(out, Event::Recovered(item.id))?;
    }
    if report.timed_out {
        emit(
            out,
            Event::Diagnostic("startup recovery reached its deadline".into()),
        )?;
    }
    emit_new_issues(root, report.unrecoverable, out)
}

fn emit(out: &mut impl Write, event: Event) -> io::Result<()> {
    out.write_all(event.encode().as_bytes())?;
    out.flush()
}

fn emit_new_issues(
    root: &Path,
    issues: Vec<(CaptureId, String)>,
    out: &mut impl Write,
) -> io::Result<()> {
    if issues.is_empty() {
        return Ok(());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("recording-recovery-notices.txt"))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(std::fs::TryLockError::Error(error)) => return Err(error),
    }
    let mut seen = BTreeSet::new();
    for line in BufReader::new(&mut file).lines() {
        if let Some(id) = CaptureId::parse(&line?) {
            seen.insert(id);
        }
    }
    let mut received = Vec::new();
    for (id, detail) in issues {
        if seen.insert(id) {
            emit(out, Event::Unrecoverable { id, detail })?;
            received.push(id);
        }
    }
    if !received.is_empty() {
        // A separator also makes an interrupted final write safe to append to.
        writeln!(file)?;
        for id in received {
            writeln!(file, "{id}")?;
        }
        file.sync_all()?;
    }
    Ok(())
}
