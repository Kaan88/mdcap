//! Taking captures out of the library: what the Library view's Copy, Save as, drag and the rest
//! do, for one capture or many, opened or not. A screenshot leaves through the same checks as from
//! the editor (`deliver::output_pixels`); a recording leaves as the file it is.

use super::{
    commands::Command,
    deliver::{self, output_pixels},
    *,
};
use mdcap_library::{HistoryEntry, handoff};
use std::collections::BTreeSet;

/// What came of it: a line for the toast, and a line for each that failed.
#[derive(Default)]
pub(super) struct Taken {
    said: Option<String>,
    failed: Vec<String>,
    drag: Option<(u64, Vec<Ready>)>,
    /// At least one was pinned to the screen.
    pinned: bool,
}

/// Where Save as puts them.
enum Destination {
    /// The file the person named, and whether they agreed to replace one.
    File(PathBuf, bool),
    Folder(PathBuf),
}

/// A file another program may be given. A staged one is pinned until this is dropped.
enum Ready {
    Staged(handoff::Handoff),
    File(PathBuf),
}

impl Ready {
    fn path(&self) -> &Path {
        match self {
            Self::Staged(staged) => staged.path(),
            Self::File(path) => path,
        }
    }
}

impl Shell {
    /// Does what a command says with these captures. The page gives only captures with files.
    pub(super) fn take_out(&mut self, cx: &mut Cx<'_, Msg>, command: Command, ids: Vec<CaptureId>) {
        if self.library.taking {
            self.library.take_next = Some((command, ids));
            return;
        }
        let Some(entries) = self.leaving_entries(cx, &ids, command.delivers()) else {
            return;
        };
        let destination = if command == Command::SaveAs {
            match self.choose_destination(cx, &entries) {
                Ok(Some(destination)) => Some(destination),
                Ok(None) => return,
                Err(error) => {
                    self.output_error = Some(error.to_string());
                    cx.request_redraw_all();
                    return;
                }
            }
        } else {
            None
        };
        let instance = self.instance.clone();
        self.carry(cx, move |root| match (command, destination) {
            (Command::SaveAs, Some(destination)) => save(root, &entries, &destination),
            (Command::Copy, _) => match entries.as_slice() {
                [one] if one.capture.kind == CaptureKind::Screenshot => copy_picture(root, one),
                _ => copy_files(root, &entries),
            },
            (Command::CopyFile, _) => copy_files(root, &entries),
            (Command::CopyPath, _) => copy_text(root, &entries, "Path", |path, _| path.into()),
            (Command::CopyLink, _) => copy_text(root, &entries, "Markdown link", |path, entry| {
                mdcap_clip::link::markdown_image_link(path, &name(entry))
            }),
            (Command::ShowInFolder, _) => show_in_folder(root, &entries),
            (Command::Pin, _) => pin(root, instance.as_deref(), &entries),
            _ => Taken::default(),
        });
    }

    /// Offers these captures to other programs in one file drag, for as long as the button is
    /// held.
    pub(super) fn drag_out(&mut self, cx: &mut Cx<'_, Msg>, ids: Vec<CaptureId>) {
        // What is dragged is what was shown: a thumbnail made from other pixels stops it.
        let seen: Vec<_> = ids
            .iter()
            .map(|&id| {
                let (_, thumbnail) = self.history.thumbnails.finished(id)?;
                Some(thumbnail.clone())
            })
            .collect();
        let Some(entries) = self.leaving_entries(cx, &ids, true) else {
            return;
        };
        let gesture = self.drag_gesture;
        self.carry(cx, move |root| {
            let mut taken = Taken::default();
            let mut files = Vec::new();
            for (entry, seen) in entries.iter().zip(&seen) {
                match file(root, entry, seen.as_ref()) {
                    Ok(file) => files.push(file),
                    Err(error) => taken.failed.push(failure(entry, &error)),
                }
            }
            // Keep the handoffs pinned through the UI thread's OLE loop. Never
            // offer a partial selection.
            taken.drag = Some((gesture, files));
            taken
        });
    }

