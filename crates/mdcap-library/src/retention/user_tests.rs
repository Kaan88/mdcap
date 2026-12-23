use super::*;
use crate::retention::user::{Removal, delete_in};
use crate::{retention::delete, retention::delete_all, star};

const QUICK: Duration = Duration::from_millis(250);

fn quick(root: &Path, ids: &[CaptureId]) -> Removal {
    delete_in(root, ids, QUICK, &|_| Ok(()))
}

fn kept(lib: &Library, id: CaptureId, why: &str) {
    let out = quick(&lib.root, &[id]);
    assert!(out.deleted.is_empty());
    let told = &out.kept[0].1;
    assert!(told.to_string().contains(why), "{told:?}");
    // The user is told a sentence, and what a check said goes to the log.
    assert!(
        told.said.ends_with('.') && !told.said.contains(':'),
        "{told:?}"
    );
    assert!(lib.live(id) && lib.exists(id));
    assert!(!lib.pending());
}

#[test]
fn a_capture_the_user_names_goes_though_it_is_new_and_starred() {
    let lib = Library::new("user-delete");
    let ids = lib.recent();
    star(&lib.root, ids[2], true).unwrap();
    delete(&lib.root, ids[2]).unwrap();
    assert!(!lib.live(ids[2]) && !lib.exists(ids[2]));
    assert!(!lib.pending());
    for id in [0, 1, 3, 4].map(|i| ids[i]) {
        assert!(lib.live(id) && lib.exists(id));
    }
    let journal = fs::read_to_string(lib.root.join("journal.txt")).unwrap();
    let last = journal::decode_line(journal.lines().last().unwrap()).unwrap();
    assert_eq!(
        last,
        Record::Deleted {
            id: ids[2],
            extra: vec!["user".into()]
        }
    );
    // Again is no error: it is what the user wanted.
    delete(&lib.root, ids[2]).unwrap();
    assert!(delete(&lib.root, CaptureId::new(5, 5)).is_err());
}

#[test]
fn the_copy_in_the_users_folder_and_an_export_stay() {
    let lib = Library::new("user-copy");
    let id = lib.shot(1, 3, 100);
    let copy = lib.root.with_extension("copy.png");
    fs::write(&copy, b"flat copy").unwrap();
    lib.record(Record::Exported {
        id,
        path: copy.to_string_lossy().into_owned(),
        extra: vec![],
    });
    delete(&lib.root, id).unwrap();
    assert!(!lib.exists(id));
    assert_eq!(fs::read(&copy).unwrap(), b"flat copy");
    fs::remove_file(copy).unwrap();
}

#[test]
fn several_go_in_one_call_and_one_that_must_stay_stops_none_of_the_others() {
    let lib = Library::new("user-several");
    let ids: Vec<_> = (0..4).map(|n| lib.shot(n, 1, 10)).collect();
    let foreign = folder(&lib.root, ids[1]).join("notes.txt");
    fs::write(&foreign, b"mine").unwrap();
    let out = delete_all(&lib.root, &[ids[0], ids[1], ids[0], ids[3]]);
    assert_eq!(out.deleted, [ids[0], ids[3]]);
    assert_eq!(out.kept.len(), 1);
    let told = &out.kept[0].1;
    assert!(told.detail.contains("notes.txt"), "{told:?}");
    assert!(!told.said.contains("notes.txt"), "{told:?}");
    assert_eq!(fs::read(foreign).unwrap(), b"mine");
    assert!(lib.live(ids[1]) && lib.live(ids[2]));
}

#[test]
fn a_capture_that_is_open_or_being_written_is_kept() {
    let lib = Library::new("user-open");
    let id = lib.shot(1, 0, 10);
    let open = crate::in_use::hold(&lib.root, id).unwrap();
    kept(&lib, id, "open");
    drop(open);
    delete(&lib.root, id).unwrap();
}

#[test]
fn an_unfinished_recording_and_one_whose_copy_is_owed_are_kept() {
    let lib = Library::new("user-recording");
    let running = lib.add(1, 0, CaptureKind::Recording, 10);
    kept(&lib, running, "being recorded");
    let owed = lib.add(2, 0, CaptureKind::Recording, 10);
    lib.record(Record::Finished {
        id: owed,
        duration_ms: 1,
        bytes: 10,
        extra: vec![crate::completion::EXPORT_OWED.into()],
    });
    kept(&lib, owed, "copy for your folder");
    lib.record(Record::Exported {
        id: owed,
        path: "elsewhere".into(),
        extra: vec![],
    });
    delete(&lib.root, owed).unwrap();
    assert!(lib.live(running));
}

