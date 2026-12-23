use super::*;
use crate::tests::{sample, test_root};
use std::cell::RefCell;

/// A library whose captures have the files their writers give them.
struct Library(PathBuf);

impl Library {
    fn new(label: &str) -> Library {
        let root = test_root(&format!("acts-{label}"));
        fs::create_dir_all(root.join("tmp")).unwrap();
        fs::write(root.join("journal.txt"), journal::header()).unwrap();
        Library(root)
    }

    fn shot(&self) -> Stored {
        let bounds = Rect::new(0, 0, 1, 1);
        store_fast(&self.0, &sample(bounds, &[bounds]), &[0]).unwrap()
    }

    fn append(&self, text: &str) {
        OpenOptions::new()
            .append(true)
            .open(self.0.join("journal.txt"))
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    fn record(&self, record: Record) {
        self.append(&journal::encode(&record));
    }

    /// A recording with every file its writers can leave.
    fn clip(&self, n: u64, finished: Option<&str>) -> (CaptureId, PathBuf) {
        let id = CaptureId::new(1_000_000 + n, 0);
        self.record(Record::Created {
            id,
            time_ms: id.time_ms(),
            kind: CaptureKind::Recording,
            width: 2,
            height: 2,
            app: "Reel".into(),
            title: String::new(),
            taken: "wgc".into(),
            extra: vec![],
        });
        if let Some(extra) = finished {
            self.record(Record::Finished {
                id,
                duration_ms: 1000,
                bytes: 4,
                extra: if extra.is_empty() {
                    vec![]
                } else {
                    vec![extra.into()]
                },
            });
        }
        let directory = self.0.join(format!("2026/12/04/140213-{id}"));
        fs::create_dir_all(&directory).unwrap();
        for name in owned::RECORDING {
            if *name != completion::PENDING {
                fs::write(directory.join(name), b"clip").unwrap();
            }
        }
        fs::write(directory.join("cuts.txt.12.0.tmp"), b"cut").unwrap();
        (id, directory)
    }

    fn journal(&self) -> String {
        fs::read_to_string(self.0.join("journal.txt")).unwrap()
    }

    fn state(&self) -> journal::Replayed {
        journal::replay(&self.journal())
    }

    fn marked(&self, id: CaptureId) -> bool {
        marker(&self.0, id).exists()
    }

    fn working(&self, id: CaptureId, kind: &str) -> PathBuf {
        let path = self.0.join("tmp").join(format!("{id}.{kind}"));
        fs::write(&path, b"").unwrap();
        path
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn deleted(ids: &[CaptureId]) -> Deletion {
    Deletion {
        deleted: ids.to_vec(),
        ..Deletion::default()
    }
}

fn kept(id: CaptureId, why: Kept) -> Deletion {
    Deletion {
        kept: vec![(id, why)],
        ..Deletion::default()
    }
}

// Stars.

#[test]
fn a_star_is_set_and_taken_in_one_record_each() {
    let lib = Library::new("star");
    let (first, second) = (lib.shot().id, lib.shot().id);
    let done = set_starred(&lib.0, &[second, first, second], true).unwrap();
    assert_eq!(done.written, [second, first]);
    assert!(done.gone.is_empty());
    assert!(lib.state().get(first).unwrap().starred && lib.state().get(second).unwrap().starred);

    let before = lib.journal();
    assert_eq!(
        set_starred(&lib.0, &[first], true).unwrap(),
        Starred::default()
    );
    assert_eq!(lib.journal(), before, "it was starred already");

    let stranger = CaptureId::new(7, 7);
    let done = set_starred(&lib.0, &[first, stranger], false).unwrap();
    assert_eq!((done.written, done.gone), (vec![first], vec![stranger]));
    assert!(!lib.state().get(first).unwrap().starred);
    assert!(lib.state().get(second).unwrap().starred);
    assert_eq!(lib.state().damaged, 0);
}

#[test]
fn a_damaged_star_is_a_star_until_the_user_says_otherwise() {
    for starred in [true, false] {
        let lib = Library::new("star-damaged");
        let id = lib.shot().id;
        // The record that would have taken a star away, torn by a crash.
        let torn = journal::encode(&Record::Starred {
            id,
            starred: false,
            extra: vec![],
        });
        lib.append(&torn[..torn.len() - 6]);
        assert!(lib.state().get(id).unwrap().starred);
        assert!(lib.state().star_assumed.contains(&id));
        assert_eq!(
            set_starred(&lib.0, &[id], starred).unwrap().written,
            [id],
            "the doubt was not settled"
        );
        let state = lib.state();
        assert_eq!(state.get(id).unwrap().starred, starred);
        assert!(state.star_assumed.is_empty());
        assert_eq!(state.damaged, 1, "the torn line took the new one with it");
    }
}

#[test]
fn a_star_of_a_deleted_capture_or_an_empty_library_writes_nothing() {
    let nowhere = test_root("acts-nowhere");
    let id = CaptureId::new(1, 0);
    assert_eq!(set_starred(&nowhere, &[id], true).unwrap().gone, [id]);
    assert_eq!(
        delete_captures(&nowhere, &[id]).unwrap(),
        kept(id, Kept::Gone)
    );
    assert!(!nowhere.exists());

    let lib = Library::new("star-gone");
    let (gone, _stays) = (lib.shot(), lib.shot());
    discard(&lib.0, &gone).unwrap();
    let before = lib.journal();
    assert_eq!(
        set_starred(&lib.0, &[gone.id], true).unwrap().gone,
        [gone.id]
    );
    assert_eq!(lib.journal(), before);
}

#[test]
fn a_journal_of_a_newer_mdcap_is_not_written() {
    let lib = Library::new("newer");
    let shot = lib.shot();
    let old = lib.journal();
    let mut line = format!("#mdcap-journal {}", journal::VERSION + 1);
    // The checksum of the header line, as the journal writes it: FNV-1a.
    let mut sum = 0xcbf2_9ce4_8422_2325_u64;
    for byte in line.bytes() {
        sum = (sum ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    line.push_str(&format!("\t{sum:016x}\n"));
    let newer = old.replacen(&journal::header(), &line, 1);
    assert!(journal::replay(&newer).newer_than_known);
    fs::write(lib.0.join("journal.txt"), &newer).unwrap();
    assert!(set_starred(&lib.0, &[shot.id], true).is_err());
    assert!(delete_captures(&lib.0, &[shot.id]).is_err());
    assert_eq!(lib.journal(), newer);
    assert!(shot.directory.join(owned::ORIGINAL).exists());
}

// Deletes.

#[test]
fn a_delete_takes_the_record_the_files_and_the_folder_and_nothing_else() {
    let lib = Library::new("delete");
    let (first, stays, second) = (lib.shot(), lib.shot(), lib.shot());
    for name in owned::SCREENSHOT {
        fs::write(second.directory.join(name), b"x").unwrap();
    }
    set_starred(&lib.0, &[second.id], true).unwrap();
    let copy = lib.0.join("copy in the user's folder.png");
    fs::write(&copy, b"copy").unwrap();
    lib.record(Record::Exported {
        id: first.id,
        path: copy.to_string_lossy().into_owned(),
        extra: vec![],
    });
    let (clip, clip_directory) = lib.clip(1, Some(""));
    let offer = recovery::offer_path(&lib.0, clip);
    fs::write(&offer, b"").unwrap();

    let ids = [second.id, clip, first.id, second.id];
    assert_eq!(
        delete_captures(&lib.0, &ids).unwrap(),
        deleted(&[second.id, clip, first.id])
    );
    for directory in [&first.directory, &second.directory, &clip_directory] {
        assert!(!directory.exists(), "{}", directory.display());
    }
    assert!(stays.directory.join(owned::ORIGINAL).exists());
    assert_eq!(fs::read(&copy).unwrap(), b"copy");
    assert!(!offer.exists());
    let state = lib.state();
    assert_eq!(state.captures.len(), 1);
    assert_eq!(state.captures[0].id, stays.id);
    assert!(ids.iter().all(|&id| !lib.marked(id)));
    // Again, as a second window would.
    assert_eq!(
        delete_captures(&lib.0, &[clip]).unwrap(),
        kept(clip, Kept::Gone)
    );
}

#[test]
fn a_capture_whose_folder_is_missing_is_deleted_from_the_journal() {
    let lib = Library::new("missing");
    let shot = lib.shot();
    fs::remove_dir_all(&shot.directory).unwrap();
    assert_eq!(
        delete_captures(&lib.0, &[shot.id]).unwrap(),
        deleted(&[shot.id])
    );
    assert!(lib.state().captures.is_empty() && !lib.marked(shot.id));
}

#[test]
fn what_is_in_use_is_kept_whole_and_does_not_hold_up_the_rest() {
    for kind in [
        "pending",
        "recording",
        "recording-discard",
        "recording-no-export",
        "open-123-0",
    ] {
        let lib = Library::new("in-use");
        let (busy, free) = (lib.shot(), lib.shot());
        let held = lib.working(busy.id, kind);
        let done = delete_captures(&lib.0, &[busy.id, free.id]).unwrap();
        assert_eq!(done.deleted, [free.id], "{kind}");
        assert_eq!(done.kept, [(busy.id, Kept::InUse)], "{kind}");
        assert!(busy.directory.join(owned::ORIGINAL).exists());
        assert!(!lib.marked(busy.id));
        fs::remove_file(held).unwrap();
        assert_eq!(
            delete_captures(&lib.0, &[busy.id]).unwrap(),
            deleted(&[busy.id])
        );
    }
    // Receipts and requests that outlive their work do not hold a capture.
    let lib = Library::new("not-in-use");
    let shot = lib.shot();
    lib.working(shot.id, "compress");
    lib.working(shot.id, "export-stage");
    assert_eq!(
        delete_captures(&lib.0, &[shot.id]).unwrap(),
        deleted(&[shot.id])
    );
}

#[test]
fn a_recording_is_kept_while_it_is_the_only_copy_of_something_owed() {
    let lib = Library::new("recordings");
    let (unfinished, folder) = lib.clip(1, None);
    let (owed, owed_folder) = lib.clip(2, Some(completion::EXPORT_OWED));
    let (legacy, legacy_folder) = lib.clip(3, Some(""));
    fs::write(legacy_folder.join(completion::PENDING), b"").unwrap();
    let done = delete_captures(&lib.0, &[unfinished, owed, legacy]).unwrap();
    assert_eq!(
        done.kept,
        [
            (unfinished, Kept::Unfinished),
            (owed, Kept::CopyOwed),
            (legacy, Kept::CopyOwed)
        ]
    );
    assert!(done.deleted.is_empty());
    for folder in [&folder, &owed_folder, &legacy_folder] {
        assert!(folder.join(CLIP_FILE).exists());
    }
    // Once the copy is made the recording can go, with the note a crash left behind.
    for id in [owed, legacy] {
        lib.record(Record::Exported {
            id,
            path: "copy.mp4".into(),
            extra: vec![],
        });
    }
    assert_eq!(
        delete_captures(&lib.0, &[owed, legacy]).unwrap(),
        deleted(&[owed, legacy])
    );
    assert!(!owed_folder.exists() && !legacy_folder.exists());
}

#[test]
fn two_folders_or_an_unknown_kind_are_kept() {
    let lib = Library::new("odd");
    let shot = lib.shot();
    let twin = lib.0.join("2026/12/05");
    let twin = twin.join(shot.directory.file_name().unwrap());
    fs::create_dir_all(&twin).unwrap();
    fs::write(twin.join(owned::ORIGINAL), b"other").unwrap();
    assert_eq!(
        delete_captures(&lib.0, &[shot.id]).unwrap(),
        kept(shot.id, Kept::TwoFolders)
    );
    let pin = CaptureId::new(1_000_000, 0);
    lib.record(Record::Created {
        id: pin,
        time_ms: 1,
        kind: CaptureKind::Other("pin".into()),
        width: 1,
        height: 1,
        app: String::new(),
        title: String::new(),
        taken: String::new(),
        extra: vec![],
    });
    assert_eq!(
        delete_captures(&lib.0, &[pin]).unwrap(),
        kept(pin, Kept::UnknownKind)
    );
    assert!(lib.state().get(shot.id).is_some() && lib.state().get(pin).is_some());
}

#[test]
fn files_mdcap_did_not_write_stay_and_recovery_looks_again() {
    let lib = Library::new("foreign");
    let shot = lib.shot();
    let (clip, clip_directory) = lib.clip(1, Some(""));
    let notes = [
        shot.directory.join("notes.txt"),
        clip_directory.join("notes.txt"),
    ];
    for note in &notes {
        fs::write(note, b"mine").unwrap();
    }
    let ids = [shot.id, clip];
    let done = delete_captures(&lib.0, &ids).unwrap();
    assert_eq!(done.deleted, ids);
    assert_eq!(BTreeSet::from_iter(done.leftover), BTreeSet::from_iter(ids));
    recover(&lib.0, None).unwrap();
    for note in &notes {
        assert_eq!(fs::read(note).unwrap(), b"mine");
        assert_eq!(fs::read_dir(note.parent().unwrap()).unwrap().count(), 1);
        fs::remove_file(note).unwrap();
    }
    assert!(ids.iter().all(|&id| lib.marked(id)));
    recover(&lib.0, None).unwrap();
    assert!(!shot.directory.exists() && !clip_directory.exists());
    assert!(ids.iter().all(|&id| !lib.marked(id)));
}

#[test]
fn a_delete_stopped_before_its_record_deletes_nothing_and_leaves_no_marker() {
    let lib = Library::new("stopped-before");
    let shot = lib.shot();
    let (clip, clip_directory) = lib.clip(1, Some(""));
    let ids = [shot.id, clip];
    let stopped = delete_with(&lib.0, &ids, |step| match step {
        Step::Marked => Err(io::Error::other("killed")),
        Step::Journaled => unreachable!(),
    });
    assert!(stopped.is_err());
    assert!(ids.iter().all(|&id| lib.marked(id)));
    recover(&lib.0, None).unwrap();
    assert!(ids.iter().all(|&id| !lib.marked(id)));
    assert!(shot.directory.join(owned::ORIGINAL).exists());
    assert!(clip_directory.join(CLIP_FILE).exists());
    assert_eq!(lib.state().captures.len(), 2);
}

#[test]
fn a_delete_stopped_after_its_record_is_finished_by_recovery() {
    let lib = Library::new("stopped-after");
    let shot = lib.shot();
    let (clip, clip_directory) = lib.clip(1, Some(""));
    let ids = [shot.id, clip];
    let stopped = delete_with(&lib.0, &ids, |step| match step {
        Step::Marked => Ok(()),
        Step::Journaled => Err(io::Error::other("killed")),
    });
    assert!(stopped.is_err());
    // The record was on disk before any file went.
    assert!(lib.state().captures.is_empty());
    assert!(shot.directory.join(owned::ORIGINAL).exists());
    assert!(clip_directory.join(CLIP_FILE).exists());
    recover(&lib.0, None).unwrap();
    assert!(!shot.directory.exists() && !clip_directory.exists());
    assert!(ids.iter().all(|&id| !lib.marked(id)));
}

#[test]
fn a_recovery_between_the_marker_and_the_record_does_not_lose_the_marker() {
    let lib = Library::new("recovery-between");
    let shot = lib.shot();
    let seen = RefCell::new(Vec::new());
    delete_with(&lib.0, &[shot.id], |step| {
        if step == Step::Marked {
            recover(&lib.0, None).unwrap();
        }
        seen.borrow_mut().push(lib.marked(shot.id));
        Ok(())
    })
    .unwrap();
    assert_eq!(*seen.borrow(), [false, true]);
    assert!(!shot.directory.exists() && !lib.marked(shot.id));
}

#[test]
fn a_capture_that_changed_hands_before_the_lock_is_kept() {
    let lib = Library::new("changed");
    let (busy, gone) = (lib.shot(), lib.shot());
    let done = delete_with(&lib.0, &[busy.id, gone.id], |step| {
        if step == Step::Marked {
            lib.working(busy.id, "open-1-0");
            lib.record(Record::Deleted {
                id: gone.id,
                extra: vec![],
            });
        }
        Ok(())
    })
    .unwrap();
    assert!(done.deleted.is_empty());
    assert_eq!(done.kept, [(busy.id, Kept::InUse), (gone.id, Kept::Gone)]);
    assert!(!lib.marked(busy.id));
    assert!(busy.directory.join(owned::ORIGINAL).exists());
    assert!(lib.state().get(busy.id).is_some());
}

#[test]
fn a_marker_whose_record_was_damaged_waits_for_the_repair() {
    let lib = Library::new("torn-record");
    let shot = lib.shot();
    mark(&lib.0, shot.id, std::slice::from_ref(&shot.directory)).unwrap();
    let line = journal::encode(&Record::Deleted {
        id: shot.id,
        extra: vec![],
    });
    lib.append(&line[..line.len() - 4]);
    recover(&lib.0, None).unwrap();
    assert!(lib.marked(shot.id));
    assert!(shot.directory.join(owned::ORIGINAL).exists());
}

#[test]
fn a_held_journal_lock_is_an_error_and_deletes_nothing() {
    let lib = Library::new("locked");
    let shot = lib.shot();
    let before = lib.journal();
    let held = lock(&lib.0).unwrap();
    assert!(set_starred(&lib.0, &[shot.id], true).is_err());
    assert!(delete_captures(&lib.0, &[shot.id]).is_err());
    drop(held);
    assert_eq!(lib.journal(), before);
    assert!(shot.directory.join(owned::ORIGINAL).exists());
    recover(&lib.0, None).unwrap();
    assert!(!lib.marked(shot.id));
}