    /// The entries of captures that are to leave, or `None` when nothing can leave now. With
    /// `pixels` their pictures leave, which must be the ones on the screen.
    fn leaving_entries(
        &mut self,
        cx: &mut Cx<'_, Msg>,
        ids: &[CaptureId],
        pixels: bool,
    ) -> Option<Vec<HistoryEntry>> {
        if self.library.taking || self.closing.requested {
            return None;
        }
        self.output_error = None;
        let unsaved = pixels
            && matches!(&self.state, State::Screenshot(viewer) if viewer.dirty())
            && self.id.is_some_and(|id| ids.contains(&id));
        if unsaved {
            // Its last saved state would leave, not the one it was seen in.
            self.output_error =
                Some("The annotations of the open screenshot are not saved yet. Try again.".into());
            self.start_annotation_save(cx);
            cx.request_redraw_all();
            return None;
        }
        let entries: Vec<_> = ids
            .iter()
            .filter_map(|&id| self.history.entry(id).cloned())
            .collect();
        (!entries.is_empty()).then_some(entries)
    }

    fn choose_destination(
        &self,
        cx: &Cx<'_, Msg>,
        entries: &[HistoryEntry],
    ) -> io::Result<Option<Destination>> {
        let Some(parent) = reuse::hwnd(cx.window()) else {
            return Ok(None);
        };
        Ok(match entries {
            [one] if one.capture.kind == CaptureKind::Recording => {
                deliver::choose_export_path(parent, &recording_name(one))?
                    .map(|path| Destination::File(path, false))
            }
            [one] => deliver::choose_path(parent, one.capture.id)?
                .map(|(path, replace)| Destination::File(path, replace)),
            _ => deliver::choose_folder(parent, "Choose the folder to save the captures in")
                .map(Destination::Folder),
        })
    }

    /// Runs a job that takes captures out on a worker. One at a time; it always reports.
    fn carry(&mut self, cx: &mut Cx<'_, Msg>, job: impl FnOnce(&Path) -> Taken + Send + 'static) {
        let Ok(root) = self.root.as_ref().cloned() else {
            return;
        };
        self.library.taking = true;
        let proxy = cx.proxy();
        track_worker(std::thread::spawn(move || {
            let job = std::panic::AssertUnwindSafe(|| job(&root));
            let taken = std::panic::catch_unwind(job).unwrap_or_else(|_| Taken {
                failed: vec!["The captures could not be taken out: it failed unexpectedly".into()],
                ..Taken::default()
            });
            proxy.send(Msg::Library(library_view::Note::Taken(taken)));
        }));
        cx.request_redraw_all();
    }

    pub(super) fn taken(&mut self, cx: &mut Cx<'_, Msg>, mut taken: Taken) {
        self.library.taking = false;
        if let Some((gesture, files)) = taken.drag.take() {
            let can_drag =
                taken.failed.is_empty() && !self.closing.requested && self.output_close.is_none();
            if can_drag {
                if gesture == self.drag_gesture {
                    let paths: Vec<_> = files.iter().map(Ready::path).collect();
                    match mdcap_capture::drag_files(&paths) {
                        Ok(true) => {}
                        Ok(false) => taken.said = Some("Released too soon. Drag again.".into()),
                        Err(error) => taken.failed.push(format!("The drag failed: {error}")),
                    }
                } else {
                    taken.said = Some("Released too soon. Drag again.".into());
                }
            }
            // Windows ran the drag: no release of the button reached the window.
            self.library.page.press_ended();
            cx.forget_click();
        }
        self.output_error = match taken.failed.as_slice() {
            [] => None,
            [one] => Some(one.clone()),
            [first, rest @ ..] => Some(format!("{first} ({} more failed)", rest.len())),
        };
        let done = self.output_error.clone().map_or(Ok(String::new()), Err);
        let closer = self.close_after_output(taken.pinned, &done);
        if let Some(said) = taken.said {
            self.say(cx, said);
        }
        if let Some(closer) = closer {
            self.close_for(cx, closer);
        } else if let Some((command, ids)) = self.library.take_next.take() {
            self.take_out(cx, command, ids);
        }
    }
}