#[test]
fn a_file_open_elsewhere_keeps_the_capture_whole() {
    let lib = Library::new("user-busy");
    let id = lib.shot(1, 1, 10);
    let path = folder(&lib.root, id).join("original.png");
    let held = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(&path)
        .unwrap();
    kept(&lib, id, "Another program");
    drop(held);
    delete(&lib.root, id).unwrap();
}

#[test]
fn a_capture_whose_folder_is_gone_leaves_the_list() {
    let lib = Library::new("user-missing");
    let id = lib.shot(1, 1, 10);
    let other = lib.shot(2, 1, 10);
    fs::remove_dir_all(folder(&lib.root, id)).unwrap();
    delete(&lib.root, id).unwrap();
    assert!(!lib.live(id) && lib.live(other));
}

#[test]
fn a_screenshot_from_before_the_region_was_journaled_can_go() {
    let lib = Library::new("user-legacy");
    let time_ms = NOW - DAY_MS;
    let id = CaptureId::new(time_ms, 7);
    lib.record(Record::Created {
        id,
        time_ms,
        kind: CaptureKind::Screenshot,
        width: 1,
        height: 1,
        app: String::new(),
        title: String::new(),
        taken: String::new(),
        extra: vec![],
    });
    let path = folder(&lib.root, id);
    fs::create_dir_all(&path).unwrap();
    let meta =
        |id: CaptureId| format!("id={id}\ntime_ms={time_ms}\nkind=screenshot\nregion=0,0,1,1\n");
    // Its own record must still name it.
    fs::write(path.join("meta.txt"), meta(CaptureId::new(time_ms, 8))).unwrap();
    kept(&lib, id, "does not state this capture's id");
    fs::write(path.join("meta.txt"), meta(id)).unwrap();
    delete(&lib.root, id).unwrap();
    assert!(!lib.exists(id));
}

#[test]
fn a_damaged_journal_deletes_nothing_and_says_what_to_do() {
    let lib = Library::new("user-damaged");
    let id = lib.shot(1, 1, 10);
    lib.append(b"starred\tnonsense\n");
    kept(&lib, id, "needs a repair");
    kept(&lib, id, "damaged journal lines");
}

#[test]
fn a_file_that_appears_before_the_commit_is_seen_and_goes_too() {
    let lib = Library::new("user-late");
    let id = lib.add(1, 1, CaptureKind::Recording, 10);
    lib.record(Record::Finished {
        id,
        duration_ms: 1,
        bytes: 10,
        extra: vec![],
    });
    let late = folder(&lib.root, id).join(crate::completion::THUMBNAIL);
    let first = std::cell::Cell::new(true);
    let out = delete_in(&lib.root, &[id], Duration::from_secs(5), &|step| {
        if step == Step::Locked && first.take() {
            fs::write(&late, b"a frame").unwrap();
        }
        Ok(())
    });
    assert_eq!((out.deleted, out.unfinished), (vec![id], None));
    assert!(!lib.exists(id) && !lib.pending());
}

/// Killed at every step: before the commit the capture is whole, after it the next deletion
/// finishes the job.
#[test]
fn a_deletion_killed_at_any_step_leaves_all_or_is_finished_by_the_next() {
    for stop in [
        Step::BeforeIntent,
        Step::Opened,
        Step::Intent,
        Step::Locked,
        Step::Journaled,
        Step::Verified,
        Step::File,
        Step::Directory,
        Step::Flushed,
    ] {
        let lib = Library::new("user-killed");
        let id = lib.shot(1, 1, 10);
        let other = lib.shot(2, 1, 10);
        let out = delete_in(&lib.root, &[id], QUICK, &|step| {
            if step == stop {
                Err(Stop::Uncertain("killed".into()))
            } else {
                Ok(())
            }
        });
        if lib.live(id) {
            assert_eq!(out.kept[0].0, id, "{stop:?}");
            assert_eq!(fs::read_dir(folder(&lib.root, id)).unwrap().count(), 2);
        } else {
            assert_eq!(out.deleted, [id], "{stop:?}");
            assert!(lib.pending(), "{stop:?}");
        }
        delete(&lib.root, other).unwrap();
        assert!(!lib.pending(), "{stop:?}");
        assert_eq!(lib.live(id), lib.exists(id), "{stop:?}");
    }
}
