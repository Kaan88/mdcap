//! Opening a capture: what the library has of it, read and indexed off the window thread.

use super::*;

pub(super) struct Clip {
    pub(super) path: PathBuf,
    pub(super) movie: Arc<Movie>,
    pub(super) duration: i64,
    pub(super) fragmented: Option<FragmentInfo>,
    pub(super) title: String,
    /// What `cuts.txt` held when the recording was opened.
    pub(super) cuts: Snapshot,
    /// Every picture's time, for stepping and snapping.
    pub(super) frames: Frames,
    pub(super) keys: CleanPoints,
    pub(super) boundaries: FrameBoundaries,
    pub(super) export_name: String,
}
pub(super) struct FragmentInfo {
    pub(super) problem: Option<&'static str>,
    pub(super) lost_bytes: u64,
    pub(super) truncated_at_eof: bool,
    pub(super) whole_end: u64,
}

impl FragmentInfo {
    pub(super) fn warning(&self) -> Option<String> {
        if self.lost_bytes == 0 && self.problem.is_none() {
            return None;
        }
        let reason = if self.truncated_at_eof {
            "incomplete end of file"
        } else {
            self.problem.unwrap_or("unindexed data")
        };
        Some(format!(
            "Preview shows the readable prefix ({reason}, {} bytes skipped).",
            self.lost_bytes
        ))
    }
}
pub(super) enum State {
    Loading { slow: bool },
    Ready(Clip),
    Unfinished,
    Empty,
    Screenshot(Box<library::Viewer>),
    Error(String),
    DecoderMissing(Clip, String),
}

impl State {
    pub(super) fn note_slow_open(&mut self) -> bool {
        if let Self::Loading { slow } = self {
            *slow = true;
            return true;
        }
        false
    }
}
/// What a load produced, with the history entry it read.
///
/// The entry is the load's revision tag. When the window's snapshot holds a different entry
/// for the same capture by the time the result arrives, the result describes a superseded
/// state (a screenshot still being aimed, say) and is loaded again from the current entry
/// instead of being shown, whether it is a picture or an error.
pub(super) struct Loaded {
    pub(super) state: State,
    /// The snapshot entry the load was given, or the one it looked up itself.
    pub(super) entry: Option<mdcap_library::HistoryEntry>,
}

impl State {
    pub(super) fn clip(&self) -> Option<&Clip> {
        match self {
            Self::Ready(clip) | Self::DecoderMissing(clip, _) => Some(clip),
            _ => None,
        }
    }
}