/// What a capture is called: its window's title, else its program.
fn name(entry: &HistoryEntry) -> String {
    let capture = &entry.capture;
    [capture.title.trim(), capture.app.trim()]
        .into_iter()
        .find(|text| !text.is_empty())
        .map_or_else(|| capture.id.to_text(), str::to_owned)
}

fn failure(entry: &HistoryEntry, error: &str) -> String {
    format!("\u{201c}{}\u{201d}: {error}", name(entry))
}

/// The user's own copy of a capture, while it is there.
fn folder_copy(entry: &HistoryEntry) -> Option<PathBuf> {
    let copy = PathBuf::from(entry.capture.copied_to.as_deref()?);
    (copy.is_absolute() && copy.is_file()).then_some(copy)
}

/// The name a recording is saved under: its folder copy's, or its title.
fn recording_name(entry: &HistoryEntry) -> String {
    let copy = entry.capture.copied_to.as_deref().map(Path::new);
    let stem = copy
        .and_then(Path::file_stem)
        .and_then(|stem| stem.to_str())
        .map_or_else(|| name(entry), str::to_owned);
    format!("{}.mp4", mdcap_model::names::sanitize(&stem))
}

/// The recording's own file: the user's copy, which has a name to recognise, or the library's.
fn recording(root: &Path, entry: &HistoryEntry) -> Result<PathBuf, String> {
    if entry.capture.finished.is_none() {
        return Err("the recording is not finished".into());
    }
    if let Some(copy) = folder_copy(entry) {
        return Ok(copy);
    }
    let clip = mdcap_library::recording_clip_for_entry(root, entry).map_err(|e| e.to_string())?;
    clip.filter(|clip| clip.is_file())
        .ok_or_else(|| "its file is missing".into())
}

fn verified(
    root: &Path,
    entry: &HistoryEntry,
) -> Result<mdcap_library::annotations::VerifiedOutput, String> {
    let source = mdcap_library::screenshot_source(entry).map_err(|e| e.to_string())?;
    output_pixels(root, &source, None).map_err(|e| e.to_string())
}

/// Whether a thumbnail shows exactly these pixels.
pub(super) fn is_seen(
    now: &mdcap_library::annotations::VerifiedOutput,
    seen: &thumbnails::Thumbnail,
) -> io::Result<bool> {
    let shown = &seen.image;
    Ok(seen.base == Some(now.base_digest()?)
        && grid::cut_thumbnail(now.image(), seen.want).is_some_and(|now| {
            (now.width, now.height, &now.rgba) == (shown.width, shown.height, &shown.rgba)
        }))
}

/// A file of the capture as it is now, for the clipboard or a drag. With `seen`, the thumbnail it
/// was picked by, its pixels must still be those.
fn file(
    root: &Path,
    entry: &HistoryEntry,
    seen: Option<&thumbnails::Thumbnail>,
) -> Result<Ready, String> {
    if entry.capture.kind == CaptureKind::Recording {
        return recording(root, entry).map(Ready::File);
    }
    let prepared = verified(root, entry)?;
    if let Some(seen) = seen
        && !is_seen(&prepared, seen).map_err(|e| e.to_string())?
    {
        return Err("it changed after its thumbnail was drawn".into());
    }
    handoff::stage(root, &prepared, &crate::annotation::advertised)
        .map(Ready::Staged)
        .map_err(|e| e.to_string())
}

fn copy_picture(root: &Path, entry: &HistoryEntry) -> Taken {
    let copied = verified(root, entry).and_then(|prepared| {
        let image = prepared.image();
        deliver::copy(image).map(|()| format!("Copied {} × {}", image.width, image.height))
    });
    match copied {
        Ok(said) => Taken {
            said: Some(said),
            ..Taken::default()
        },
        Err(error) => Taken {
            failed: vec![failure(entry, &error)],
            ..Taken::default()
        },
    }
}

/// Puts the captures on the clipboard as files, those that can be given.
fn copy_files(root: &Path, entries: &[HistoryEntry]) -> Taken {
    let mut taken = Taken::default();
    let mut files = Vec::new();
    for entry in entries {
        match file(root, entry, None) {
            Ok(file) => files.push(file),
            Err(error) => taken.failed.push(failure(entry, &error)),
        }
    }
    if files.is_empty() {
        return taken;
    }
    let paths: Vec<&Path> = files.iter().map(Ready::path).collect();
    match crate::annotation::copy_files(&paths) {
        Ok(()) if files.len() == 1 => taken.said = Some("Copied as a file".into()),
        Ok(()) => taken.said = Some(format!("Copied {} files", files.len())),
        Err(error) => taken.failed.push(format!("Copy failed: {error}")),
    }
    taken
}

