//! A scrolling capture: its rows on disk while the page is joined, and the joined picture as
//! the capture's confirmed pixels.
//!
//! The rows are kept in the capture's own folder under the name of a durable write's
//! temporary file. A crash therefore leaves an ordinary original beside such a file, and what
//! already sweeps those files (recovery, a discard, cleanup) sweeps this one: no version of
//! mdcap needs to know it.
//!
//! The joined picture is the capture's `exact.png`, and the selection record gives its size.
//! That is how a picture whose pixels are not in the original has always been recorded, so
//! every reader shows it, an older one included. The region on the desktop is recorded beside
//! it, for "last region" and for whoever reads the record.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

use mdcap_model::{geom::Rect, overlay::RegionDisplay};
use mdshared_text::image::Image;

use crate::{ConfirmedPicture, Stored, commit_confirmed_picture, png};

/// The rows of a page that no later picture can change, in the capture's folder. The file goes
/// with this value.
pub struct Rows {
    path: PathBuf,
    /// Locked for as long as it is open, so that another process's sweep leaves it alone.
    file: Option<File>,
    width: usize,
    rows: usize,
}

impl Rows {
    /// Starts an empty file for a page of this width.
    pub fn create(stored: &Stored, width: usize) -> io::Result<Self> {
        if width == 0 {
            return Err(io::Error::other("A page needs a width"));
        }
        let (path, file) = loop {
            let path = stored.directory.join(format!(
                ".mdcap-{}-{}.tmp",
                std::process::id(),
                crate::NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            let opened = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path);
            match opened {
                Ok(file) => break (path, file),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        };
        let rows = Self {
            path,
            file: Some(file),
            width,
            rows: 0,
        };
        rows.file()?.lock()?;
        Ok(rows)
    }

    fn file(&self) -> io::Result<&File> {
        self.file
            .as_ref()
            .ok_or_else(|| io::Error::other("The rows are closed"))
    }

    /// How many rows are stored.
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Adds whole rows of XRGB words. When this fails the rows stored before are still whole,
    /// and these are not stored.
    pub fn append(&mut self, pixels: &[u32]) -> io::Result<()> {
        if !pixels.len().is_multiple_of(self.width) {
            return Err(io::Error::other("Rows of another width"));
        }
        let mut bytes = Vec::with_capacity(pixels.len() * 3);
        for pixel in pixels {
            let [b, g, r, _] = pixel.to_le_bytes();
            bytes.extend_from_slice(&[r, g, b]);
        }
        let end = (self.rows * self.width * 3) as u64;
        let mut file = self.file()?;
        // A write that failed may have left part of a row behind.
        file.seek(SeekFrom::Start(end))?;
        file.write_all(&bytes)?;
        self.rows += pixels.len() / self.width;
        Ok(())
    }

    /// The whole page: the stored rows and then `rest`, those still held in memory.
    pub fn picture(&self, rest: &[u32]) -> io::Result<Image> {
        let too_large = || io::Error::other("The page is too large for one picture");
        let rows = self.rows + rest.len() / self.width;
        let pixels = rows.checked_mul(self.width).ok_or_else(too_large)?;
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(pixels.checked_mul(4).ok_or_else(too_large)?)
            .map_err(|_| too_large())?;
        let mut file = self.file()?;
        file.seek(SeekFrom::Start(0))?;
        let mut left = self.rows;
        let mut bytes = Vec::new();
        while left > 0 {
            let now = left.min(256);
            bytes.resize(now * self.width * 3, 0);
            file.read_exact(&mut bytes)?;
            for &[r, g, b] in bytes.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
            left -= now;
        }
        for pixel in &rest[..(rows - self.rows) * self.width] {
            let [b, g, r, _] = pixel.to_le_bytes();
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
        let size = |n: usize| u32::try_from(n).map_err(|_| too_large());
        Image::new(size(self.width)?, size(rows)?, rgba).ok_or_else(too_large)
    }
}

impl Drop for Rows {
    fn drop(&mut self) {
        // Windows does not remove a file that is open here.
        drop(self.file.take());
        let _ = fs::remove_file(&self.path);
    }
}

/// Makes the joined picture the capture's pixels, on disk and in the journal, before it goes
/// anywhere. `region` is what was watched on the desktop, on `displays`. Answers the selection
/// that was recorded: the region's place with the picture's size.
pub fn commit(
    root: &Path,
    stored: &Stored,
    region: Rect,
    displays: &[RegionDisplay],
    picture: &Image,
    automatic: bool,
) -> io::Result<Rect> {
    let size = |n: u32| i32::try_from(n).map_err(io::Error::other);
    let selection = Rect::new(
        region.x,
        region.y,
        size(picture.width)?,
        size(picture.height)?,
    );
    let mut record: Vec<String> = vec![
        "selection_rounding=none".into(),
        format!(
            "scrolled=v1;{},{},{},{}",
            region.x, region.y, region.w, region.h
        ),
    ];
    // "Last region" goes by these, so it repeats the region and not the page's height.
    record.extend(
        displays
            .iter()
            .filter_map(|display| display.record_piece(region)),
    );
    let source = if automatic {
        "scrolling source=gdi wheel=automatic"
    } else {
        "scrolling source=gdi wheel=user"
    };
    commit_confirmed_picture(
        root,
        stored,
        selection,
        &png(picture)?,
        source,
        &record,
        ConfirmedPicture::Live,
    )?;
    Ok(selection)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{sample, test_root};
    use std::time::Duration;

    fn picture(width: u32, height: u32) -> (Vec<u32>, Image) {
        let pixels: Vec<u32> = (0..width * height)
            .map(|i| i.wrapping_mul(0x01_0305) & 0xff_ffff)
            .collect();
        let rgba = pixels
            .iter()
            .flat_map(|p| {
                let [b, g, r, _] = p.to_le_bytes();
                [r, g, b, 255]
            })
            .collect();
        (pixels, Image::new(width, height, rgba).unwrap())
    }

    fn capture(label: &str) -> (PathBuf, Stored) {
        let root = test_root(label);
        let desktop = Rect::new(-4, 0, 12, 6);
        let stored = crate::store_fast(&root, &sample(desktop, &[desktop]), &[0; 72]).unwrap();
        (root, stored)
    }

    fn temps(stored: &Stored) -> usize {
        fs::read_dir(&stored.directory)
            .unwrap()
            .filter(|e| {
                crate::owned::is_write_temp(e.as_ref().unwrap().file_name().to_str().unwrap())
            })
            .count()
    }

    /// The sizes the library lists its captures with.
    fn listed(root: &Path) -> Vec<(u32, u32)> {
        let history = crate::history(root).unwrap();
        (history.entries.iter())
            .map(|entry| crate::history::confirmed_size(&entry.capture))
            .collect()
    }

    #[test]
    fn rows_come_back_with_those_still_in_memory_and_the_file_goes() {
        let (root, stored) = capture("scroll-rows");
        // More than one read's worth of rows.
        let (pixels, whole) = picture(7, 700);
        let mut rows = Rows::create(&stored, 7).unwrap();
        assert_eq!(temps(&stored), 1);
        rows.append(&pixels[..7 * 300]).unwrap();
        rows.append(&[]).unwrap();
        rows.append(&pixels[7 * 300..7 * 650]).unwrap();
        assert!(rows.append(&pixels[..5]).is_err());
        assert_eq!(rows.rows(), 650);
        assert_eq!(rows.picture(&pixels[7 * 650..]).unwrap().rgba, whole.rgba);
        // Reading leaves the file as it was: it can still grow.
        rows.append(&pixels[7 * 650..]).unwrap();
        let read = rows.picture(&[]).unwrap();
        assert_eq!((read.width, read.height), (7, 700));
        assert_eq!(read.rgba, whole.rgba);
        drop(rows);
        assert_eq!(temps(&stored), 0);
        assert!(Rows::create(&stored, 0).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_joined_picture_taller_than_the_desktop_is_the_captures_picture() {
        let (root, stored) = capture("scroll-commit");
        let (_, page) = picture(6, 90);
        let region = Rect::new(-2, 1, 6, 4);
        let displays = [
            RegionDisplay {
                id: 7,
                bounds: Rect::new(-4, 0, 12, 6),
                dpi: 96,
            },
            RegionDisplay {
                id: 8,
                bounds: Rect::new(8, 0, 12, 6),
                dpi: 96,
            },
        ];
        let selection = commit(&root, &stored, region, &displays, &page, false).unwrap();
        assert_eq!(selection, Rect::new(-2, 1, 6, 90));

        let (shown, source) = crate::load_stored_screenshot(&root, &stored).unwrap();
        assert_eq!(shown.rgba, page.rgba);
        assert_eq!(source.output(), crate::Output::Allowed);
        crate::verify_screenshot_output(&root, &source).unwrap();
        // The library lists it with the page's size, and the original stays as it was.
        assert_eq!(listed(&root), [(6, 90)]);
        // "Last region" repeats what was watched, not the page's height.
        let last = crate::last_region(&root, &displays).unwrap().unwrap();
        assert_eq!(last.bounds, region);
        let meta = fs::read_to_string(stored.directory.join(crate::owned::META)).unwrap();
        assert!(meta.contains("scrolled=v1;-2,1,6,4\n"));
        assert!(meta.contains("outcome=confirmed-live\n"));
        fs::remove_dir_all(root).unwrap();
    }

    /// The joiner's limits and the reader's are in two crates, and a page that is stored must
    /// be one that can be shown.
    #[test]
    fn the_longest_page_can_be_read_back() {
        let (root, stored) = capture("scroll-longest");
        let limits = mdcap_model::join::Limits::PRODUCT;
        let width = 64;
        let (_, page) = picture(width, limits.rows as u32);
        let region = Rect::new(-4, 0, width as i32, 6);
        commit(&root, &stored, region, &[], &page, false).unwrap();
        let (shown, source) = crate::load_stored_screenshot(&root, &stored).unwrap();
        assert_eq!(shown.rgba, page.rgba);
        crate::verify_screenshot_output(&root, &source).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_crash_while_joining_leaves_an_ordinary_original() {
        let (root, stored) = capture("scroll-crash");
        let (pixels, _) = picture(6, 50);
        let mut rows = Rows::create(&stored, 6).unwrap();
        rows.append(&pixels).unwrap();
        // The process is gone: the file is closed, and nothing removed it.
        let path = rows.path.clone();
        drop(rows.file.take());
        std::mem::forget(rows);
        assert!(path.exists());
        crate::remove_temps(&stored.directory, Duration::ZERO).unwrap();
        assert!(!path.exists());
        assert_eq!(listed(&root), [(12, 6)]);
        assert!(stored.directory.join(crate::owned::ORIGINAL).is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_open_file_is_not_swept() {
        let (root, stored) = capture("scroll-open");
        let mut rows = Rows::create(&stored, 6).unwrap();
        rows.append(&[1; 12]).unwrap();
        crate::remove_temps(&stored.directory, Duration::ZERO).unwrap();
        assert_eq!(temps(&stored), 1);
        assert_eq!(rows.picture(&[]).unwrap().height, 2);
        drop(rows);
        fs::remove_dir_all(root).unwrap();
    }
}
