//! The picture a pin shows, and the pins that come back at the next start.
//!
//! **The picture** is the verified output of the capture, the same pixels Copy gives:
//! annotations and redactions are burned in and what the selection cut out is transparent. The
//! pin keeps it in memory, so deleting the capture does not take the pin off the screen.
//!
//! **The saved state** exists only while "Restore pins at startup" is on, in `<library>\pins`:
//! `pins.txt` (places, zoom, opacity; no titles) and one PNG for each pin, because the picture a
//! capture gives can change after it was pinned. A PNG is written before the line that names it
//! and removed after it. At a restore the journal is asked first: a capture that was deleted is
//! not brought back, and its PNG is removed.
//!
//! Only files with this module's own names are ever removed, and a restore removes none when the
//! state or the journal could not be read whole. Call from a file worker.

use super::*;
use mdcap_model::pins::{self, Pin};

/// A capture's picture as it is shown when pinned.
pub struct Pinned {
    /// The pixels as they were delivered.
    pub image: Image,
    /// The desktop rectangle they were captured from.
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
    let rect = source.selection();
    let image = annotations::output(root, &source)?;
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
    /// Pins whose capture was deleted. They are forgotten, as the user asked by deleting it.
    pub deleted: usize,
    /// What could not be read, in words. Its files stay until the next [`PinStore::write`].
    pub failed: Vec<String>,
}

/// The saved state of the pins of one library.
pub struct PinStore {
    root: PathBuf,
}

impl PinStore {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
        }
    }

    fn directory(&self) -> PathBuf {
        self.root.join("pins")
    }

    fn state(&self) -> PathBuf {
        self.directory().join("pins.txt")
    }

    fn picture(pin: &Pin) -> String {
        format!("{}-{}.png", pin.id.to_text(), pin.serial)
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

    /// Keeps a pin's picture for the next start. Call before [`Self::write`] names the pin.
    pub fn keep(&self, pin: &Pin, image: &Image) -> io::Result<()> {
        let directory = self
            .open(true)?
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        write_through(
            &directory,
            &directory.join(Self::picture(pin)),
            &png(image)?,
            true,
            false,
        )
    }

    /// Makes these the pins of the next start and removes the pictures of all others.
    pub fn write(&self, pins: &[Pin]) -> io::Result<()> {
        if pins.is_empty() {
            return self.clear();
        }
        let directory = self
            .open(true)?
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        write_through(
            &directory,
            &self.state(),
            pins::to_text(pins).as_bytes(),
            true,
            false,
        )?;
        self.remove_others(&directory, pins)
    }

    /// Forgets every pin. Removes this module's own files, then the folder if nothing is left.
    pub fn clear(&self) -> io::Result<()> {
        let Some(directory) = self.open(false)? else {
            return Ok(());
        };
        match fs::remove_file(self.state()) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        self.remove_others(&directory, &[])?;
        let _ = fs::remove_dir(&directory);
        Ok(())
    }

    fn remove_others(&self, directory: &Path, pins: &[Pin]) -> io::Result<()> {
        let keep: BTreeSet<String> = pins.iter().map(Self::picture).collect();
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !keep.contains(name) && is_picture(name) && entry.file_type()?.is_file() {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    /// The pins to bring back.
    ///
    /// A pin whose capture the journal no longer has is forgotten here and now. When the state
    /// or the journal is damaged, whatever can be read comes back and no file is removed.
    pub fn restore(&self) -> io::Result<Back> {
        let mut back = Back::default();
        let Some(directory) = self.open(false)? else {
            return Ok(back);
        };
        let bytes = match history::bounded_asset(&directory, "pins.txt", 64 * 1024) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(back),
            Err(error) => return Err(error),
        };
        let saved = std::str::from_utf8(&bytes)
            .ok()
            .and_then(pins::from_text)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the saved pins are damaged or from a later version",
                )
            })?;
        let journal = read_captures(&self.root)?;
        if saved.damaged != 0 {
            back.failed
                .push(format!("{} damaged lines of saved pins", saved.damaged));
        }
        for pin in saved.pins {
            let Some(capture) = journal.get(pin.id) else {
                back.deleted += 1;
                continue;
            };
            match self.saved_picture(&directory, &pin) {
                Ok(image) => back.pins.push(Restored {
                    title: title_of(capture),
                    pin,
                    image,
                }),
                // It may be readable next time.
                Err(error) => back.failed.push(format!("{}: {error}", pin.id.to_text())),
            }
        }
        if back.deleted != 0 && back.failed.is_empty() && journal.damaged == 0 {
            let pins: Vec<_> = back.pins.iter().map(|r| r.pin.clone()).collect();
            self.write(&pins)?;
        }
        Ok(back)
    }

    fn saved_picture(&self, directory: &Path, pin: &Pin) -> io::Result<Image> {
        const LIMIT: u64 = 512 * 1024 * 1024;
        let bytes = history::bounded_asset(directory, &Self::picture(pin), LIMIT)?;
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
    name.strip_suffix(".png")
        .and_then(|stem| stem.rsplit_once('-'))
        .is_some_and(|(id, serial)| {
            CaptureId::parse(id).is_some_and(|parsed| parsed.to_text() == id)
                && serial
                    .parse::<u32>()
                    .is_ok_and(|number| number.to_string() == serial)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::geom::Pt;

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
        let store = PinStore::new(&dir.0);
        assert!(store.restore().unwrap().pins.is_empty());
        let mut pins = [pin(1, &kept, rect), pin(2, &gone, rect)];
        pins[0].zoom_by(2, Pt::new(0, 10));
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
        // Deleted by the user: not brought back, and its picture goes now.
        discard(&dir.0, &gone).unwrap();
        let found = store.restore().unwrap();
        assert_eq!((found.pins.len(), found.deleted), (1, 1));
        assert!(found.failed.is_empty());
        let files = || fs::read_dir(dir.0.join("pins")).unwrap().count();
        assert_eq!(files(), 2);
        assert_eq!(store.restore().unwrap().deleted, 0);
        // Closing the last one leaves nothing behind.
        store.write(&[]).unwrap();
        assert!(!dir.0.join("pins").exists());
        store.clear().unwrap();
    }

    #[test]
    fn nothing_is_removed_on_damage_and_never_a_foreign_file() {
        let dir = Dir::new();
        let rect = Rect::new(-10, 8, 12, 9);
        let stored = capture(&dir.0, "A", rect);
        let store = PinStore::new(&dir.0);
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
        let second = folder.join(PinStore::picture(&two));
        fs::write(&second, b"not a picture").unwrap();
        let found = store.restore().unwrap();
        assert_eq!((found.pins.len(), found.failed.len()), (1, 2));
        assert!(second.exists());
        fs::write(&state, "mdcap-pins=9\n").unwrap();
        assert!(store.restore().is_err());
        assert!(second.exists());
        // A picture of another size is not shown.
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
        assert!(is_picture(&PinStore::picture(&one)));
        assert!(!is_picture(&PinStore::picture(&one).replace("-1.", "-01.")));
    }
}
