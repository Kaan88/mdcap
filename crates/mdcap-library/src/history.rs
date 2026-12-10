use super::*;
use mdcap_model::overlay::Rounded;

/// One live capture and its durable directory, if available.
#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub capture: journal::Capture,
    pub directory: Option<PathBuf>,
}

/// Lists captures in journal order, including unused screenshots and missing assets.
pub fn history(root: &Path) -> io::Result<Vec<HistoryEntry>> {
    let mut captures = read_captures(root)?.captures;
    captures.retain(|capture| match capture.kind {
        CaptureKind::Screenshot => true,
        CaptureKind::Recording => !recording::discard_intent_path(root, capture.id).exists(),
        _ => false,
    });
    captures.sort_by_key(|capture| std::cmp::Reverse((capture.time_ms, capture.id)));
    if captures.is_empty() {
        return Ok(Vec::new());
    }
    let mut directories = BTreeMap::new();
    walk_capture_dirs(root, 0, &|| Ok(()), &mut |id, path| {
        // Ambiguous directories must never supply the pixels for an ID.
        directories
            .entry(id)
            .and_modify(|path| *path = None)
            .or_insert(Some(path));
        Ok(())
    })?;
    Ok(captures
        .into_iter()
        .map(|capture| HistoryEntry {
            directory: directories.remove(&capture.id).flatten(),
            capture,
        })
        .collect())
}

pub fn screenshot_by_capture(
    root: &Path,
    capture: journal::Capture,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<Image> {
    let mut directory = None;
    walk_capture_dirs(root, 0, &check, &mut |id, path| {
        if id == capture.id && directory.replace(path).is_some() {
            return Err(io::Error::other("Duplicate screenshot directories"));
        }
        Ok(())
    })?;
    check()?;
    screenshot_picture(&HistoryEntry { capture, directory })
}

pub(super) fn walk_capture_dirs(
    path: &Path,
    depth: usize,
    check: &impl Fn() -> io::Result<()>,
    visit: &mut impl FnMut(CaptureId, PathBuf) -> io::Result<()>,
) -> io::Result<()> {
    check()?;
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        check()?;
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let id = if depth == 3 {
            let Some(id) = capture_dir_id(name) else {
                continue;
            };
            Some(id)
        } else {
            if !digits(name, if depth == 0 { 4 } else { 2 }) {
                continue;
            }
            None
        };
        let child = entry.path();
        let metadata = match fs::symlink_metadata(&child) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if metadata.is_dir() && !is_reparse_point(&metadata) {
            if let Some(id) = id {
                visit(id, child)?;
            } else {
                walk_capture_dirs(&child, depth + 1, check, visit)?;
            }
        }
    }
    Ok(())
}

fn parse_geometry<const N: usize>(text: &str) -> io::Result<[i32; N]> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid screenshot geometry");
    let values = text
        .split(',')
        .map(|part| part.parse().map_err(|_| invalid()))
        .collect::<io::Result<Vec<_>>>()?;
    values.try_into().map_err(|_| invalid())
}

fn geometry(text: &str) -> io::Result<Rect> {
    let [x, y, w, h] = parse_geometry(text)?;
    if w <= 0 || h <= 0 || x.checked_add(w).is_none() || y.checked_add(h).is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid screenshot bounds",
        ));
    }
    Ok(Rect::new(x, y, w, h))
}

fn field<'a>(lines: impl Iterator<Item = &'a str>, key: &str) -> Option<&'a str> {
    lines
        .filter_map(|line| line.split_once('='))
        .filter_map(|(name, value)| (name == key).then_some(value))
        .last()
}

fn read_asset(directory: &Path, name: &str) -> io::Result<Vec<u8>> {
    let path = directory.join(name);
    let metadata = fs::symlink_metadata(&path)
        .map_err(|e| io::Error::new(e.kind(), format!("{name}: {e}")))?;
    if !metadata.is_file() || is_reparse_point(&metadata) || metadata.len() > 512 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid {name}"),
        ));
    }
    fs::read(path)
}

