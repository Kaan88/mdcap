//! Starring captures: one journal record each, under the journal's lock.

use super::*;

/// Stars a capture, or takes its star away. Returns whether that changed anything.
pub fn star(root: &Path, id: CaptureId, on: bool) -> io::Result<bool> {
    star_all(root, &[id], on).map(|changed| changed == 1)
}

/// [`star`] for several captures, written and flushed as one append. Returns how many changed.
///
/// All of them must be in the library: one that is not is an error, and then nothing is
/// written. A capture whose star was only assumed, because the record of it is damaged, gets a
/// record also when the answer is the same, so the doubt is settled.
pub fn star_all(root: &Path, ids: &[CaptureId], on: bool) -> io::Result<usize> {
    let _lock = lock(root)?;
    let library = read_captures(root)?;
    let mut records = Vec::new();
    for (at, &id) in ids.iter().enumerate() {
        let capture = library.get(id).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("Capture {id} is not in the library"),
            )
        })?;
        let known = capture.starred == on && !library.star_assumed.contains(&id);
        if !known && !ids[..at].contains(&id) {
            records.push(Record::Starred {
                id,
                starred: on,
                extra: vec![],
            });
        }
    }
    let changed = records.len();
    if changed > 0 {
        let (mut file, tail) = journal_tail(root)?;
        append(&mut file, &tail, records)?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library(name: &str) -> (PathBuf, Vec<CaptureId>) {
        let root = std::env::temp_dir().join(format!("mdcap-star-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let ids: Vec<_> = (0..3).map(|n| CaptureId::new(1_000 + n, 1)).collect();
        let mut text = journal::header();
        for &id in &ids {
            text.push_str(&journal::encode(&Record::Created {
                id,
                time_ms: id.time_ms(),
                kind: CaptureKind::Screenshot,
                width: 1,
                height: 1,
                app: String::new(),
                title: String::new(),
                taken: String::new(),
                extra: vec![],
            }));
        }
        fs::write(root.join("journal.txt"), text).unwrap();
        (root, ids)
    }

    fn starred(root: &Path) -> Vec<CaptureId> {
        let library = read_captures(root).unwrap();
        let mut ids: Vec<_> = library
            .captures
            .iter()
            .filter(|c| c.starred)
            .map(|c| c.id)
            .collect();
        ids.sort();
        ids
    }

    #[test]
    fn a_star_is_kept_in_the_journal_and_taken_away_again() {
        let (root, ids) = library("round");
        assert!(star(&root, ids[1], true).unwrap());
        assert_eq!(starred(&root), [ids[1]]);
        let before = fs::read(root.join("journal.txt")).unwrap();
        assert!(!star(&root, ids[1], true).unwrap());
        assert_eq!(fs::read(root.join("journal.txt")).unwrap(), before);
        assert_eq!(star_all(&root, &[ids[0], ids[1], ids[0]], true).unwrap(), 1);
        assert_eq!(starred(&root), [ids[0], ids[1]]);
        assert_eq!(star_all(&root, &ids, false).unwrap(), 2);
        assert!(starred(&root).is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_capture_that_is_not_there_stops_the_whole_append() {
        let (root, ids) = library("unknown");
        fs::OpenOptions::new()
            .append(true)
            .open(root.join("journal.txt"))
            .unwrap()
            .write_all(
                journal::encode(&Record::Deleted {
                    id: ids[2],
                    extra: vec![],
                })
                .as_bytes(),
            )
            .unwrap();
        let before = fs::read(root.join("journal.txt")).unwrap();
        let error = star_all(&root, &[ids[0], ids[2]], true).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(fs::read(root.join("journal.txt")).unwrap(), before);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_star_after_a_torn_last_line_starts_a_line_of_its_own() {
        let (root, ids) = library("torn");
        let line = journal::encode(&Record::Starred {
            id: ids[0],
            starred: true,
            extra: vec![],
        });
        let mut text = fs::read_to_string(root.join("journal.txt")).unwrap();
        text.push_str(&line[..line.len() - 6]);
        fs::write(root.join("journal.txt"), text).unwrap();
        // The torn record leaves the star assumed; saying so again settles it.
        assert!(star(&root, ids[0], true).unwrap());
        assert!(read_captures(&root).unwrap().star_assumed.is_empty());
        assert!(star(&root, ids[1], true).unwrap());
        assert_eq!(starred(&root), [ids[0], ids[1]]);
        fs::remove_dir_all(root).unwrap();
    }
}