/// Checks cancellation before every bounded read and seek. An in-flight OS call cannot
/// be interrupted, but the next operation stops the walk.
pub(super) struct CancelReader<R> {
    pub(super) inner: R,
    pub(super) cancel: Arc<AtomicBool>,
}
impl<R> CancelReader<R> {
    pub(super) fn check(&self) -> io::Result<()> {
        check_load(&self.cancel)
    }
}
pub(super) fn check_load(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(io::Error::other("Indexing cancelled"))
    } else {
        Ok(())
    }
}
impl<R: Read> Read for CancelReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.check()?;
        let len = buf.len().min(64 * 1024);
        self.inner.read(&mut buf[..len])
    }
}
impl<R: Seek> Seek for CancelReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.check()?;
        self.inner.seek(pos)
    }
}
pub(super) fn read_movie<R: Read + Seek>(
    file: &mut R,
) -> io::Result<(Movie, Option<FragmentInfo>)> {
    match mdcap_mux::reader::read_index(file) {
        Ok(movie) => Ok((movie, None)),
        Err(original) if original.kind() == io::ErrorKind::InvalidData => {
            match mdcap_mux::reader_frag::read_fragmented_index(file) {
                Ok(f) => {
                    let info = FragmentInfo {
                        problem: f.problem,
                        lost_bytes: f.lost_bytes(),
                        truncated_at_eof: f.truncated_at_eof,
                        whole_end: f.whole_end,
                    };
                    Ok((f.movie, Some(info)))
                }
                Err(e) if e.kind() == io::ErrorKind::InvalidData => Err(original),
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(e),
    }
}
#[cfg(test)]
pub(super) fn load(root: &Path, id: CaptureId, cancel: Arc<AtomicBool>) -> State {
    load_entry(root, id, None, cancel).state
}

/// Load one capture for the pane. `entry` is the window's snapshot entry when it has one;
/// without it the capture is looked up in the library. The entry that was read comes back
/// with the state.
pub(super) fn load_entry(
    root: &Path,
    id: CaptureId,
    entry: Option<mdcap_library::HistoryEntry>,
    cancel: Arc<AtomicBool>,
) -> Loaded {
    let mut read = entry.clone();
    let state = load_state(root, id, entry, cancel, &mut read)
        .unwrap_or_else(|e| State::Error(format!("Cannot read this recording: {e}")));
    Loaded { state, entry: read }
}

pub(super) fn load_state(
    root: &Path,
    id: CaptureId,
    entry: Option<mdcap_library::HistoryEntry>,
    cancel: Arc<AtomicBool>,
    read: &mut Option<mdcap_library::HistoryEntry>,
) -> io::Result<State> {
    {
        check_load(&cancel)?;
        let entry = match entry {
            Some(entry) => Some(entry),
            None => mdcap_library::history_entry(root, id, || check_load(&cancel))?,
        };
        let Some(entry) = entry else {
            return Ok(State::Error("Capture not found in the library.".into()));
        };
        *read = Some(entry.clone());
        check_load(&cancel)?;
        let capture = &entry.capture;
        if capture.kind == CaptureKind::Screenshot {
            // A superseded load gives up here or between rows, so at most the gate's number
            // of decodes hold pixels at once.
            let Some(_permit) = library::DECODE_GATE.acquire(&cancel) else {
                return Err(io::Error::other("Indexing cancelled"));
            };
            // A save that was interrupted after its journal record left the committed
            // revision in the staging slot. Promote it before reading.
            if let Some(directory) = &entry.directory
                && let Err(error) = mdcap_library::annotations::settle(root, capture.id, directory)
            {
                eprintln!("Cannot promote the saved annotations: {error}");
            }
            return Ok(
                match mdcap_library::load_screenshot(&entry, &|| check_load(&cancel)) {
                    Ok((image, source)) => {
                        State::Screenshot(Box::new(library::Viewer::new(image, source)))
                    }
                    Err(error) => State::Error(format!("Screenshot unavailable: {error}")),
                },
            );
        }
        if capture.kind != CaptureKind::Recording {
            return Ok(State::Error("This capture is not a recording.".into()));
        }
        let missing = || {
            check_load(&cancel)?;
            let state = match mdcap_library::capture_by_id(root, id)? {
                None => State::Error("Recording not found in the library.".into()),
                Some(capture) if capture.finished.is_none() => State::Unfinished,
                Some(_) => State::Error("Recording clip is missing.".into()),
            };
            Ok(state)
        };
        let Some(path) = mdcap_library::recording_clip_for_entry(root, &entry)? else {
            return missing();
        };
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return missing(),
            Err(e) => return Err(e),
        };
        if capture.finished.is_none()
            && path.with_file_name(mdcap_library::PART_FILE).try_exists()?
        {
            match mdcap_library::capture_by_id(root, id)? {
                None => return Ok(State::Error("Recording not found in the library.".into())),
                Some(capture) if capture.finished.is_none() => return Ok(State::Unfinished),
                Some(_) => {}
            }
        }
        let mut file = CancelReader {
            inner: file,
            cancel,
        };
        let (movie, fragmented) = read_movie(&mut file)?;
        file.check()?;
        let relative = path.strip_prefix(root).unwrap_or(&path);
        let parts: Vec<_> = relative
            .components()
            .filter_map(|p| p.as_os_str().to_str())
            .collect();
        let date = if parts.len() >= 4 && parts[3].len() >= 6 {
            format!(
                "{}-{}-{} {}:{}:{}",
                parts[0],
                parts[1],
                parts[2],
                &parts[3][..2],
                &parts[3][2..4],
                &parts[3][4..6]
            )
        } else {
            id.to_string()
        };
        let name = if capture.title.is_empty() {
            &capture.app
        } else {
            &capture.title
        };
        let title = if name.is_empty() {
            format!("Recording - {date}")
        } else {
            format!("{name} - {date}")
        };
        let video = movie.video().expect("validated video");
        let duration = video.presentation_end_100ns();
        let cuts = trim::load(path.parent().unwrap_or(Path::new(".")));
        file.check()?;
        let frames = Frames::new(video, duration);
        let current = || !file.cancel.load(Ordering::Relaxed);
        let keys =
            clean_points(video, current).ok_or_else(|| io::Error::other("Indexing cancelled"))?;
        let boundaries = FrameBoundaries::with_clean_points(video, Arc::clone(&keys), current)
            .ok_or_else(|| io::Error::other("Indexing cancelled"))?;
        file.check()?;
        let original = capture
            .copied_to
            .as_ref()
            .and_then(|p| Path::new(p).file_stem())
            .and_then(|p| p.to_str())
            .unwrap_or(&title);
        let export_name = format!("{} (trimmed).mp4", mdcap_model::names::sanitize(original));
        Ok(State::Ready(Clip {
            path,
            movie: Arc::new(movie),
            duration,
            fragmented,
            title,
            cuts,
            frames,
            keys,
            boundaries,
            export_name,
        }))
    }
}

/// Run a load, turning a panic into an error for the entry the load was given.
///
/// The error carries `entry`, the load's revision tag. A result without it would look
/// superseded to the window, which would load again, panic again and never stop.
pub(super) fn guarded_load(
    entry: Option<mdcap_library::HistoryEntry>,
    f: impl FnOnce() -> Loaded,
) -> Loaded {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| Loaded {
        state: State::Error("The capture could not be opened because its loader failed.".into()),
        entry,
    })
}
