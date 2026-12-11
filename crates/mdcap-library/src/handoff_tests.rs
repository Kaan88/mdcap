use super::*;
use crate::annotations::{
    self, Document,
    tests::{initial_selection, staged_shot},
};
use mdshared_text::image::Image;
use std::{cell::Cell, time::Instant};

fn nothing() -> io::Result<Vec<PathBuf>> {
    Ok(Vec::new())
}

struct Shot {
    root: PathBuf,
    stored: crate::Stored,
    prepared: VerifiedOutput,
    objects: Document,
}

impl Drop for Shot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn annotated(label: &str) -> Shot {
    let (root, stored, area, base, objects) = staged_shot(label);
    let mark = annotations::stage_initial(&stored, &objects)
        .unwrap()
        .unwrap();
    initial_selection(&root, &stored, area, mark);
    let source = crate::stored_screenshot_source(&root, &stored).unwrap();
    let prepared =
        annotations::output_checked(&root, &source, Some((&base, &objects)), &|| Ok(())).unwrap();
    Shot {
        root,
        stored,
        prepared,
        objects,
    }
}

fn names(directory: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// A file with a handoff name for its own bytes, last staged `age` ago.
fn outgoing(root: &Path, seed: u8, len: usize, age: Duration) -> PathBuf {
    let directory = root.join(DIR);
    fs::create_dir_all(&directory).unwrap();
    let bytes = vec![seed; len];
    let path = directory.join(file_name(CaptureId::new(u64::from(seed), 0), &bytes));
    fs::write(&path, bytes).unwrap();
    set_age(&path, age);
    path
}

fn set_age(path: &Path, age: Duration) {
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(SystemTime::now() - age)
        .unwrap();
}

const HOURS: Duration = Duration::from_secs(2 * 60 * 60);
const MINUTES: Duration = Duration::from_secs(5 * 60);

#[test]
fn an_outgoing_file_is_staged_outside_the_capture_and_named_for_its_bytes() {
    let shot = annotated("handoff-stage");
    let before = names(&shot.stored.directory);
    let staged = stage(&shot.root, &shot.prepared, &nothing).unwrap();
    let png = crate::png(shot.prepared.image()).unwrap();
    assert_eq!(staged.path().parent().unwrap(), shot.root.join(DIR));
    assert_eq!(fs::read(staged.path()).unwrap(), png);
    let name = &staged
        .path()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        named_digest(name),
        Some(Revision::of(&png).short().as_str())
    );
    assert!(name.contains(&shot.stored.id.to_text()));
    // Nothing was added to the capture's own folder, and no second file sits beside the PNG.
    assert_eq!(names(&shot.stored.directory), before);
    assert_eq!(&names(&shot.root.join(DIR)), std::slice::from_ref(name));
    // The same picture again is the same file, also while the first use still holds it.
    let again = stage(&shot.root, &shot.prepared, &nothing).unwrap();
    assert_eq!(again.path(), staged.path());
    drop((staged, again));
    assert_eq!(&names(&shot.root.join(DIR)), std::slice::from_ref(name));
}

#[test]
fn a_stale_base_or_revision_is_refused_at_publication() {
    let shot = annotated("handoff-stale");
    let (root, stored) = (&shot.root, &shot.stored);
    let source = crate::stored_screenshot_source(root, stored).unwrap();
    let (base, _) = crate::load_stored_screenshot(root, stored).unwrap();
    // The compressed original replaces the fast one with equal pixels: still current.
    crate::compress_original(stored, &base).unwrap();
    let path = stage(root, &shot.prepared, &nothing)
        .unwrap()
        .path()
        .to_owned();
    let original = stored.directory.join("original.png");
    let saved = fs::read(&original).unwrap();
    let other = Image::new(base.width, base.height, [12, 34, 56, 255].repeat(64 * 32)).unwrap();
    fs::write(&original, crate::png(&other).unwrap()).unwrap();
    assert!(stage(root, &shot.prepared, &nothing).is_err());
    fs::write(&original, saved).unwrap();
    assert!(stage(root, &shot.prepared, &nothing).is_ok());
    annotations::save(root, &source, &shot.objects, &Document::default()).unwrap();
    let error = stage(root, &shot.prepared, &nothing).err().unwrap();
    assert!(error.to_string().contains("changed"), "{error}");
    // A refusal publishes nothing and leaves no temporary file behind.
    assert_eq!(
        names(&root.join(DIR)),
        [path.file_name().unwrap().to_str().unwrap()]
    );
}

