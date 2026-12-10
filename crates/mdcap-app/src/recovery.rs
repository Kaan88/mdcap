//! One startup pass in a separate process from the tray and recorder.

use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, Write},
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
    // Recovered clips are copied to the user's Videos folder only for the user's own library
    // (or, for a test instance, into its own library). Another library named without an
    // instance is recovered but not completed.
    let complete = instance.is_some() || library.is_none();
    let mut out = io::stdout().lock();
    let result = library
        .map_or_else(mdcap_library::default_root, Ok)
        .and_then(|root| recover(&root, instance.as_deref(), complete, &mut out));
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
) -> io::Result<()> {
    let (mutex, pipe) = mdcap_capture::recorder_names(instance)?;
    if mdcap_capture::recorder_exists(&mutex)? {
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
            return emit(
                out,
                Event::Diagnostic(
                    "startup recovery deferred while the recorder control pipe is live".into(),
                ),
            );
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) if error.kind() == io::ErrorKind::TimedOut => {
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
    let report = recover_recordings(root, &SystemFreeSpace, Instant::now() + BUDGET)?;
    // A recovered clip is completed like any other, in the process of its own and at low
    // priority. Nobody asked to see it, so no editor opens; the tray offers it instead.
    for item in report.recovered {
        if complete
            && let Err(error) = crate::completion::spawn(root, item.id, instance, false)
        {
            emit(
                out,
                Event::Diagnostic(format!("{}: cannot start completion: {error}", item.id)),
            )?;
        }
        let label = mdcap_library::local_fields(item.id.time_ms()).map_or_else(
            |_| item.id.to_text(),
            |local| {
                format!(
                    "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                    local.year, local.month, local.day, local.hour, local.minute, local.second
                )
            },
        );
        emit(out, Event::Recovered(item.id, label))?;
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
    let path = root.join("recording-recovery-notices.txt");
    if issues.is_empty() && !path.try_exists()? {
        return Ok(());
    }
    // A separate lock keeps the deduplication serialized across a state-file replacement.
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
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
    for (id, detail) in issues {
        if seen.insert(id) {
            emit(out, Event::Unrecoverable { id, detail })?;
        }
    }
    let new: String = seen.into_iter().map(|id| format!("{id}\n")).collect();
    if new != old {
        let temp = path.with_extension("new");
        let mut file = fs::File::create(&temp)?;
        file.write_all(new.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(temp, path)?;
    }
    Ok(())
}
