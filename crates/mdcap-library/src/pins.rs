//! The picture a pin shows, and the pins that come back at the next start.
//!
//! **The picture** is the verified output of the capture, the same pixels Copy gives:
//! annotations and redactions are burned in and what the selection cut out is transparent. The
//! pin keeps it in memory, so deleting the capture does not take the pin off the screen.
//!
//! **The saved state** exists only while "Bring pins back at start" is on, in `<library>\pins`:
//! `pins.txt` (places, zoom, opacity; no titles) and one PNG for each pin, because the picture a
//! capture gives can change after it was pinned. A PNG is written before the line that names it
//! and removed after it. At a restore the journal is asked first: a capture that was deleted is
//! not brought back, and the next write removes its PNG. A pin whose PNG is gone is forgotten
//! too: it can never come back.
//!
//! What could not be brought back but may be another time, or was never asked for, is not lost
//! to the pins of this run: every write carries its lines over and spares its pictures. A state that is not one, or is of
//! a later version, is not written over at all. Only [`PinStore::clear`], which is the user
//! turning the setting off, forgets such pins. Only files with this module's own names are ever
//! removed. Call from a file worker.

use super::*;
use mdcap_model::pins::{self, Pin};

/// A capture's picture as it is shown when pinned.
pub struct Pinned {
    /// The pixels as they were delivered.
    pub image: Image,
    /// The desktop rectangle they were captured from: the selection, or what a crop in the
    /// editor left of it. It has the picture's size.
    pub rect: Rect,
    /// The window's title, else the program's name.
    pub title: String,
}

/// What to call a capture in a list.
fn title_of(capture: &journal::Capture) -> String {
    [&capture.title, &capture.app]
        .into_iter()
        .map(|text| text.trim())
        .find(|text| !text.is_empty())
        .unwrap_or("Screenshot")
        .to_owned()
}

/// Reads and verifies the picture of a capture. Refuses what cannot be shared: a recording, a
/// deleted capture, and one whose pixels or annotations are uncertain.
pub fn pinned_picture(root: &Path, id: CaptureId) -> io::Result<Pinned> {
    let entry = history_entry(root, id, || Ok(()))?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the capture was deleted"))?;
    if entry.capture.kind != CaptureKind::Screenshot {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "only a screenshot can be pinned",
        ));
    }
    let source = screenshot_source(&entry)?;
    let output = annotations::output_checked(root, &source, None, &|| Ok(()))?;
    let rect = output.place();
    let image = output.into_image();
    Ok(Pinned {
        image,
        rect,
        title: title_of(&entry.capture),
    })
}

/// A pin brought back from the saved state.
pub struct Restored {
    pub pin: Pin,
    pub image: Image,
    pub title: String,
}

/// What a restore found.
#[derive(Default)]
pub struct Back {
    /// The pins to show, oldest first.
    pub pins: Vec<Restored>,
    /// Pins whose capture was deleted. The next [`PinStore::write`] forgets them, as the user
    /// asked by deleting the capture.
    pub deleted: usize,
    /// Pins whose saved picture is not there any more. The next write forgets them as well.
    pub lost: usize,
    /// Whether the next write has something to forget, so one is due.
    pub stale: bool,
    /// What could not be read, in words. It stays in the saved state.
    pub failed: Vec<String>,
    /// Some of that is for the library's own repair: its journal is damaged, and the captures
    /// are not in what is left of it.
    pub repair: bool,
}

/// The most text a saved state has. Far more than the pins of one run need.
const STATE_BYTES: usize = 64 * 1024;

/// The saved state of the pins of one library.
pub struct PinStore {
    root: PathBuf,
    /// The lines of the saved state that are not on the screen: they could not be brought back,
    /// or nobody asked for them. `None` until the state was read.
    left: Option<Vec<String>>,
    /// The pictures of pins this run has shown or kept. They go with their pins, also while a
    /// damaged line leaves open whose the other pictures are.
    ours: BTreeSet<String>,
}