#[test]
fn staging_verifies_and_writes_without_the_journal_lock() {
    let shot = annotated("handoff-lock");
    let held = lock(&shot.root).unwrap();
    // Replaying the journal, decoding the base and comparing pixels need no lock at all.
    let began = Instant::now();
    assert!(shot.prepared.recheck(&shot.root).is_ok());
    assert!(began.elapsed() < Duration::from_secs(1));
    std::thread::scope(|scope| {
        let staging = scope.spawn(|| stage(&shot.root, &shot.prepared, &nothing).map(|_| ()));
        // Everything up to the final check is done while the lock is held elsewhere: the
        // flushed temporary file is already in the handoff directory.
        let deadline = Instant::now() + Duration::from_secs(1);
        while !names(&shot.root.join(DIR))
            .iter()
            .any(|name| name.ends_with(".tmp"))
        {
            assert!(
                Instant::now() < deadline,
                "nothing was staged without the lock"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!staging.is_finished());
        drop(held);
        staging.join().unwrap().unwrap();
    });
    let files = names(&shot.root.join(DIR));
    assert!(files.len() == 1 && files[0].ends_with(".png"), "{files:?}");
}

#[test]
fn the_sweeper_deletes_only_old_unadvertised_unpinned_files_it_can_prove() {
    let shot = annotated("handoff-sweep");
    let root = &shot.root;
    let fresh = outgoing(root, 1, 100, MINUTES);
    let old = outgoing(root, 2, 100, HOURS);
    let on_clipboard = outgoing(root, 3, 100, HOURS);
    let in_a_drag = outgoing(root, 4, 100, HOURS);
    // Right name, other bytes: nothing proves mdcap staged this.
    let replaced = outgoing(root, 5, 100, HOURS);
    fs::write(&replaced, b"something else").unwrap();
    set_age(&replaced, HOURS);
    let foreign = root.join(DIR).join("notes.txt");
    fs::write(&foreign, b"mine").unwrap();
    set_age(&foreign, HOURS);
    let folder = root.join(DIR).join("mdcap-folder");
    fs::create_dir(&folder).unwrap();
    let pin = pin_existing(&in_a_drag, &[4; 100]).unwrap().unwrap();
    pin.set_modified(SystemTime::now() - HOURS).unwrap();

    // With a clipboard that cannot be read nothing is deleted.
    let unreadable = sweep(root, &|| Err(io::Error::other("busy")));
    assert_eq!(unreadable.removed, 0);
    assert!(unreadable.skipped.unwrap().contains("clipboard"));
    assert!(old.is_file());

    let asked = Cell::new(0);
    let advertised = || {
        asked.set(asked.get() + 1);
        // The clipboard names it in another spelling of the same path.
        Ok(vec![PathBuf::from(
            on_clipboard.to_string_lossy().to_uppercase(),
        )])
    };
    let report = sweep(root, &advertised);
    assert_eq!(asked.get(), 1);
    assert_eq!((report.removed, report.skipped.as_deref()), (1, None));
    assert!(!old.exists());
    for kept in [&fresh, &on_clipboard, &in_a_drag, &replaced, &foreign] {
        assert!(kept.is_file(), "{}", kept.display());
    }
    assert!(folder.is_dir());
    let mut foreign_names = report.foreign.clone();
    foreign_names.sort();
    assert_eq!(
        foreign_names,
        [
            replaced.file_name().unwrap().to_str().unwrap().to_owned(),
            "mdcap-folder".to_owned(),
            "notes.txt".to_owned(),
        ]
    );
    assert_eq!(fs::read(&replaced).unwrap(), b"something else");
    // Once the drag has ended and the clipboard has moved on, both go.
    drop(pin);
    assert_eq!(sweep(root, &nothing).removed, 2);
    assert!(!on_clipboard.exists() && !in_a_drag.exists() && fresh.is_file());
    // The capture and its folder were never part of any of this.
    assert!(shot.stored.directory.join("original.png").is_file());
}

#[test]
fn the_size_cap_removes_the_oldest_first_and_never_a_pinned_or_advertised_file() {
    let shot = annotated("handoff-cap");
    let root = &shot.root;
    let limits = Limits {
        cap_bytes: 2500,
        hard_bytes: 4000,
        ..Limits::default()
    };
    let minutes = |n: u64| Duration::from_secs(n * 60);
    let oldest = outgoing(root, 1, 1000, minutes(50));
    let advertised_file = outgoing(root, 2, 1000, minutes(40));
    let pinned = outgoing(root, 3, 1000, minutes(30));
    let newer = outgoing(root, 4, 1000, minutes(20));
    let just_staged = outgoing(root, 5, 1000, Duration::from_secs(5));
    let pin = pin_existing(&pinned, &[3; 1000]).unwrap().unwrap();
    pin.set_modified(SystemTime::now() - minutes(30)).unwrap();
    let advertised = || Ok(vec![advertised_file.clone()]);
    let report = sweep_at(root, SystemTime::now(), &advertised, limits);
    // 5000 bytes against 2500: the two oldest unprotected files that have settled go, and
    // no file younger than an hour goes for any other reason.
    assert_eq!(report.removed, 2, "{report:?}");
    assert!(!oldest.exists() && !newer.exists());
    assert!(advertised_file.is_file() && pinned.is_file() && just_staged.is_file());
    assert_eq!(report.bytes, 3000);
    // Under the cap nothing younger than an hour is touched.
    drop(pin);
    let relaxed = Limits {
        cap_bytes: 3000,
        ..limits
    };
    assert_eq!(
        sweep_at(root, SystemTime::now(), &nothing, relaxed).removed,
        0
    );
    // Staging is refused once even a sweep cannot make room.
    let full = Limits {
        cap_bytes: 2500,
        hard_bytes: 3000,
        settle: Duration::from_secs(60 * 60),
        ..limits
    };
    let error = stage_with(root, &shot.prepared, &nothing, full)
        .err()
        .unwrap();
    assert!(error.to_string().contains("too many"), "{error}");
}

#[test]
fn a_time_in_the_future_and_a_missing_directory_delete_nothing() {
    let shot = annotated("handoff-clock");
    assert_eq!(sweep(&shot.root, &nothing), Sweep::default());
    let file = outgoing(&shot.root, 1, 10, Duration::ZERO);
    fs::OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(SystemTime::now() + HOURS)
        .unwrap();
    assert_eq!(sweep(&shot.root, &nothing).removed, 0);
    assert!(file.is_file());
    // A stager's leftover temporary file is removed by its name and age, like every other.
    let temp = shot.root.join(DIR).join(".mdcap-1-1.tmp");
    fs::write(&temp, b"half").unwrap();
    assert_eq!(sweep(&shot.root, &nothing).removed, 0);
    assert!(temp.is_file());
    set_age(&temp, HOURS);
    sweep(&shot.root, &nothing);
    assert!(!temp.exists());
}