/// Pins the screenshots to the screen, each where it was taken.
fn pin(root: &Path, instance: Option<&str>, entries: &[HistoryEntry]) -> Taken {
    /// More would bury the screen.
    const PINS: usize = 10;
    let mut taken = Taken::default();
    let mut pinned = 0;
    let shots = entries
        .iter()
        .filter(|entry| entry.capture.kind == CaptureKind::Screenshot);
    let (first, rest) = {
        let shots: Vec<_> = shots.collect();
        let at = shots.len().min(PINS);
        (shots[..at].to_vec(), shots.len() - at)
    };
    for entry in first {
        let started =
            verified(root, entry).and_then(|_| crate::pin::start(root, instance, entry.capture.id));
        match started {
            Ok(()) => pinned += 1,
            Err(error) => taken.failed.push(failure(entry, &error)),
        }
    }
    if rest != 0 {
        taken.failed.push(format!(
            "Not pinned: only the first {PINS} go on the screen at once"
        ));
    }
    taken.pinned = pinned != 0;
    taken.said = match pinned {
        0 => None,
        1 => Some(PINNED.into()),
        n => Some(format!("{n} pinned to the screen")),
    };
    taken
}

/// A path that lasts: the user's copy, or the library's own file of just this capture. The
/// files staged for the clipboard are swept away after a while.
fn lasting_path(root: &Path, entry: &HistoryEntry) -> Result<PathBuf, String> {
    if entry.capture.kind == CaptureKind::Recording {
        return recording(root, entry);
    }
    folder_copy(entry)
        .or_else(|| {
            let exact = entry.directory.as_ref()?.join("exact.png");
            exact.is_file().then_some(exact)
        })
        .ok_or_else(|| "it has no file of its own yet. Save it first with Save as".into())
}

fn copy_text(
    root: &Path,
    entries: &[HistoryEntry],
    what: &str,
    line: impl Fn(&str, &HistoryEntry) -> String,
) -> Taken {
    let mut taken = Taken::default();
    let mut lines = Vec::new();
    for entry in entries {
        let path = lasting_path(root, entry)
            .and_then(|path| mdcap_capture::plain_path(&path).map_err(|e| e.to_string()));
        match path {
            Ok(path) => lines.push(line(&path.to_string_lossy(), entry)),
            Err(error) => taken.failed.push(failure(entry, &error)),
        }
    }
    if lines.is_empty() {
        return taken;
    }
    let text = mdcap_clip::Formats::text(&lines.join("\n"));
    match mdcap_capture::publish_clipboard(&text) {
        Ok(()) if lines.len() == 1 => taken.said = Some(format!("{what} copied")),
        Ok(()) => taken.said = Some(format!("{} {}s copied", lines.len(), what.to_lowercase())),
        Err(error) => taken.failed.push(format!("Copy failed: {error}")),
    }
    taken
}

/// Opens a folder window for each folder they are in, with the first of them marked there. One
/// without a file of its own is shown where the library keeps it.
fn show_in_folder(root: &Path, entries: &[HistoryEntry]) -> Taken {
    /// More would bury the screen.
    const WINDOWS: usize = 3;
    let mut taken = Taken::default();
    let mut shown = BTreeSet::new();
    for entry in entries {
        let path = lasting_path(root, entry).ok();
        let Some(path) = path.or_else(|| entry.directory.clone()) else {
            continue;
        };
        let folder = path.parent().map(Path::to_owned);
        if shown.len() >= WINDOWS || !shown.insert(folder) {
            continue;
        }
        if let Err(error) = deliver::show_in_folder(&path) {
            taken.failed.push(failure(entry, &error));
        }
    }
    taken
}

