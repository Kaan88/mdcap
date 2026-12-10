//! `mdcap-app complete`: the work after a recording is durable, in a process of its own.
//!
//! The recorder journals `Finished` with the intent `export.pending`, reports the recording as
//! published and exits. On the way it starts this process detached and never waits for it, so
//! the next recording can start at once. The process makes the clip's thumbnail, copies the
//! clip to the user's Videos folder and opens the editor. Each step is independent: a frame
//! that cannot be made is only logged, a copy that cannot be made now stays pending for the
//! next time a recording starts, and the editor opens whatever the copy did.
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

use mdcap_library::{ExportOutcome, SystemFreeSpace, THUMBNAIL};
use mdcap_model::ids::CaptureId;
use mdcap_proto::{args, exit};
use std::{
    ffi::OsString,
    io,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

/// No console, and below normal priority: completion must not slow a recording.
const DETACHED: u32 = 0x0000_0008;
const BELOW_NORMAL: u32 = 0x0000_4000;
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
    destination: PathBuf,
    editor: bool,
    instance: Option<String>,
}

impl Settings {
    fn new(root: &Path, instance: Option<String>, editor: bool) -> io::Result<Self> {
        Ok(match instance {
            // A test recorder's helper keeps everything inside the library it was given.
            Some(_) => Self {
                destination: root.join("exports"),
                editor: false,
                instance,
            },
            None => Self {
                destination: mdcap_library::default_recording_folder()?,
                editor,
                instance,
            },
        })
    }
}

/// Starts the completion process of one recording. It is detached from the recorder and
/// inherits none of its handles; this returns as soon as the process exists.
pub(crate) fn spawn(
    root: &Path,
    id: CaptureId,
    instance: Option<&str>,
    editor: bool,
) -> io::Result<Child> {
    let mut job = vec![String::from("--id"), id.to_text()];
    if !editor {
        job.push(String::from("--no-editor"));
    }
    start(root, instance, &job)
}

/// Starts one retry pass, each time a recorder starts.
pub(crate) fn spawn_retry(root: &Path, instance: Option<&str>) -> io::Result<Child> {
    start(root, instance, &[String::from("--retry")])
}

fn start(root: &Path, instance: Option<&str>, job: &[String]) -> io::Result<Child> {
    let mut command = Command::new(std::env::current_exe()?);
    command.arg(args::COMPLETE).arg("--library").arg(root);
    if let Some(instance) = instance {
        command.arg("--instance").arg(instance);
    }
    command
        .args(job)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED | BELOW_NORMAL)
        .spawn()
}

