//! `mdcap-app complete`: the work after a recording is durable, in a process of its own.
//!
//! The recorder journals `Finished` with the export obligation, reports the recording as
//! published and exits. On the way it starts this process detached and never waits for it, so
//! the next recording can start at once. The process makes the clip's thumbnail, opens the
//! editor and then copies the clip to the user's Videos folder, so the editor never waits for
//! a long copy. Each step is independent: a frame that cannot be made is only logged, a copy
//! that cannot be made now stays pending for the next time a recording starts.
//!
//! Every process here is started outside the starter's job where the job allows it, with no
//! inherited handle: a recovery pass started by the tray would otherwise have its completions
//! killed with it, and a caller reading the recovery's output would wait for them.
//!
//! Usage: `mdcap-app complete --library <dir> (--id <id> | --retry) [--instance <name>]`
//!
//! - `--id` completes one recording. With `--thumbnail` it only makes the frame: the
//!   completion runs the shell's thumbnail provider in a child it can end when the shell hangs.
//! - `--retry` makes one pass over what earlier completions left undone. It asks nothing of
//!   the tray, opens no editor and never marks a recording as owed a copy.
//! - `--instance` names a test recorder. Such a helper keeps everything inside the library it
//!   is given: the copy goes to `<library>\exports`, no editor opens and no notice is sent.
//!
//! Failures are appended to `<library>/completion.log`: a detached process has no standard
//! output to write to.

use mdcap::sys::child::{Priority, Process};
use mdcap_library::{ExportLock, ExportOutcome, SystemFreeSpace, THUMBNAIL};
use mdcap_model::ids::CaptureId;
use mdcap_proto::{args, exit};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    time::Duration,
};

/// How long the shell has to give a frame before its process is ended.
const FRAME_LIMIT: Duration = Duration::from_secs(3);
/// Frames one retry pass asks for at most, so a library of clips without one (recorded
/// before thumbnails existed) is worked through over several starts, never in one.
const RETRY_FRAMES: usize = 4;

/// What one completion asks the tray to show. There is at most one per recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    /// The folder's volume had no room for the copy.
    LowSpace,
    /// The copy failed for another reason, which is in the completion log.
    Failed,
    /// The recording's folder is on a network share, which gets no copies.
    NetworkFolder,
}

enum Job {
    /// Thumbnail, folder copy and editor of one recording.
    One(CaptureId),
    /// Only the thumbnail of one recording.
    Frame(CaptureId),
    /// One pass over everything left undone.
    Retry,
}

struct Options {
    root: PathBuf,
    instance: Option<String>,
    job: Job,
    /// Whether the recording is opened in the editor afterwards.
    editor: bool,
}

/// Where one completion copies to, and whether it opens the editor.
struct Settings {
    editor: bool,
    instance: Option<String>,
}

impl Settings {
    fn new(instance: Option<String>, editor: bool, root: &Path) -> Self {
        let defaults = mdcap_model::settings::Settings::default();
        let settings = mdcap_settings::Store::for_run(Some(root), instance.as_deref())
            .and_then(|store| store.load_logged(|warning| log(root, warning)))
            .unwrap_or_else(|error| {
                log(root, &format!("Settings: {error}"));
                defaults
            });
        Self {
            editor: editor && instance.is_none() && !settings.silent_recording_stop,
            instance,
        }
    }
}

/// Starts the completion process of one recording. It is detached from the recorder and
/// inherits none of its handles; this returns as soon as the process exists.
pub(crate) fn spawn(
    root: &Path,
    id: CaptureId,
    instance: Option<&str>,
    editor: bool,
) -> io::Result<Process> {
    let mut job = vec![String::from("--id"), id.to_text()];
    if !editor {
        job.push(String::from("--no-editor"));
    }
    let foreground = editor && instance.is_none();
    let mut child = start(root, instance, &job, foreground)?;
    if foreground {
        // The recorder can transfer its foreground permission after a Stop on the bar.
        let _ = mdcap::sys::single::allow_foreground(child.pid);
        child.resume()?;
    }
    Ok(child)
}

/// Starts one retry pass, each time a recorder starts.
pub(crate) fn spawn_retry(root: &Path, instance: Option<&str>) -> io::Result<Process> {
    start(root, instance, &[String::from("--retry")], false)
}