impl PinStore {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            left: None,
            ours: BTreeSet::new(),
        }
    }

    fn directory(&self) -> PathBuf {
        self.root.join("pins")
    }

    fn state(&self) -> PathBuf {
        self.directory().join("pins.txt")
    }

    fn picture((id, serial): (CaptureId, u32)) -> String {
        format!("{}-{serial}.png", id.to_text())
    }

    fn picture_of(pin: &Pin) -> String {
        Self::picture((pin.id, pin.serial))
    }

    /// The directory, made when asked. An ordinary one only: a link could lead a removal
    /// anywhere.
    fn open(&self, make: bool) -> io::Result<Option<PathBuf>> {
        let directory = self.directory();
        if make {
            fs::create_dir_all(&directory)?;
        }
        match fs::symlink_metadata(&directory) {
            Ok(metadata) if metadata.is_dir() && !is_reparse_point(&metadata) => {
                Ok(Some(directory))
            }
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the library's pins folder is not an ordinary folder",
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The saved state, empty when there is none.
    fn read(&self) -> io::Result<pins::Saved> {
        let Some(directory) = self.open(false)? else {
            return Ok(pins::Saved::default());
        };
        let bytes = match history::bounded_asset(&directory, "pins.txt", STATE_BYTES as u64) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(pins::Saved::default());
            }
            Err(error) => return Err(error),
        };
        std::str::from_utf8(&bytes)
            .ok()
            .and_then(pins::from_text)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the pins saved earlier are damaged or from a later version. Turn \
                     \"Bring pins back at start\" off and on to start anew",
                )
            })
    }

    /// The directory to write to, after finding out what is there already.
    fn writable(&mut self) -> io::Result<PathBuf> {
        if self.left.is_none() {
            let saved = self.read()?;
            let shown_by_nobody = saved.pins.iter().map(pins::line);
            self.left = Some(shown_by_nobody.chain(saved.left).collect());
        }
        self.open(true)?
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    /// Keeps a pin's picture for the next start. Call before [`Self::write`] names the pin.
    pub fn keep(&mut self, pin: &Pin, image: &Image) -> io::Result<()> {
        let directory = self.writable()?;
        let name = Self::picture_of(pin);
        write_through(
            &directory,
            &directory.join(&name),
            &png(image)?,
            true,
            false,
        )?;
        self.ours.insert(name);
        Ok(())
    }

    /// Makes these the pins of the next start, together with those that are saved and could not
    /// be brought back, and removes the pictures of all others. One whose picture could not be
    /// kept is left out: it cannot come back.
    pub fn write(&mut self, pins: &[Pin]) -> io::Result<()> {
        let directory = self.writable()?;
        let pins: Vec<_> = pins
            .iter()
            .filter(|pin| self.ours.contains(&Self::picture_of(pin)))
            .cloned()
            .collect();
        let left = self.left.as_deref().unwrap_or_default();
        if pins.is_empty() && left.is_empty() {
            return self.clear();
        }
        let text = pins::to_text(&pins, left);
        if text.len() > STATE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "too many saved pins could not be read",
            ));
        }
        write_through(&directory, &self.state(), text.as_bytes(), true, false)?;
        let named: Vec<_> = left.iter().map(|line| pins::named(line)).collect();
        let keep: BTreeSet<String> = pins
            .iter()
            .map(Self::picture_of)
            .chain(named.iter().flatten().copied().map(Self::picture))
            .collect();
        // A line whose picture nobody can tell may mean any of them.
        let only_ours = named.contains(&None);
        self.remove(&directory, |name| {
            !keep.contains(name) && (!only_ours || self.ours.contains(name))
        })?;
        self.ours.retain(|name| keep.contains(name));
        Ok(())
    }

    /// Forgets every pin, also what could not be read. Removes this module's own files, then the
    /// folder if nothing is left.
    pub fn clear(&mut self) -> io::Result<()> {
        if let Some(directory) = self.open(false)? {
            match fs::remove_file(self.state()) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            self.remove(&directory, |_| true)?;
            let _ = fs::remove_dir(&directory);
        }
        self.left = Some(Vec::new());
        self.ours.clear();
        Ok(())
    }

    /// Removes the pictures that `gone` says so of.
    fn remove(&self, directory: &Path, gone: impl Fn(&str) -> bool) -> io::Result<()> {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if is_picture(name) && gone(name) && entry.file_type()?.is_file() {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    /// The names of this module's pictures in the directory.
    fn pictures(directory: &Path) -> io::Result<Vec<(String, CaptureId)>> {
        let mut found = Vec::new();
        for entry in fs::read_dir(directory)? {
            if let Some(name) = entry?.file_name().to_str()
                && let Some(id) = picture_id(name)
            {
                found.push((name.to_owned(), id));
            }
        }
        Ok(found)
    }

    /// The pins to bring back. It writes and removes nothing.
    ///
    /// A pin whose capture was deleted is not among them, nor is one whose picture is gone, and
    /// the next [`Self::write`] forgets both. When the state or the journal is damaged, whatever
    /// can be read comes back and the rest stays saved while its picture is there.
    pub fn restore(&mut self) -> io::Result<Back> {
        let saved = self.read()?;
        let mut back = Back::default();
        let mut left = Vec::new();
        if saved == pins::Saved::default() {
            self.left = Some(left);
            return Ok(back);
        }
        let directory = self.directory();
        let journal = read_captures(&self.root)?;
        let known = if journal.damaged == 0 {
            BTreeSet::new()
        } else {
            let text = fs::read(self.root.join("journal.txt"))?;
            journal::deleted(&String::from_utf8_lossy(&text))
                .into_iter()
                .collect()
        };
        // Missing from a damaged journal alone is no proof: its line may be a damaged one.
        let deleted =
            |id| journal.get(id).is_none() && (journal.damaged == 0 || known.contains(&id));
        for pin in saved.pins {
            let failed = match journal.get(pin.id) {
                Some(capture) => match self.saved_picture(&directory, &pin) {
                    Ok(image) => {
                        self.ours.insert(Self::picture_of(&pin));
                        back.pins.push(Restored {
                            title: title_of(capture),
                            pin,
                            image,
                        });
                        continue;
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        back.lost += 1;
                        continue;
                    }
                    // It may be readable next time.
                    Err(error) => error.to_string(),
                },
                None if deleted(pin.id) => {
                    back.deleted += 1;
                    continue;
                }
                None => {
                    back.repair = true;
                    "not in the damaged library journal".into()
                }
            };
            back.failed.push(format!("{}: {failed}", pin.id.to_text()));
            left.push(pins::line(&pin));
        }
        let pictures = Self::pictures(&directory)?;
        let (named, nameless): (Vec<_>, Vec<_>) = saved
            .left
            .into_iter()
            .partition(|line| pins::named(line).is_some());
        let mut damaged = Vec::new();
        for line in named {
            let key = pins::named(&line).expect("just asked");
            let picture = Self::picture(key);
            if deleted(key.0) {
                back.deleted += 1;
            } else if pictures.iter().any(|(name, _)| *name == picture) {
                damaged.push(line);
            } else {
                back.lost += 1;
            }
        }
        // The pictures that a line without a name can still mean.
        let whose = |(name, id): &(String, CaptureId)| {
            let taken = |line: &String| pins::named(line).map(Self::picture).as_ref() == Some(name);
            !deleted(*id) && !self.ours.contains(name) && !left.iter().chain(&damaged).any(taken)
        };
        if pictures.iter().any(whose) {
            damaged.extend(nameless);
        } else {
            back.lost += nameless.len();
        }
        if !damaged.is_empty() {
            back.failed
                .push(format!("{} damaged lines of saved pins", damaged.len()));
            left.extend(damaged);
        }
        // The picture of a deleted capture goes with the next write, whatever else stays.
        for (name, id) in pictures {
            if deleted(id) {
                back.stale = true;
                self.ours.insert(name);
            }
        }
        back.stale |= back.deleted != 0 || back.lost != 0;
        self.left = Some(left);
        Ok(back)
    }

    fn saved_picture(&self, directory: &Path, pin: &Pin) -> io::Result<Image> {
        const LIMIT: u64 = 512 * 1024 * 1024;
        let bytes = history::bounded_asset(directory, &Self::picture_of(pin), LIMIT)?;
        let (w, h) = pin.natural();
        let limits = image::Limits::new(w.max(h) as u32, w as u64 * h as u64);
        let image = image::decode(&bytes, limits)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
        if (image.width, image.height) != (w as u32, h as u32) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the saved picture has another size",
            ));
        }
        Ok(image)
    }
}