/// Resolves the screenshot's SDR pixels from the journal commit and durable original.
pub fn screenshot_picture(entry: &HistoryEntry) -> io::Result<Image> {
    let directory = entry.directory.as_deref().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Screenshot directory is missing or ambiguous",
        )
    })?;
    let committed = |key| field(entry.capture.extras.used.iter().map(String::as_str), key);
    let selection = committed("selection")
        .filter(|value| !value.is_empty())
        .map(geometry)
        .transpose()?;
    let exact = committed("picture_file") == Some("exact.png");
    let name = if exact { "exact.png" } else { "original.png" };
    let bytes = read_asset(directory, name)?;
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Damaged {name}: expected a PNG"),
        ));
    }
    let original = decode_original(&bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("Damaged {name}: {e}")))?;
    if exact {
        if let Some(selection) = selection
            && (original.width != selection.w as u32 || original.height != selection.h as u32)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Exact PNG size differs from the selection",
            ));
        }
        return Ok(original);
    }
    let Some(selection) = selection else {
        return Ok(original);
    };
    let meta = String::from_utf8(read_asset(directory, "meta.txt")?).map_err(io::Error::other)?;
    let bounds = geometry(field(meta.lines(), "region").unwrap_or_default())?;
    if bounds.intersect(selection) != Some(selection)
        || original.width != bounds.w as u32
        || original.height != bounds.h as u32
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Selection lies outside the durable original",
        ));
    }
    let coverage = match committed("selection_coverage") {
        Some(value) => value
            .split(';')
            .map(geometry)
            .collect::<io::Result<Vec<_>>>()?,
        None => vec![selection],
    };
    let stride = original.width as usize * 4;
    let width = selection.w as usize * 4;
    let mut rgba = vec![0; width * selection.h as usize];
    for piece in coverage
        .into_iter()
        .filter_map(|piece| piece.intersect(selection))
    {
        let span = piece.w as usize * 4;
        for row in piece.y..piece.bottom() {
            let src = (row - bounds.y) as usize * stride + (piece.x - bounds.x) as usize * 4;
            let dst = (row - selection.y) as usize * width + (piece.x - selection.x) as usize * 4;
            rgba[dst..dst + span].copy_from_slice(&original.rgba[src..src + span]);
        }
    }
    if let Some(value) = committed("selection_rounding") {
        let [x, y, w, h, radius] = parse_geometry(value)?;
        let frame = geometry(&format!("{x},{y},{w},{h}"))?;
        if !(0..=4096).contains(&radius) || radius > frame.w.min(frame.h) / 2 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid screenshot rounding",
            ));
        }
        Rounded { frame, radius }.apply(selection, &mut rgba);
    }
    Image::new(selection.w as u32, selection.h as u32, rgba)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid screenshot pixels"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "mdcap-history-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn journal(&self, records: &[Record]) {
            fs::write(
                self.0.join("journal.txt"),
                records.iter().map(journal::encode).collect::<String>(),
            )
            .unwrap();
        }

        fn directory(&self, id: CaptureId) -> PathBuf {
            let path = self.0.join("2026/12/11").join(format!("105000-{id}"));
            fs::create_dir_all(&path).unwrap();
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn created(id: CaptureId, time_ms: u64, kind: CaptureKind) -> Record {
        Record::Created {
            id,
            time_ms,
            kind,
            width: 3,
            height: 2,
            app: String::new(),
            title: String::new(),
            taken: "test".into(),
            extra: vec![],
        }
    }

    #[test]
    fn empty_library_and_newest_first_mixed_history_with_missing_assets() {
        let root = Fixture::new();
        assert!(history(&root.0).unwrap().is_empty());
        let shot = CaptureId::new(2, 0);
        let recording = CaptureId::new(1, 0);
        let deleted = CaptureId::new(3, 0);
        let recording_folder = root.directory(recording);
        root.journal(&[
            created(recording, 20, CaptureKind::Recording),
            created(shot, 10, CaptureKind::Screenshot),
            Record::Used {
                id: shot,
                used: false,
                extra: vec![],
            },
            Record::Finished {
                id: recording,
                duration_ms: 8000,
                bytes: 27,
                extra: vec![],
            },
            created(deleted, 30, CaptureKind::Screenshot),
            Record::Deleted {
                id: deleted,
                extra: vec![],
            },
        ]);
        let list = history(&root.0).unwrap();
        assert_eq!(
            list.iter()
                .map(|entry| entry.capture.id)
                .collect::<Vec<_>>(),
            [recording, shot]
        );
        assert_eq!(list[0].directory.as_ref(), Some(&recording_folder));
        assert_eq!(list[0].capture.finished.as_ref().unwrap().duration_ms, 8000);
        assert!(list[1].directory.is_none());
        assert!(!list[1].capture.used);
        assert_eq!(
            screenshot_picture(&list[1]).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn screenshot_provenance_uses_only_committed_exact_and_restores_a_negative_origin_crop() {
        let root = Fixture::new();
        let id = CaptureId::new(1, 0);
        let directory = root.directory(id);
        let mut entry = HistoryEntry {
            capture: journal::Capture::new(id, 10, CaptureKind::Screenshot),
            directory: Some(directory.clone()),
        };
        let base = Image::new(
            3,
            2,
            [
                [3, 3, 3, 255],
                [8, 8, 8, 255],
                [0, 0, 0, 0],
                [4, 4, 4, 255],
                [9, 9, 9, 255],
                [5, 5, 5, 255],
            ]
            .concat(),
        )
        .unwrap();
        let exact = Image::new(2, 2, [51, 0, 0, 255].repeat(4)).unwrap();
        let original_png = png(&base).unwrap();
        fs::write(directory.join("original.png"), &original_png).unwrap();
        fs::write(directory.join("exact.png"), png(&exact).unwrap()).unwrap();
        fs::write(
            directory.join("meta.txt"),
            "region=-3,-4,3,2\npicture_file=exact.png\n",
        )
        .unwrap();
        assert_eq!(screenshot_picture(&entry).unwrap().rgba, base.rgba);
        entry.capture.extras.used = vec![
            "selection=-2,-4,2,2".into(),
            "selection_coverage=-2,-4,1,2;-1,-4,1,1".into(),
            "selection_rounding=-3,-4,3,2,1".into(),
        ];
        let mut expected = [[8, 8, 8, 255], [0, 0, 0, 0], [9, 9, 9, 255], [0, 0, 0, 0]].concat();
        Rounded {
            frame: Rect::new(-3, -4, 3, 2),
            radius: 1,
        }
        .apply(Rect::new(-2, -4, 2, 2), &mut expected);
        assert_eq!(screenshot_picture(&entry).unwrap().rgba, expected);
        entry
            .capture
            .extras
            .used
            .push("picture_file=exact.png".into());
        assert_eq!(screenshot_picture(&entry).unwrap().rgba, exact.rgba);
        fs::write(directory.join("exact.png"), b"damaged").unwrap();
        assert!(
            screenshot_picture(&entry)
                .unwrap_err()
                .to_string()
                .contains("Damaged exact.png")
        );
        fs::remove_file(directory.join("exact.png")).unwrap();
        assert_eq!(
            screenshot_picture(&entry).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            fs::read(directory.join("original.png")).unwrap(),
            original_png
        );
    }
}