/// A completion child, at below normal priority: completion must not slow a recording.
fn start(
    root: &Path,
    instance: Option<&str>,
    job: &[String],
    suspended: bool,
) -> io::Result<Process> {
    let mut arguments = vec![
        String::from(args::COMPLETE),
        String::from("--library"),
        text(root)?,
    ];
    if let Some(instance) = instance {
        arguments.extend([String::from("--instance"), String::from(instance)]);
    }
    arguments.extend_from_slice(job);
    Process::start(
        &std::env::current_exe()?,
        &arguments,
        Priority::Background,
        suspended,
    )
}

/// A path as a command-line argument.
fn text(path: &Path) -> io::Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "The path is not Unicode"))
}

/// What the recorder calls once a recording is published: start the completion process, which
/// ends by opening the recording in the editor. When the process cannot be started the
/// recording is still safe in the library, so this only says so.
pub(crate) fn launch(root: &Path, id: CaptureId, instance: Option<&str>, editor: bool) {
    if let Err(error) = spawn(root, id, instance, editor) {
        log(
            root,
            &format!("Cannot start the completion of {id}: {error}"),
        );
        notify(instance, Notice::Failed);
    }
}

/// Appends one line to the library's completion log.
pub(crate) fn log(root: &Path, line: &str) {
    mdcap_library::completion_log(root, line);
}

pub(crate) fn run(arguments: impl IntoIterator<Item = OsString>) -> i32 {
    let Ok(options) = parse(arguments) else {
        return exit::BAD_ARGUMENTS;
    };
    let Options {
        root,
        instance,
        job,
        editor: opens_editor,
    } = options;
    let done = match job {
        // The frame alone needs no destination folder.
        Job::Frame(id) => folder(&root, id).and_then(|directory| {
            let Some(_attempt) = mdcap_library::claim_thumbnail(&root, &directory, id)? else {
                return Ok(());
            };
            mdcap_library::recording_thumbnail(&root, &directory, id).inspect_err(|_| {
                if let Err(error) = mdcap_library::note_thumbnail_failure(&root, &directory, id) {
                    log(&root, &format!("{id}: thumbnail count: {error}"));
                }
            })
        }),
        Job::One(id) => (|| {
            let settings = Settings::new(instance, opens_editor, &root);
            let directory = folder(&root, id)?;
            let make_frame = |id| make_frame(&root, &directory, id, settings.instance.as_deref());
            let open_editor = |id| editor(&root, id, settings.instance.as_deref());
            complete(&root, &directory, id, &settings, &make_frame, &open_editor)?;
            retry(&root, &settings, Some(id))
        })(),
        Job::Retry => retry(&root, &Settings::new(instance, opens_editor, &root), None),
    };
    if let Err(error) = done {
        log(&root, &error.to_string());
        return exit::FAILED;
    }
    exit::OK
}

fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Options, ()> {
    let mut options = Options {
        root: PathBuf::new(),
        instance: None,
        job: Job::Retry,
        editor: true,
    };
    let mut id = None;
    let mut retry = false;
    let mut frame = false;
    let mut no_editor = false;
    let mut arguments = arguments.into_iter();
    while let Some(flag) = arguments.next() {
        let mut value = || arguments.next().and_then(|value| value.into_string().ok());
        match flag.to_str() {
            Some("--library") => options.root = PathBuf::from(value().ok_or(())?),
            Some("--instance") if options.instance.is_none() => {
                let instance = value().ok_or(())?;
                if !mdcap::args::valid_instance(&instance) {
                    return Err(());
                }
                options.instance = Some(instance);
            }
            Some("--thumbnail") if id.is_none() && !retry => frame = true,
            Some("--id") if id.is_none() && !retry => {
                id = value().and_then(|text| CaptureId::parse(&text))
            }
            Some("--retry") if id.is_none() && !frame => retry = true,
            Some("--no-editor") => no_editor = true,
            _ => return Err(()),
        }
    }
    options.editor = !no_editor;
    options.job = match (id, retry, frame, no_editor) {
        (Some(id), false, true, false) => Job::Frame(id),
        (Some(id), false, false, _) => Job::One(id),
        (None, true, false, false) => Job::Retry,
        _ => return Err(()),
    };
    if options.root.as_os_str().is_empty() {
        Err(())
    } else {
        Ok(options)
    }
}

/// The capture folder of a recording that is in the journal.
fn folder(root: &Path, id: CaptureId) -> io::Result<PathBuf> {
    mdcap_library::recording_clip(root, id)?
        .and_then(|clip| clip.parent().map(Path::to_path_buf))
        .ok_or_else(|| io::Error::other(format!("Recording {id} is not in the library")))
}