/// Whether a file name is one [`PinStore::picture`] makes.
fn is_picture(name: &str) -> bool {
    picture_id(name).is_some()
}

/// The capture in a file name that [`PinStore::picture`] made.
fn picture_id(name: &str) -> Option<CaptureId> {
    let (id, serial) = name.strip_suffix(".png")?.rsplit_once('-')?;
    let number: u32 = serial.parse().ok()?;
    CaptureId::parse(id).filter(|parsed| parsed.to_text() == id && number.to_string() == serial)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::{geom::Pt, ids::Ids};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "mdcap-pins-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const BOUNDS: Rect = Rect::new(-20, 5, 40, 30);

    /// A stored screenshot of `rect`, committed as the overlay commits one.
    fn capture(root: &Path, title: &str, rect: Rect) -> Stored {
        let pixels: Vec<u32> = (0..BOUNDS.w * BOUNDS.h).map(|i| i as u32 * 91).collect();
        let shot = Shot {
            time_ms: 1_700_000_000_000,
            fields: Fields {
                app: "editor".into(),
                title: title.into(),
                ..Default::default()
            },
            bounds: BOUNDS,
            pointer: None,
            displays: "",
            coverage: &[BOUNDS],
            cursor: None,
        };
        let stored = store(root, &shot, &pixels).unwrap();
        finish(
            root,
            &stored,
            Some(rect),
            "pinned",
            None,
            "gdi",
            &[
                "picture_file=original.png".into(),
                "selection_rounding=none".into(),
            ],
        )
        .unwrap();
        stored
    }

    #[test]
    fn a_pin_shows_the_delivered_pixels_at_the_place_they_came_from() {
        let dir = Dir::new();
        let rect = Rect::new(-10, 8, 12, 9);
        let stored = capture(&dir.0, " Orders ", rect);
        let pinned = pinned_picture(&dir.0, stored.id).unwrap();
        assert_eq!((pinned.rect, pinned.title.as_str()), (rect, "Orders"));
        assert_eq!((pinned.image.width, pinned.image.height), (12, 9));
        let first = ((8 - 5) * 40 + 10) as u32 * 91;
        assert_eq!(
            pinned.image.rgba[..4],
            [(first >> 16) as u8, (first >> 8) as u8, first as u8, 255]
        );
        let unnamed = capture(&dir.0, "", rect);
        assert_eq!(pinned_picture(&dir.0, unnamed.id).unwrap().title, "editor");
        discard(&dir.0, &stored).unwrap();
        let gone = pinned_picture(&dir.0, stored.id).err().unwrap();
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
    }

    fn pin(serial: u32, stored: &Stored, rect: Rect) -> Pin {
        Pin::new(serial, stored.id, rect)
    }

    #[test]
    fn saved_pins_come_back_and_a_deleted_capture_does_not() {
        let dir = Dir::new();
        let rect = Rect::new(-10, 8, 12, 9);
        let (kept, gone) = (capture(&dir.0, "Kept", rect), capture(&dir.0, "Gone", rect));
        let mut store = PinStore::new(&dir.0);
        assert!(store.restore().unwrap().pins.is_empty());
        let mut pins = [pin(1, &kept, rect), pin(2, &gone, rect)];
        pins[0].zoom_by(2, Pt::new(0, 10), 0);
        pins[0].set_opacity(40);
        for (pin, stored) in pins.iter().zip([&kept, &gone]) {
            let image = pinned_picture(&dir.0, stored.id).unwrap().image;
            store.keep(pin, &image).unwrap();
        }
        store.write(&pins).unwrap();
        let found = store.restore().unwrap();
        assert!(found.failed.is_empty() && found.deleted == 0);
        let back = found.pins;
        assert_eq!(back.len(), 2);
        assert_eq!((&back[0].pin, back[0].title.as_str()), (&pins[0], "Kept"));
        assert_eq!(
            back[0].image.rgba,
            pinned_picture(&dir.0, kept.id).unwrap().image.rgba
        );
        // Deleted by the user: not brought back, and its picture goes with the next state.
        discard(&dir.0, &gone).unwrap();
        let found = store.restore().unwrap();
        assert_eq!((found.pins.len(), found.deleted), (1, 1));
        assert!(found.failed.is_empty());
        store.write(&pins[..1]).unwrap();
        let files = || fs::read_dir(dir.0.join("pins")).unwrap().count();
        assert_eq!(files(), 2);
        assert_eq!(store.restore().unwrap().deleted, 0);
        // One whose picture was never kept would only fail at the next start.
        store
            .write(&[pins[0].clone(), pin(3, &kept, rect)])
            .unwrap();
        assert!(store.restore().unwrap().failed.is_empty());
        // Closing the last one leaves nothing behind.
        store.write(&[]).unwrap();
        assert!(!dir.0.join("pins").exists());
        store.clear().unwrap();
    }

    #[test]
    fn a_cropped_capture_is_pinned_over_what_the_crop_left_and_comes_back() {
        let dir = Dir::new();
        let rect = Rect::new(-10, 8, 12, 9);
        let stored = capture(&dir.0, "Cropped", rect);
        let entry = history_entry(&dir.0, stored.id, || Ok(()))
            .unwrap()
            .unwrap();
        let source = screenshot_source(&entry).unwrap();
        let document = annotations::Document {
            crop: Some(annotations::Crop {
                x: 3,
                y: 2,
                width: 7,
                height: 5,
            }),
            objects: Vec::new(),
        };
        annotations::save(
            &dir.0,
            &source,
            &annotations::Document::default(),
            &document,
        )
        .unwrap();
        let pinned = pinned_picture(&dir.0, stored.id).unwrap();
        assert_eq!(pinned.rect, Rect::new(-7, 10, 7, 5));
        assert_eq!((pinned.image.width, pinned.image.height), (7, 5));
        let first = ((10 - 5) * 40 + 13) as u32 * 91;
        assert_eq!(
            pinned.image.rgba[..3],
            [(first >> 16) as u8, (first >> 8) as u8, first as u8]
        );
        let mut store = PinStore::new(&dir.0);
        let pins = [pin(1, &stored, pinned.rect)];
        store.keep(&pins[0], &pinned.image).unwrap();
        store.write(&pins).unwrap();
        let back = PinStore::new(&dir.0).restore().unwrap();
        assert!(back.failed.is_empty(), "{:?}", back.failed);
        assert_eq!(back.pins[0].pin, pins[0]);
    }

    #[test]
    fn a_write_keeps_the_saved_pins_nobody_brought_back() {
        let dir = Dir::new();
        let rect = Rect::new(-10, 8, 12, 9);
        let stored = capture(&dir.0, "A", rect);
        let image = pinned_picture(&dir.0, stored.id).unwrap().image;
        let old = [pin(1, &stored, rect), pin(2, &stored, rect)];
        let new = pin(9, &stored, rect);
        let folder = dir.0.join("pins");
        let there = |pin: &Pin| folder.join(PinStore::picture_of(pin)).exists();
        let mut before = PinStore::new(&dir.0);
        for pin in &old {
            before.keep(pin, &image).unwrap();
        }
        before.write(&old).unwrap();
        // This run never asked for them: the settings could not be read.
        let mut store = PinStore::new(&dir.0);
        store.keep(&new, &image).unwrap();
        store.write(std::slice::from_ref(&new)).unwrap();
        assert!(there(&old[0]) && there(&old[1]) && there(&new));
        // Closing its last pin takes that one only.
        store.write(&[]).unwrap();
        assert!(there(&old[0]) && there(&old[1]) && !there(&new));
        // One of them cannot be read at the next start. It stays while the other is closed.
        let bytes = fs::read(folder.join(PinStore::picture_of(&old[1]))).unwrap();
        fs::write(folder.join(PinStore::picture_of(&old[1])), b"torn").unwrap();
        let mut store = PinStore::new(&dir.0);
        let back = store.restore().unwrap();
        assert_eq!((back.pins.len(), back.failed.len()), (1, 1));
        store.keep(&new, &image).unwrap();
        store.write(&[new.clone(), old[0].clone()]).unwrap();
        store.write(std::slice::from_ref(&new)).unwrap();
        assert!(!there(&old[0]) && there(&old[1]) && there(&new));
        fs::write(folder.join(PinStore::picture_of(&old[1])), bytes).unwrap();
        let back = PinStore::new(&dir.0).restore().unwrap();
        let pins: Vec<_> = back.pins.into_iter().map(|r| r.pin).collect();
        assert_eq!(pins, [new, old[1].clone()]);
        // Turning the setting off forgets them all.
        PinStore::new(&dir.0).clear().unwrap();
        assert!(!folder.exists());
    }

    #[test]
    fn a_state_that_cannot_be_read_is_not_written_over() {
        let dir = Dir::new();
        let rect = Rect::new(-10, 8, 12, 9);
        let stored = capture(&dir.0, "A", rect);
        let image = pinned_picture(&dir.0, stored.id).unwrap().image;
        let (old, new) = (pin(1, &stored, rect), pin(2, &stored, rect));
        let mut store = PinStore::new(&dir.0);
        store.keep(&old, &image).unwrap();
        store.write(std::slice::from_ref(&old)).unwrap();
        let folder = dir.0.join("pins");
        let state = folder.join("pins.txt");
        let later = "mdcap-pins=9\nsomething\n";
        fs::write(&state, later).unwrap();
        let mut store = PinStore::new(&dir.0);
        assert!(store.restore().is_err());
        assert!(store.keep(&new, &image).is_err());
        assert!(store.write(std::slice::from_ref(&new)).is_err());
        assert!(store.write(&[]).is_err());
        assert_eq!(fs::read_to_string(&state).unwrap(), later);
        assert!(folder.join(PinStore::picture_of(&old)).exists());
        // The way out the message names.
        store.clear().unwrap();
        store.keep(&new, &image).unwrap();
        store.write(std::slice::from_ref(&new)).unwrap();
        assert_eq!(store.restore().unwrap().pins.len(), 1);
    }

    #[test]
    fn a_capture_missing_from_a_damaged_journal_is_not_taken_for_deleted() {
        let dir = Dir::new();
        let rect = Rect::new(-10, 8, 12, 9);
        let stored = capture(&dir.0, "A", rect);
        let image = pinned_picture(&dir.0, stored.id).unwrap().image;
        let gone = Pin::new(2, Ids::default().next(1_600_000_000_000), rect);
        let mut store = PinStore::new(&dir.0);
        store.keep(&gone, &image).unwrap();
        store.write(std::slice::from_ref(&gone)).unwrap();
        assert_eq!(store.restore().unwrap().deleted, 1);
        let journal = dir.0.join("journal.txt");
        let mut bytes = fs::read(&journal).unwrap();
        bytes.extend_from_slice(b"garbage without a checksum\n");
        fs::write(&journal, bytes).unwrap();
        assert_ne!(read_captures(&dir.0).unwrap().damaged, 0);
        let back = store.restore().unwrap();
        assert_eq!((back.deleted, back.failed.len()), (0, 1));
        assert!(back.repair && !back.stale);
        store.write(&[]).unwrap();
        assert!(
            dir.0
                .join("pins")
                .join(PinStore::picture_of(&gone))
                .exists()
        );
    }

    #[test]
    fn a_pin_that_can_never_come_back_is_forgotten() {
        let dir = Dir::new();
        let rect = Rect::new(-10, 8, 12, 9);
        let stored = capture(&dir.0, "A", rect);
        let image = pinned_picture(&dir.0, stored.id).unwrap().image;
        let all: Vec<_> = (1..=3).map(|serial| pin(serial, &stored, rect)).collect();
        let mut store = PinStore::new(&dir.0);
        for pin in &all {
            store.keep(pin, &image).unwrap();
        }
        store.write(&all).unwrap();
        let folder = dir.0.join("pins");
        let state = folder.join("pins.txt");
        // The picture of the second is gone, and so is that of the third, whose line is
        // damaged. A line that names nothing has no picture left to mean either.
        for pin in &all[1..] {
            fs::remove_file(folder.join(PinStore::picture_of(pin))).unwrap();
        }
        let third = pins::line(&all[2]);
        let text = fs::read_to_string(&state).unwrap();
        let text = text.replace(&third, &third.replace("solid", "maybe"));
        fs::write(&state, format!("{text}nonsense\n")).unwrap();
        let mut store = PinStore::new(&dir.0);
        let back = store.restore().unwrap();
        assert_eq!((back.pins.len(), back.lost, back.deleted), (1, 3, 0));
        assert!(back.failed.is_empty() && back.stale, "{:?}", back.failed);
        // Told once: the next start knows nothing of them.
        store.write(&all[..1]).unwrap();
        let back = PinStore::new(&dir.0).restore().unwrap();
        assert_eq!((back.pins.len(), back.lost, back.stale), (1, 0, false));
    }

    #[test]
    fn the_picture_of_a_deleted_capture_never_stays() {
        let dir = Dir::new();
        let rect = Rect::new(-10, 8, 12, 9);
        let (kept, gone) = (capture(&dir.0, "Kept", rect), capture(&dir.0, "Gone", rect));
        let image = pinned_picture(&dir.0, kept.id).unwrap().image;
        let old = [
            pin(1, &kept, rect),
            pin(2, &gone, rect),
            pin(3, &gone, rect),
        ];
        let folder = dir.0.join("pins");
        let state = folder.join("pins.txt");
        let journal = dir.0.join("journal.txt");
        discard(&dir.0, &gone).unwrap();
        let whole = fs::read(&journal).unwrap();
        for damaged in [false, true] {
            // One line reads, the next has only its name left, and one names nothing.
            let mut store = PinStore::new(&dir.0);
            store.clear().unwrap();
            for pin in &old {
                store.keep(pin, &image).unwrap();
            }
            store.write(&old).unwrap();
            let orphan = folder.join(PinStore::picture((gone.id, 9)));
            fs::write(&orphan, b"whose").unwrap();
            let whose = folder.join(PinStore::picture((kept.id, 9)));
            fs::write(&whose, b"whose").unwrap();
            let line = pins::line(&old[2]);
            let text = fs::read_to_string(&state).unwrap();
            let text = text.replace(&line, &line.replace("solid", "maybe"));
            fs::write(&state, format!("{text}nonsense\n")).unwrap();
            let mut bytes = whole.clone();
            if damaged {
                bytes.extend_from_slice(b"garbage without a checksum\n");
            }
            fs::write(&journal, bytes).unwrap();

            let mut store = PinStore::new(&dir.0);
            let back = store.restore().unwrap();
            assert_eq!((back.pins.len(), back.deleted, back.lost), (1, 2, 0));
            // The nameless line may mean the picture of the capture that is there.
            assert_eq!((back.failed.len(), back.stale), (1, true));
            store.write(&old[..1]).unwrap();
            let mut left: Vec<_> = PinStore::pictures(&folder).unwrap();
            left.sort();
            let names: Vec<_> = left.into_iter().map(|(name, _)| name).collect();
            let expected = [
                PinStore::picture_of(&old[0]),
                PinStore::picture((kept.id, 9)),
            ];
            assert_eq!(names, expected, "damaged journal: {damaged}");
        }
    }

    #[test]
    fn nothing_is_removed_on_damage_and_never_a_foreign_file() {
        let dir = Dir::new();
        let rect = Rect::new(-10, 8, 12, 9);
        let stored = capture(&dir.0, "A", rect);
        let mut store = PinStore::new(&dir.0);
        let image = pinned_picture(&dir.0, stored.id).unwrap().image;
        let (one, two) = (pin(1, &stored, rect), pin(2, &stored, rect));
        store.keep(&one, &image).unwrap();
        store.keep(&two, &image).unwrap();
        store.write(&[one.clone(), two.clone()]).unwrap();
        let folder = dir.0.join("pins");
        let state = folder.join("pins.txt");
        let good = fs::read_to_string(&state).unwrap();
        fs::write(&state, format!("{good}nonsense\n")).unwrap();
        // The second picture is damaged as well: both files stay.
        let second = folder.join(PinStore::picture_of(&two));
        fs::write(&second, b"not a picture").unwrap();
        let orphan = folder.join(PinStore::picture((stored.id, 77)));
        fs::write(&orphan, b"whose").unwrap();
        let found = store.restore().unwrap();
        assert_eq!((found.pins.len(), found.failed.len()), (1, 2));
        assert!(second.exists());
        // A closed pin's picture goes; one that a line without a name may mean stays.
        store.write(&[]).unwrap();
        assert!(!folder.join(PinStore::picture_of(&one)).exists());
        assert!(second.exists() && orphan.exists());
        assert!(fs::read_to_string(&state).unwrap().contains("nonsense"));
        fs::write(&state, "mdcap-pins=9\n").unwrap();
        assert!(store.restore().is_err());
        assert!(second.exists());
        // A picture of another size is not shown.
        store.clear().unwrap();
        store.keep(&one, &image).unwrap();
        fs::write(&state, good.replace("12,9", "9,12")).unwrap();
        assert!(store.restore().unwrap().pins.is_empty());
        // Only this module's names go.
        for name in ["notes.txt", "x-1.png"] {
            fs::write(folder.join(name), b"mine").unwrap();
        }
        store.clear().unwrap();
        let mut left: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["notes.txt", "x-1.png"]);
        assert!(is_picture(&PinStore::picture_of(&one)));
        assert!(!is_picture(
            &PinStore::picture_of(&one).replace("-1.", "-01.")
        ));
    }
}