/// What the recorder calls once a recording is published: start the completion process, which
/// ends by opening the recording in the editor. When the process cannot be started the
/// recording is still safe in the library, so this only says so.
pub(crate) fn launch(root: &Path, id: CaptureId, instance: Option<&str>) {
    if let Err(error) = spawn(root, id, instance, true) {
        log(root, &format!("Cannot start the completion of {id}: {error}"));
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
        Job::Frame(id) => folder(&root, id)
            .and_then(|directory| mdcap_library::recording_thumbnail(&root, &directory, id)),
        Job::One(id) => Settings::new(&root, instance, opens_editor).and_then(|settings| {
            let directory = folder(&root, id)?;
            let make_frame = |id| frame(&root, id, settings.instance.as_deref());
            let open_editor = |id| editor(&root, id);
            complete(&root, &directory, id, &settings, &make_frame, &open_editor)
        }),
        Job::Retry => {
            Settings::new(&root, instance, opens_editor).and_then(|settings| retry(&root, &settings))
        }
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
            Some("--instance") => options.instance = value(),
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

/// Completes one recording in order: the frame, the folder copy, then the editor.
fn complete(
    root: &Path,
    directory: &Path,
    id: CaptureId,
    settings: &Settings,
    frame: &impl Fn(CaptureId) -> io::Result<()>,
    editor: &impl Fn(CaptureId) -> io::Result<()>,
) -> io::Result<()> {
    let mut notices = coordinate(
        &|line| log(root, &format!("{id}: {line}")),
        settings.editor,
        directory.join(THUMBNAIL).is_file(),
        || frame(id),
        // The finish writes the intent; this is a second chance when that write failed.
        || mdcap_library::mark_export_pending(directory).and_then(|()| export(root, directory, id, settings)),
        || editor(id),
    );
    for notice in notices.drain(..) {
        notify(settings.instance.as_deref(), notice);
    }
    Ok(())
}

/// The order of one completion, with each step given as a function so the order can be
/// tested: the frame, the copy, then the editor. Returns at most one notice, and only for the
/// copy: a frame or an editor that cannot be made is only logged.
fn coordinate(
    log: &impl Fn(&str),
    editor_wanted: bool,
    thumbnail_exists: bool,
    frame: impl FnOnce() -> io::Result<()>,
    export: impl FnOnce() -> io::Result<ExportOutcome>,
    editor: impl FnOnce() -> io::Result<()>,
) -> Vec<Notice> {
    if !thumbnail_exists && let Err(error) = frame() {
        log(&format!("thumbnail: {error}"));
    }
    let notice = match export() {
        Ok(ExportOutcome::Exported(_) | ExportOutcome::NotPending) => None,
        Ok(ExportOutcome::Pending) => {
            log("not copied to the Videos folder: not enough space; it will be tried again");
            Some(Notice::LowSpace)
        }
        Err(error) => {
            log(&format!("folder copy: {error}"));
            Some(Notice::Failed)
        }
    };
    if editor_wanted && let Err(error) = editor() {
        log(&format!("editor: {error}"));
    }
    notice.into_iter().collect()
}

fn export(root: &Path, directory: &Path, id: CaptureId, settings: &Settings) -> io::Result<ExportOutcome> {
    let capture = mdcap_library::capture_by_id(root, id)?
        .ok_or_else(|| io::Error::other("Recording missing from the journal"))?;
    let stem = mdcap_library::recording_export_stem(&capture)?;
    mdcap_library::export_recording(
        root,
        directory,
        id,
        &settings.destination,
        &stem,
        &SystemFreeSpace,
    )
}

/// One pass over what earlier completions left undone. A failure with one recording is logged
/// and the pass goes on.
fn retry(root: &Path, settings: &Settings) -> io::Result<()> {
    let mut frames = 0;
    for pending in mdcap_library::pending_completions(root)? {
        // A pass asks the shell for a few frames only; the rest wait for a later pass.
        if pending.thumbnail && frames < RETRY_FRAMES {
            frames += 1;
            // One attempt under a time limit. A second failure is recorded, so a clip the
            // shell can never frame is not asked for at every start.
            if let Err(error) = frame(root, pending.id, settings.instance.as_deref()) {
                log(root, &format!("{}: thumbnail: {error}", pending.id));
                if let Err(error) = mdcap_library::mark_thumbnail_unavailable(&pending.directory) {
                    log(root, &format!("{}: thumbnail marker: {error}", pending.id));
                }
            }
        }
        // Only an intent that already exists is carried out; none is written here.
        if pending.export
            && let Err(error) = export(root, &pending.directory, pending.id, settings)
        {
            log(root, &format!("{}: pending folder copy: {error}", pending.id));
        }
    }
    Ok(())
}

/// Asks for one frame in a child process and ends that process when the shell takes too long.
fn frame(root: &Path, id: CaptureId, instance: Option<&str>) -> io::Result<()> {
    let job = [
        String::from("--thumbnail"),
        String::from("--id"),
        id.to_text(),
    ];
    let mut child = start(root, instance, &job)?;
    let finished = mdcap::sys::child::wait_exit(&child, FRAME_LIMIT)?;
    if !finished {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the shell gave no frame in time",
        ));
    }
    match child.wait()?.success() {
        true => Ok(()),
        false => Err(io::Error::other("no frame; see the completion log")),
    }
}

/// Opens the recording in the editor, in a process of its own that inherits no handles.
fn editor(root: &Path, id: CaptureId) -> io::Result<()> {
    let child = Command::new(std::env::current_exe()?)
        .arg(args::UI)
        .arg("--open")
        .arg(id.to_text())
        .arg("--library")
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED)
        .spawn()?;
    // Let the editor come to the front, when this process may hand that right on.
    mdcap::sys::single::allow_foreground(child.id());
    Ok(())
}

/// Asks the resident to show a completion notice. A test instance has no resident to ask.
fn notify(instance: Option<&str>, notice: Notice) {
    use mdcap::{
        args::{self, Request},
        sys::single,
    };
    let (_, title) = args::names(instance);
    let request = match notice {
        Notice::LowSpace => Request::CompletionLowSpace,
        Notice::Failed => Request::CompletionFailed,
    };
    if let Some(window) = single::find(&title, 0) {
        let _ = single::send(window, &request);
    }
}

#[cfg(test)]
#[path = "completion_tests.rs"]
mod tests;