/// Completes one recording in order: the frame, the editor, then the folder copy.
fn complete(
    root: &Path,
    directory: &Path,
    id: CaptureId,
    settings: &Settings,
    frame: &impl Fn(CaptureId) -> io::Result<()>,
    editor: &(impl Fn(CaptureId) -> io::Result<()> + Sync),
) -> io::Result<()> {
    if !directory.join(THUMBNAIL).is_file()
        && let Err(error) = frame(id)
    {
        log(root, &format!("{id}: thumbnail: {error}"));
    }
    let mut held = None;
    std::thread::scope(|scope| {
        let worker = settings.editor.then(|| scope.spawn(|| editor(id)));
        let mut notices = coordinate(
            &|line| log(root, &format!("{id}: {line}")),
            false,
            true,
            || Ok(()),
            || Ok(()),
            || {
                let lock = held.insert(ExportLock::acquire(root)?);
                export(lock, root, directory, id)
            },
        );
        for notice in notices.drain(..) {
            notify(settings.instance.as_deref(), notice);
        }
        let result = if let Some(lock) = held {
            drain_exports(&lock, root, Some(id))
        } else {
            Ok(())
        };
        if let Some(worker) = worker
            && let Ok(Err(error)) = worker.join()
        {
            log(root, &format!("{id}: editor: {error}"));
        }
        result
    })?;
    Ok(())
}

/// The order of one completion, with each step given as a function so the order can be
/// tested: the frame (at most a few seconds), the editor, then the copy, which may take
/// minutes at background priority. Returns at most one notice, and only for the copy: a frame
/// or an editor that cannot be made is only logged.
fn coordinate(
    log: &impl Fn(&str),
    editor_wanted: bool,
    thumbnail_exists: bool,
    frame: impl FnOnce() -> io::Result<()>,
    editor: impl FnOnce() -> io::Result<()>,
    export: impl FnOnce() -> io::Result<ExportOutcome>,
) -> Vec<Notice> {
    if !thumbnail_exists && let Err(error) = frame() {
        log(&format!("thumbnail: {error}"));
    }
    if editor_wanted && let Err(error) = editor() {
        log(&format!("editor: {error}"));
    }
    let notice = match export() {
        Ok(
            ExportOutcome::Exported(_)
            | ExportOutcome::NotPending
            | ExportOutcome::DeferredForRecording,
        ) => None,
        // Listed in the main window and Settings, with "Copy now": no balloon of its own.
        Ok(ExportOutcome::DeferredDestination) => {
            log(
                "folder copy: the folder chosen when it was recorded can't be verified; it waits for you in Settings",
            );
            None
        }
        Ok(ExportOutcome::Pending) => {
            log("not copied to the Videos folder: not enough space; it will be tried again");
            Some(Notice::LowSpace)
        }
        Err(error) => {
            log(&format!("folder copy: {error}"));
            (error.kind() != io::ErrorKind::TimedOut).then_some(Notice::Failed)
        }
    };
    notice.into_iter().collect()
}

fn export(
    lock: &ExportLock,
    root: &Path,
    directory: &Path,
    id: CaptureId,
) -> io::Result<ExportOutcome> {
    // Copied or discarded already: retire the marker even when the folder-copy record is
    // missing or can't be read, or the recording would be kept for ever.
    if let Some(done) = mdcap_library::retire_inactive(lock, root, directory, id)? {
        return Ok(done);
    }
    let Some(destination) = mdcap_library::CopyDestination::read(directory)? else {
        return Ok(ExportOutcome::NotPending);
    };
    let capture = mdcap_library::capture_by_id(root, id)?
        .ok_or_else(|| io::Error::other("Recording missing from the journal"))?;
    let stem = mdcap_library::recording_export_stem_with_template(&capture, &destination.template)?;
    mdcap_library::export_recording(
        lock,
        root,
        directory,
        id,
        &destination,
        &stem,
        &SystemFreeSpace,
    )
}