fn save(root: &Path, entries: &[HistoryEntry], destination: &Destination) -> Taken {
    let mut taken = Taken::default();
    let mut saved = 0;
    for entry in entries {
        match save_one(root, entry, destination) {
            Ok(()) => saved += 1,
            Err(error) => taken.failed.push(failure(entry, &error)),
        }
    }
    let folder = match destination {
        Destination::File(path, _) => path.parent(),
        Destination::Folder(path) => Some(path.as_path()),
    };
    let folder = folder
        .and_then(Path::file_name)
        .map_or_else(String::new, |name| {
            format!(" to {}", name.to_string_lossy())
        });
    taken.said = match saved {
        0 => None,
        1 => Some(format!("Saved{folder}")),
        n => Some(format!("{n} saved{folder}")),
    };
    taken
}

fn save_one(root: &Path, entry: &HistoryEntry, destination: &Destination) -> Result<(), String> {
    let text = |error: io::Error| error.to_string();
    if entry.capture.kind == CaptureKind::Screenshot {
        let prepared = verified(root, entry)?;
        let (path, replace) = match destination {
            Destination::File(path, replace) => (path.clone(), *replace),
            Destination::Folder(folder) => {
                let name = format!("mdcap-{}.png", entry.capture.id.to_text());
                (folder.join(name), false)
            }
        };
        return deliver::save(prepared.image(), &path, root, replace).map_err(text);
    }
    let from = recording(root, entry)?;
    let (folder, name) = match destination {
        Destination::File(path, _) => (
            path.parent().ok_or("choose a folder")?,
            path.file_name()
                .and_then(|name| name.to_str())
                .ok_or("choose a file name")?
                .to_owned(),
        ),
        Destination::Folder(folder) => (folder.as_path(), recording_name(entry)),
    };
    let inside = folder.canonicalize().map_err(text)?;
    if inside.starts_with(root.canonicalize().map_err(text)?) {
        return Err("choose a folder outside the mdcap library".into());
    }
    mdcap_library::publish_stream(folder, &name, &AtomicBool::new(false), |to| {
        io::copy(&mut File::open(&from)?, to).map(|_| ())
    })
    .map(|_| ())
    .map_err(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::journal::{Capture, Finished};

    fn entry(kind: CaptureKind, title: &str) -> HistoryEntry {
        let recording = kind == CaptureKind::Recording;
        let mut capture = Capture::new(CaptureId::new(5, 0), 5, kind);
        capture.title = title.into();
        capture.finished = recording.then(|| Finished::new(1_000, 5));
        HistoryEntry {
            capture,
            directory: None,
            journal_uncertain: false,
            annotation_uncertain: false,
            stray_damage: false,
        }
    }

    #[test]
    fn a_recording_is_saved_as_the_file_it_is_and_never_over_another() {
        let base = std::env::temp_dir().join(format!("mdcap-outgoing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (root, out) = (base.join("library"), base.join("out"));
        let capture = root.join("2026");
        std::fs::create_dir_all(&capture).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        // The user's own copy is what leaves.
        let copy = base.join("Harbour walk.mp4");
        std::fs::write(&copy, b"clip!").unwrap();
        let mut recording = entry(CaptureKind::Recording, "Harbour: walk");
        recording.capture.copied_to = copy.to_str().map(str::to_owned);
        let two = [recording.clone(), recording.clone()];
        let taken = save(&root, &two, &Destination::Folder(out.clone()));
        assert!(taken.failed.is_empty(), "{:?}", taken.failed);
        assert_eq!(taken.said.as_deref(), Some("2 saved to out"));
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 2);
        assert_eq!(
            std::fs::read(out.join("Harbour walk.mp4")).unwrap(),
            b"clip!"
        );
        let inside = save(&root, &two[..1], &Destination::Folder(capture));
        assert!(inside.said.is_none() && inside.failed[0].contains("outside"));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_recording_without_a_copy_is_named_by_its_title() {
        let name = recording_name(&entry(CaptureKind::Recording, "Harbour: walk"));
        assert!(name.starts_with("Harbour") && name.ends_with(".mp4") && !name.contains(':'));
        let mut unfinished = entry(CaptureKind::Recording, "");
        unfinished.capture.finished = None;
        assert!(recording(Path::new("."), &unfinished).is_err());
    }
}