/// One pass over what earlier completions left undone. A failure with one recording is logged
/// and the pass goes on.
fn retry(root: &Path, settings: &Settings, completed: Option<CaptureId>) -> io::Result<()> {
    let mut pending = mdcap_library::pending_completions(root)?;
    pending.retain(|pending| Some(pending.id) != completed);
    // A pass asks the shell for a few frames only; the rest wait for a later pass.
    for pending in pending
        .iter()
        .filter(|pending| pending.thumbnail)
        .take(RETRY_FRAMES)
    {
        if mdcap_library::recording_in_progress(root)? {
            return Ok(());
        }
        if let Err(error) = make_frame(
            root,
            &pending.directory,
            pending.id,
            settings.instance.as_deref(),
        ) {
            log(root, &format!("{}: thumbnail: {error}", pending.id));
        }
    }
    if completed.is_some()
        || (!pending.iter().any(|pending| pending.export)
            && !mdcap_library::has_export_receipts(root)?)
    {
        return Ok(());
    }
    // Copies wait while another export runs (it does the work) and while a recording is
    // being made (it needs the space and the disk).
    if mdcap_library::recording_in_progress(root)? {
        return Ok(());
    }
    match ExportLock::acquire(root) {
        Ok(lock) => drain_exports(&lock, root, None),
        Err(error) if error.kind() == io::ErrorKind::TimedOut => {
            log(root, &format!("retrying folder copies: {error}"));
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// The lock holder checks again after its last copy. A waiter can time out while we are
/// blocked on a destination, and its durable obligation will still be picked up here.
fn drain_exports(lock: &ExportLock, root: &Path, first: Option<CaptureId>) -> io::Result<()> {
    if mdcap_library::recording_in_progress(root)? {
        return Ok(());
    }
    if let Err(error) = mdcap_library::sweep_export_stages(lock, root) {
        log(root, &format!("leftover copies: {error}"));
    }
    let mut seen = first.into_iter().collect::<BTreeSet<_>>();
    loop {
        let pending: Vec<_> = mdcap_library::pending_completions(root)?
            .into_iter()
            .filter(|candidate| candidate.export && seen.insert(candidate.id))
            .collect();
        if pending.is_empty() {
            return Ok(());
        }
        for pending in pending {
            if mdcap_library::recording_in_progress(root)? {
                return Ok(());
            }
            match export(lock, root, &pending.directory, pending.id) {
                Ok(ExportOutcome::DeferredForRecording) => return Ok(()),
                Ok(ExportOutcome::Pending) => log(
                    root,
                    &format!(
                        "{}: pending folder copy: still not enough space",
                        pending.id
                    ),
                ),
                Ok(_) => {}
                Err(error) => {
                    log(
                        root,
                        &format!("{}: pending folder copy: {error}", pending.id),
                    );
                    if error.kind() == io::ErrorKind::TimedOut {
                        return Ok(());
                    }
                }
            }
        }
    }
}

fn make_frame(
    root: &Path,
    directory: &Path,
    id: CaptureId,
    instance: Option<&str>,
) -> io::Result<()> {
    if mdcap_library::thumbnail_needed(directory)?
        && let Err(error) = frame(root, id, instance)
    {
        if error.kind() == io::ErrorKind::TimedOut
            && let Err(count_error) = mdcap_library::note_thumbnail_timeout(root, directory, id)
        {
            log(
                root,
                &format!("{id}: thumbnail timeout count: {count_error}"),
            );
        }
        return Err(error);
    }
    Ok(())
}

/// Asks for one frame in a child process and ends that process when the shell takes too long.
/// The child claims and counts real provider failures. Killing it on timeout releases
/// the claim without consuming an attempt, since the machine may simply be busy.
fn frame(root: &Path, id: CaptureId, instance: Option<&str>) -> io::Result<()> {
    let job = [
        String::from("--thumbnail"),
        String::from("--id"),
        id.to_text(),
    ];
    let child = start(root, instance, &job, false)?;
    if !child.wait(FRAME_LIMIT)? {
        child.kill();
        let _ = child.wait(FRAME_LIMIT);
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the shell gave no frame in time",
        ));
    }
    match child.exit_code()? {
        0 => Ok(()),
        _ => Err(io::Error::other("no frame; see the completion log")),
    }
}

/// Opens the recording in the editor at normal priority (this process runs below it), in a
/// process of its own that inherits no handle. It is started suspended so the resident, which
/// or this process can hand it the right to come to the foreground before its window exists.
fn editor(root: &Path, id: CaptureId, instance: Option<&str>) -> io::Result<()> {
    editor_with(root, id, instance, &std::env::current_exe()?, || {}).map(|_| ())
}

fn editor_with(
    root: &Path,
    id: CaptureId,
    instance: Option<&str>,
    app: &Path,
    mut waiting: impl FnMut(),
) -> io::Result<Option<u32>> {
    // A completion can outlive its recorder. Wait until the resident has finished any later
    // capture before starting an editor that may take foreground or appear in captured pixels.
    let (_, title) = mdcap::args::names(instance);
    let pid = std::process::id();
    let signal = mdcap_capture::Signal::named(&format!("Local\\mdcap-editor-ready-{pid}"))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(30 * 60);
    let resident = std::cell::Cell::new(None);
    let deferred = match wait_for_editor(
        || {
            let window = mdcap::sys::single::find(&title, 0);
            resident.set(window);
            window.and_then(|window| {
                mdcap::sys::single::send_result(window, &mdcap::args::Request::EditorReady(pid))
            })
        },
        || {
            waiting();
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let resident_pid = resident.get().map_or(0, mdcap::sys::single::window_pid);
            if left.is_zero() {
                return Ok(Some(false));
            }
            signal.wait_timeout_or_process_exit(
                resident_pid,
                left.as_millis().min(u128::from(u32::MAX - 1)) as u32,
            )
        },
    )? {
        Some(deferred) => deferred,
        None => {
            log(
                root,
                &format!("{id}: skipped automatic editor after 30 minute deferral"),
            );
            return Ok(None);
        }
    };
    if deferred {
        let journal = std::fs::read(root.join("journal.txt"))?;
        let replay = mdcap_model::journal::replay(&String::from_utf8_lossy(&journal));
        if newer_finished_recording(&replay.captures, id) {
            log(root, &format!("{id}: skipped older deferred editor"));
            return Ok(None);
        }
    }
    let mut arguments = vec![
        String::from(args::UI),
        String::from("--open"),
        id.to_text(),
        String::from("--library"),
        text(root)?,
    ];
    if let Some(instance) = instance {
        arguments.extend(["--instance".to_owned(), instance.to_owned()]);
    }
    let mut child = Process::start(app, &arguments, Priority::Normal, true)?;
    if !mdcap::sys::single::allow_foreground(child.pid) {
        let _ = request(instance, &mdcap::args::Request::Foreground(child.pid));
    }
    child.resume()?;
    Ok(Some(child.pid))
}

fn editor_is_busy(answer: Option<usize>) -> bool {
    answer == Some(2)
}
fn newer_finished_recording(captures: &[mdcap_model::journal::Capture], id: CaptureId) -> bool {
    captures.iter().any(|c| {
        c.kind == mdcap_model::journal::CaptureKind::Recording && c.finished.is_some() && c.id > id
    })
}
fn wait_for_editor(
    mut answer: impl FnMut() -> Option<usize>,
    mut wait: impl FnMut() -> io::Result<Option<bool>>,
) -> io::Result<Option<bool>> {
    let mut deferred = false;
    while editor_is_busy(answer()) {
        deferred = true;
        match wait()? {
            Some(true) => {}
            Some(false) => return Ok(None),
            None => return Ok(Some(deferred)),
        }
    }
    Ok(Some(deferred))
}

/// Asks the resident to show a completion notice.
pub(crate) fn notify_uncertain(instance: Option<&str>) {
    eprintln!("{}", crate::folder_copy::UNCERTAIN);
    notify(instance, Notice::Failed);
}

/// The recording's folder is on a network share: it stays in the library only.
pub(crate) fn notify_network_folder(instance: Option<&str>) {
    eprintln!("{}", mdcap_library::NETWORK_FOLDER_REFUSED);
    notify(instance, Notice::NetworkFolder);
}

fn notify(instance: Option<&str>, notice: Notice) {
    use mdcap::args::Request;
    let _ = request(
        instance,
        &match notice {
            Notice::LowSpace => Request::CompletionLowSpace,
            Notice::Failed => Request::CompletionFailed,
            Notice::NetworkFolder => Request::CompletionNetworkFolder,
        },
    );
}

/// Sends a request to the resident of this instance, when it runs. A test instance has none.
fn request(instance: Option<&str>, request: &mdcap::args::Request) -> bool {
    use mdcap::{args, sys::single};
    let (_, title) = args::names(instance);
    single::find(&title, 0).is_some_and(|window| single::send(window, request))
}

#[cfg(test)]
#[path = "completion_tests.rs"]
mod tests;
