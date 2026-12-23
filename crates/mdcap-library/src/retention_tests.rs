use super::*;
use mdcap_model::{geom::Rect, names::Fields};
use std::{cell::Cell, process::Command};

const NOW: u64 = 20_000 * DAY_MS;
const UP: u64 = 50 * 60 * 1000;
const PLENTY: Space = Space(u64::MAX);
const AGE: Limits = Limits::new(90, 0, 1, DAY_MS);

struct Space(u64);

impl FreeSpace for Space {
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        Ok(self.0)
    }
}

/// A library whose captures look exactly like the writers' and whose clock is trusted.
struct Library {
    root: PathBuf,
}

impl Library {
    fn new(label: &str) -> Self {
        let root = loop {
            let candidate = std::env::temp_dir().join(format!(
                "mdcap-{label}-{}-{}",
                std::process::id(),
                crate::NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            ));
            match fs::create_dir(&candidate) {
                Ok(()) => break candidate,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("cannot create test library: {error}"),
            }
        };
        let lib = Self { root };
        fs::write(lib.root.join("journal.txt"), journal::header()).unwrap();
        lib.trust_clock();
        lib
    }

    fn trust_clock(&self) {
        let clock = Clock {
            wall: NOW,
            uptime: UP,
            verified: true,
            trusted: NOW,
            hold: CLOCK_HOLD_MS,
            acknowledged: 0,
        };
        write_state(&self.root, CLOCK_FILE, &clock.encode()).unwrap();
    }

    fn record(&self, record: Record) {
        self.append(journal::encode(&record).as_bytes());
    }

    fn append(&self, bytes: &[u8]) {
        OpenOptions::new()
            .append(true)
            .open(self.root.join("journal.txt"))
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }

    fn add(&self, seq: u64, age_days: u64, kind: CaptureKind, bytes: usize) -> CaptureId {
        let time_ms = NOW - age_days * DAY_MS;
        let id = CaptureId::new(time_ms, seq);
        let screenshot = kind == CaptureKind::Screenshot;
        self.record(Record::Created {
            id,
            time_ms,
            kind: kind.clone(),
            width: 1,
            height: 1,
            app: String::new(),
            title: String::new(),
            taken: String::new(),
            extra: if screenshot {
                vec!["region=0,0,1,1".into()]
            } else {
                vec![]
            },
        });
        let path = folder(&self.root, id);
        fs::create_dir_all(&path).unwrap();
        fs::write(
            path.join("meta.txt"),
            format!(
                "id={id}\ntime_ms={time_ms}\nkind={}\nregion=0,0,1,1\n",
                kind.to_text()
            ),
        )
        .unwrap();
        let primary = if screenshot {
            "original.png"
        } else {
            crate::CLIP_FILE
        };
        fs::write(path.join(primary), vec![7; bytes]).unwrap();
        id
    }

    fn shot(&self, seq: u64, age_days: u64, bytes: usize) -> CaptureId {
        self.add(seq, age_days, CaptureKind::Screenshot, bytes)
    }

    /// The five newest captures, which no pass touches.
    fn recent(&self) -> Vec<CaptureId> {
        (0..KEEP_NEWEST as u64)
            .map(|n| self.shot(900 + n, 0, 1))
            .collect()
    }

    fn exists(&self, id: CaptureId) -> bool {
        folder(&self.root, id).exists()
    }

    fn live(&self, id: CaptureId) -> bool {
        let bytes = fs::read(self.root.join("journal.txt")).unwrap();
        journal::replay(&String::from_utf8_lossy(&bytes))
            .get(id)
            .is_some()
    }

    fn pending(&self) -> bool {
        self.root.join(INTENT_FILE).exists()
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn folder(root: &Path, id: CaptureId) -> PathBuf {
    root.join("2026")
        .join("12")
        .join("04")
        .join(format!("140213-{id}"))
}

fn env<'a>(space: &'a dyn FreeSpace, foreground: &'a dyn Fn() -> bool) -> Env<'a> {
    Env {
        now_ms: NOW,
        uptime_ms: UP,
        space,
        foreground,
        decided: &|| true,
    }
}

fn sweep(root: &Path, limits: Limits, space: &dyn FreeSpace) -> Report {
    clean_in(root, limits, &env(space, &|| false))
}

fn sweep_steps(root: &Path, limits: Limits, step: &dyn Fn(Step) -> Result<(), Stop>) -> Report {
    run(
        root,
        limits,
        &Control {
            env: &env(&PLENTY, &|| false),
            deadline: Instant::now() + PASS_BUDGET,
            max: MAX_DELETIONS,
            step,
            preview: false,
        },
    )
}

fn refused(report: &Report, why: &str) {
    assert!(report.deleted.is_empty(), "{report:?}");
    assert!(report.uncertain(), "{report:?}");
    assert!(
        report.stopped.as_deref().is_some_and(|s| s.contains(why)),
        "expected {why:?} in {report:?}"
    );
}

fn waiting(report: &Report, why: &str) {
    assert!(report.deleted.is_empty(), "{report:?}");
    assert_eq!(report.outcome, Outcome::Waiting, "{report:?}");
    assert!(
        report.stopped.as_deref().is_some_and(|s| s.contains(why)),
        "expected {why:?} in {report:?}"
    );
}

fn junction(link: &Path, target: &Path) {
    let result = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command",
            "New-Item -ItemType Junction -Path $env:MDCAP_TEST_LINK -Target $env:MDCAP_TEST_DEST -ErrorAction Stop | Out-Null"])
        .env("MDCAP_TEST_LINK", link)
        .env("MDCAP_TEST_DEST", target)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}

// ---- The rule and its protections ------------------------------------------------------

#[test]
fn every_limit_applies_and_every_protection_holds() {
    let lib = Library::new("retention-policy");
    let expired = lib.shot(1, 95, 8192);
    let starred = lib.shot(2, 100, 8192);
    lib.record(Record::Starred {
        id: starred,
        starred: true,
        extra: vec![],
    });
    let unfinished = lib.add(3, 100, CaptureKind::Recording, 8192);
    let owed = lib.add(4, 100, CaptureKind::Recording, 8192);
    lib.record(Record::Finished {
        id: owed,
        duration_ms: 1,
        bytes: 8192,
        extra: vec![crate::completion::EXPORT_OWED.into()],
    });
    let finished = lib.add(5, 100, CaptureKind::Recording, 8192);
    lib.record(Record::Finished {
        id: finished,
        duration_ms: 1,
        bytes: 8192,
        extra: vec![],
    });
    // A recording of an earlier build owes its copy by the marker beside the clip.
    let marker_owed = lib.add(9, 100, CaptureKind::Recording, 8192);
    lib.record(Record::Finished {
        id: marker_owed,
        duration_ms: 1,
        bytes: 8192,
        extra: vec![],
    });
    fs::write(
        folder(&lib.root, marker_owed).join(crate::completion::PENDING),
        b"",
    )
    .unwrap();
    let offered = lib.shot(6, 100, 8192);
    let writing = lib.shot(7, 100, 8192);
    fs::create_dir(lib.root.join("tmp")).unwrap();
    fs::write(
        lib.root
            .join("tmp")
            .join(format!("{offered}.recording-recovery-offer")),
        b"",
    )
    .unwrap();
    fs::write(lib.root.join("tmp").join(format!("{writing}.PENDING")), b"").unwrap();
    let young = lib.shot(8, 30, 8192);
    let recent = lib.recent();

    let report = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!(report.deleted, [finished, expired], "{report:?}");
    assert_eq!(report.stopped, None);
    for kept in [
        starred,
        unfinished,
        owed,
        marker_owed,
        offered,
        writing,
        young,
    ] {
        assert!(lib.exists(kept) && lib.live(kept), "{kept}");
    }
    assert!(recent.iter().all(|id| lib.exists(*id)));
    assert!(!lib.exists(expired) && !lib.live(expired));
    assert!(!lib.pending());
    // A second pass has nothing left to do and is not confused by the first.
    let again = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!((again.deleted.len(), again.stopped), (0, None));
}

/// High finding 1 of PR #29: "Clean now" withdraws the main window's announcement, so a
/// capture open in the editor is kept by the editor's own file in `tmp`, and only for as
/// long as it is open.
#[test]
fn a_capture_open_in_the_editor_is_kept_until_it_is_closed() {
    let lib = Library::new("retention-open-in-editor");
    let open = lib.shot(1, 100, 8192);
    let recent = lib.recent();
    let held = crate::in_use::hold(&lib.root, open).unwrap();
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert!(report.deleted.is_empty(), "{report:?}");
    assert!(lib.exists(open) && lib.live(open));
    drop(held);
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!(report.deleted, [open], "{report:?}");
    assert!(recent.iter().all(|id| lib.exists(*id)));
}

#[test]
fn the_five_newest_are_kept_even_when_every_capture_is_over_the_age() {
    let lib = Library::new("retention-newest");
    let ids: Vec<_> = (1..=7).map(|seq| lib.shot(seq, 200 - seq, 1)).collect();
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!(report.deleted, ids[..2]);
    assert!(ids[2..].iter().all(|id| lib.exists(*id)));
}

#[test]
fn size_cleanup_goes_oldest_first_and_counts_allocated_bytes() {
    let lib = Library::new("retention-size");
    let oldest = lib.shot(1, 60, 64 * 1024);
    let older = lib.shot(2, 50, 64 * 1024);
    let newer = lib.shot(3, 40, 64 * 1024);
    lib.recent();
    let limit = Limits::new(0, 150 * 1024, 0, DAY_MS);
    let report = sweep(&lib.root, limit, &PLENTY);
    assert_eq!(report.deleted, [oldest], "{report:?}");
    assert!(lib.exists(older) && lib.exists(newer));
}

#[test]
fn a_sparse_file_counts_what_it_occupies_not_its_length() {
    let lib = Library::new("retention-sparse");
    let id = lib.shot(1, 60, 1);
    let path = folder(&lib.root, id).join("original.png");
    let marked = Command::new("fsutil")
        .args(["sparse", "setflag"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(marked.status.success(), "{marked:?}");
    let file = OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(512 * 1024 * 1024).unwrap();
    drop(file);
    lib.recent();
    let report = sweep(
        &lib.root,
        Limits::new(0, 16 * 1024 * 1024, 0, DAY_MS),
        &PLENTY,
    );
    assert_eq!(
        (report.deleted.len(), &report.stopped),
        (0, &None),
        "{report:?}"
    );
    assert!(lib.exists(id));
}

// ---- The one-day lifetime needs an explicit, durable user cancel -----------------------

fn real_shot(root: &Path, time_ms: u64, second: u32) -> crate::Stored {
    let bounds = Rect::new(0, 0, 2, 2);
    crate::store_fast(
        root,
        &crate::Shot {
            time_ms,
            fields: Fields {
                year: 2026,
                month: 12,
                day: 4,
                second,
                ..Fields::default()
            },
            bounds,
            pointer: None,
            displays: "",
            coverage: &[bounds],
            cursor: None,
        },
        &[0xff00_0000; 4],
    )
    .unwrap()
}

fn annotation_document() -> crate::annotations::Document {
    use crate::annotations::{Document, Geometry, Object};
    Document {
        crop: None,
        objects: vec![Object {
            colour: [255, 32, 16],
            shape: Geometry::Line {
                from: [0.5, 0.5],
                to: [1.5, 1.5],
                width: 1.0,
            },
        }],
    }
}

fn confirm_annotated_shot(root: &Path, shot: &crate::Stored, mark: String) {
    crate::finish(
        root,
        shot,
        Some(Rect::new(0, 0, 2, 2)),
        "confirmed-key",
        None,
        "gdi",
        &[
            "selection_rounding=none".into(),
            "picture_file=original.png".into(),
            mark,
        ],
    )
    .unwrap();
}

#[test]
fn annotation_revisions_wait_for_a_commit_and_for_the_editor_to_close() {
    use crate::annotations;
    let lib = Library::new("retention-annotation-hold");
    let shot = real_shot(&lib.root, NOW - 100 * DAY_MS, 1);
    lib.recent();
    let objects = annotation_document();
    let mark = annotations::stage_initial(&shot, &objects)
        .unwrap()
        .unwrap();
    let initial = shot.directory.join(annotations::INITIAL);
    let before_commit = sweep(&lib.root, AGE, &PLENTY);
    assert!(
        before_commit.deleted.is_empty() && initial.is_file(),
        "{before_commit:?}"
    );
    assert_eq!(before_commit.unmanaged, 0);
    // A capture held for its annotations is named with the file that holds it.
    assert!(
        before_commit.kept[0].contains(annotations::INITIAL),
        "{before_commit:?}"
    );

    confirm_annotated_shot(&lib.root, &shot, mark);
    let source = crate::stored_screenshot_source(&lib.root, &shot).unwrap();
    let mut edited = objects.clone();
    edited.objects[0].colour = [1, 2, 3];
    annotations::save(&lib.root, &source, &objects, &edited).unwrap();
    let committed = shot.directory.join("objects.txt");
    let pending = shot.directory.join(annotations::PENDING);
    // The annotated journal entry landed and promotion of its pending file did not.
    fs::rename(&committed, &pending).unwrap();
    let before_promotion = sweep(&lib.root, AGE, &PLENTY);
    assert!(
        before_promotion.deleted.is_empty() && pending.is_file(),
        "{before_promotion:?}"
    );
    assert_eq!(before_promotion.unmanaged, 0);
    assert!(
        before_promotion.kept[0].contains(annotations::PENDING),
        "{before_promotion:?}"
    );
    // Recovery promotes the committed revision; no further edit is needed for that.
    assert!(annotations::settle(&lib.root, shot.id, &shot.directory).unwrap());
    assert!(committed.is_file() && !pending.exists());

    let scope = lib.root.as_os_str();
    let editor = crate::presence::announce_in(scope);
    assert!(editor.announced());
    let editor_open = clean_in(
        &lib.root,
        AGE,
        &env(&PLENTY, &|| crate::presence::active_in(scope)),
    );
    assert_eq!(editor_open.outcome, Outcome::Foreground);
    assert!(lib.live(shot.id) && committed.is_file());
    drop(editor);

    // A save that never committed stays where it is and keeps its capture.
    fs::write(&pending, b"an edit that never reached the journal").unwrap();
    let uncommitted = sweep(&lib.root, AGE, &PLENTY);
    assert!(
        uncommitted.deleted.is_empty() && uncommitted.unmanaged == 0,
        "{uncommitted:?}"
    );
    assert!(!annotations::settle(&lib.root, shot.id, &shot.directory).unwrap());
    assert!(pending.is_file());
    fs::remove_file(&pending).unwrap();

    lib.record(Record::AnnotationUncertain { id: shot.id });
    let unresolved = sweep(&lib.root, AGE, &PLENTY);
    assert!(
        unresolved.deleted.is_empty() && lib.live(shot.id),
        "{unresolved:?}"
    );
    assert_eq!(unresolved.unmanaged, 0);
}

fn confirm_shot(root: &Path, shot: &crate::Stored) {
    crate::finish(
        root,
        shot,
        Some(Rect::new(0, 0, 2, 2)),
        "confirmed-key",
        None,
        "gdi",
        &[
            "selection_rounding=none".into(),
            "picture_file=original.png".into(),
        ],
    )
    .unwrap();
}

#[test]
fn every_capture_held_by_an_interrupted_drawing_save_is_listed_in_the_status() {
    use crate::annotations;
    let lib = Library::new("retention-held-status");
    let objects = annotation_document();
    // More held captures than the report's few kept reasons: the status lists each one.
    let mut held = Vec::new();
    for second in 1..=10 {
        let shot = real_shot(&lib.root, NOW - 100 * DAY_MS, second);
        confirm_shot(&lib.root, &shot);
        // An edit that never reached the journal, written by the editor's staging step.
        fs::write(
            shot.directory.join(annotations::PENDING),
            b"an edit that never reached the journal",
        )
        .unwrap();
        held.push((shot.id, annotations::PENDING));
    }
    // The overlay staged its objects and the selection record that commits them never came.
    let interrupted = real_shot(&lib.root, NOW - 100 * DAY_MS, 11);
    annotations::stage_initial(&interrupted, &objects)
        .unwrap()
        .unwrap();
    held.push((interrupted.id, annotations::INITIAL));
    let ordinary = real_shot(&lib.root, NOW - 100 * DAY_MS, 12);
    confirm_shot(&lib.root, &ordinary);
    lib.recent();
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!(report.deleted, [ordinary.id], "{report:?}");
    let want: Vec<_> = held
        .iter()
        .map(|&(id, file)| Held {
            id,
            file: file.into(),
            reason: INTERRUPTED_SAVE.into(),
        })
        .collect();
    let mut listed = report.held.clone();
    listed.sort_by_key(|held| held.id);
    assert_eq!(listed, want);
    let status = read_status(&lib.root).unwrap().unwrap();
    assert_eq!(status.held, 11);
    let mut listed = status.held_captures.clone();
    listed.sort_by_key(|held| held.id);
    assert_eq!(listed, want);
    for (id, _) in &held {
        assert!(lib.live(*id));
    }
    // The file says so in words a person reads.
    let text = fs::read_to_string(lib.root.join(STATUS_FILE)).unwrap();
    assert!(
        text.contains(&format!(
            "held_capture={} {} interrupted drawing save\n",
            interrupted.id,
            annotations::INITIAL
        )),
        "{text}"
    );
    // A status the previous version wrote is still read, with nothing held.
    let old = sealed(&format!(
        "mdcap-retention-status 1\ntime={NOW}\noutcome=ok\nreason=\ndeleted=1\nkept=0\n\
         unmanaged=0\nunmanaged_bytes=0\norphans=0\nstill_over=0\nlow_disk=0\n"
    ));
    fs::write(lib.root.join(STATUS_FILE), old).unwrap();
    let status = read_status(&lib.root).unwrap().unwrap();
    assert_eq!((status.deleted, status.held), (1, 0));
    assert!(status.held_captures.is_empty());
}

#[test]
fn retention_deletes_only_annotation_files_a_committed_record_explains() {
    use crate::annotations;
    let lib = Library::new("retention-annotation-ownership");
    let shot = real_shot(&lib.root, NOW - 100 * DAY_MS, 1);
    // A second capture whose only annotations are the overlay's.
    let initial_only = real_shot(&lib.root, NOW - 99 * DAY_MS, 2);
    lib.recent();
    let objects = annotation_document();
    for stored in [&shot, &initial_only] {
        let mark = annotations::stage_initial(stored, &objects)
            .unwrap()
            .unwrap();
        confirm_annotated_shot(&lib.root, stored, mark);
    }
    let source = crate::stored_screenshot_source(&lib.root, &shot).unwrap();
    let mut edited = objects.clone();
    edited.objects[0].colour = [1, 2, 3];
    annotations::save(&lib.root, &source, &objects, &edited).unwrap();
    let source = crate::stored_screenshot_source(&lib.root, &shot).unwrap();
    let verified = annotations::output_checked(&lib.root, &source, None, &|| Ok(())).unwrap();
    // An outgoing file is staged in the library's handoff area, not in the capture.
    let outgoing = crate::handoff::stage(&lib.root, &verified, &|| Ok(Vec::new()))
        .unwrap()
        .path()
        .to_owned();
    assert!(!outgoing.starts_with(&shot.directory));

    // A promoted file no record commits: well formed, with mdcap's name, and foreign.
    let promoted = shot.directory.join("objects.txt");
    let committed = fs::read(&promoted).unwrap();
    let initial = fs::read(shot.directory.join(annotations::INITIAL)).unwrap();
    fs::write(&promoted, &initial).unwrap();
    fs::write(initial_only.directory.join("objects.txt"), &committed).unwrap();
    let foreign = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!(foreign.unmanaged, 2, "{foreign:?}");
    assert!(foreign.deleted.is_empty());
    assert!(
        foreign
            .kept
            .iter()
            .all(|reason| reason.contains("objects.txt")),
        "{foreign:?}"
    );
    assert_eq!(fs::read(&promoted).unwrap(), initial);
    assert!(lib.live(shot.id) && lib.live(initial_only.id));
    // A damaged initial file is no more explained than a foreign promoted one.
    fs::write(&promoted, &committed).unwrap();
    fs::remove_file(initial_only.directory.join("objects.txt")).unwrap();
    fs::write(initial_only.directory.join(annotations::INITIAL), b"other").unwrap();
    let damaged = sweep_only(&lib, initial_only.id);
    assert!(damaged.contains(annotations::INITIAL), "{damaged}");
    fs::write(initial_only.directory.join(annotations::INITIAL), &initial).unwrap();

    // With every file explained, both captures are cleaned. The crash and its replay
    // delete exactly the annotation files that were verified.
    crash_at(&lib, Step::Journaled);
    assert!(!lib.live(shot.id) && lib.pending());
    let recovered = sweep(&lib.root, AGE, &PLENTY);
    assert!(!shot.directory.exists() && !lib.pending(), "{recovered:?}");
    assert!(!initial_only.directory.exists(), "{recovered:?}");
    // Cleaning a capture never reaches its outgoing file.
    assert!(outgoing.is_file());
    assert_eq!(recovered.unmanaged, 0);
}

/// The reason one capture was kept by a pass that deletes nothing else of interest.
fn sweep_only(lib: &Library, id: CaptureId) -> String {
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert!(lib.live(id), "{report:?}");
    report
        .kept
        .iter()
        .find(|reason| reason.starts_with(&id.to_string()))
        .cloned()
        .unwrap_or_else(|| panic!("{report:?}"))
}

#[test]
fn only_a_capture_the_writers_recorded_as_cancelled_by_the_user_gets_the_short_life() {
    let lib = Library::new("retention-cancel");
    let two_days = NOW - 2 * DAY_MS;
    // Through the real writers: the store, then the final record of each way a pick ends.
    let cancelled = real_shot(&lib.root, two_days, 1);
    crate::finish(
        &lib.root,
        &cancelled,
        None,
        "cancelled",
        None,
        "",
        &[USER_CANCEL.into()],
    )
    .unwrap();
    // The overlay or its input channel was lost: the same final record without the mark.
    let lost = real_shot(&lib.root, two_days + 1, 2);
    crate::finish(&lib.root, &lost, None, "cancelled", None, "", &[]).unwrap();
    // A crash before any final record: only the store's own `used false`.
    let crashed = real_shot(&lib.root, two_days + 2, 3);
    // Cancelled by the user, then used after all (copied later from the main window).
    let reused = real_shot(&lib.root, two_days + 3, 4);
    crate::finish(
        &lib.root,
        &reused,
        None,
        "cancelled",
        None,
        "",
        &[USER_CANCEL.into()],
    )
    .unwrap();
    lib.record(Record::Exported {
        id: reused.id,
        path: "C:\\out.png".into(),
        extra: vec![],
    });
    // The mark in the journal alone, with a `meta.txt` that does not carry it.
    let half = real_shot(&lib.root, two_days + 4, 5);
    lib.record(Record::Used {
        id: half.id,
        used: false,
        extra: vec![USER_CANCEL.into()],
    });
    for n in 0..KEEP_NEWEST as u32 {
        real_shot(&lib.root, NOW - 1000 + u64::from(n), 10 + n);
    }

    let report = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!(report.deleted, [cancelled.id], "{report:?}");
    assert_eq!(
        (report.skipped, report.stopped.clone()),
        (0, None),
        "{report:?}"
    );
    for kept in [&lost, &crashed, &reused, &half] {
        assert!(kept.directory.exists());
    }
    assert!(!cancelled.directory.exists());
}

// ---- The writers and the cleaner agree on a capture's files --------------------------------

/// A screenshot given every file the library's writers give a finished one.
fn fully_written_shot(root: &Path, time_ms: u64, second: u32) -> crate::Stored {
    let bounds = Rect::new(0, 0, 2, 2);
    let pointer = crate::Image::new(1, 1, vec![0xff; 4]).unwrap();
    let stored = crate::store_fast(
        root,
        &crate::Shot {
            time_ms,
            fields: Fields {
                year: 2026,
                month: 12,
                day: 4,
                second,
                ..Fields::default()
            },
            bounds,
            pointer: Some((1, 1)),
            displays: "",
            coverage: &[bounds],
            cursor: Some(&pointer),
        },
        &[0xff00_0000; 4],
    )
    .unwrap();
    let png = fs::read(stored.directory.join(crate::owned::ORIGINAL)).unwrap();
    // The selection confirmed (exact.png and the final record), the delivered file kept
    // for "Copy as file" and the quiet thumbnail, and the HDR original.
    crate::commit_confirmed_picture(
        root,
        &stored,
        bounds,
        &png,
        "exact",
        &[],
        crate::ConfirmedPicture::Key,
    )
    .unwrap();
    crate::publish_delivery(&stored, &png).unwrap();
    crate::publish_hdr(&stored, b"jxr").unwrap();
    stored
}

/// Astra H7: a screenshot as today's writers leave it must be one cleanup can delete.
/// Every name in the folder comes from `owned::SCREENSHOT`, which is also all the cleaner
/// accepts; a writer that names a file itself fails here, not in a user's library.
#[test]
fn a_capture_written_by_every_writer_is_cleaned() {
    let lib = Library::new("retention-writers");
    let old = fully_written_shot(&lib.root, NOW - 100 * DAY_MS, 1);
    let mut names: Vec<String> = fs::read_dir(&old.directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    for wanted in [
        crate::owned::ORIGINAL,
        crate::owned::META,
        crate::owned::EXACT,
        crate::owned::DELIVERY,
        crate::owned::ORIGINAL_HDR,
        crate::owned::POINTER,
    ] {
        assert!(
            names.iter().any(|name| name == wanted),
            "{wanted}: {names:?}"
        );
    }
    for name in &names {
        assert!(
            crate::owned::SCREENSHOT.contains(&name.as_str()),
            "a writer made {name}, which the list does not hold"
        );
    }
    for n in 0..KEEP_NEWEST as u32 {
        fully_written_shot(&lib.root, NOW - 1000 + u64::from(n), 10 + n);
    }
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!(report.deleted, [old.id], "{report:?}");
    assert_eq!(
        (report.skipped, report.unmanaged, report.stopped.clone()),
        (0, 0, None),
        "{report:?}"
    );
    assert!(!old.directory.exists());
}

/// Medium finding 6 of PR #29: a recording as today's writers leave it is one cleanup can
/// delete. The clip goes through the real file worker and finish (rewrite receipt
/// included), the thumbnail through its publisher and its failure count, the trim's files
/// by the names its writer takes from `owned`, and a crash's leftovers of both durable
/// writers are there too.
#[test]
fn a_recording_written_by_every_writer_is_cleaned() {
    use mdcap_mux::{
        fragment::{Codec, Cutting, FragmentWriter, VideoFormat, VideoSample},
        sink::FragmentBatch,
    };
    const HEADER: &[u8] = include_bytes!("../../mdcap-mux/tests/fixtures/h264-720.header");
    const IDR: &[u8] = include_bytes!("../../mdcap-mux/tests/fixtures/h264-720-idr.annexb");
    const SECOND: i64 = 10_000_000;

    let lib = Library::new("retention-recording-writers");
    let started = crate::start_recording(
        &lib.root,
        &crate::RecordingStart {
            time_ms: NOW - 100 * DAY_MS,
            fields: Fields {
                year: 2026,
                month: 12,
                day: 7,
                ..Fields::default()
            },
            region: Rect::new(0, 0, 1280, 720),
            source: "wgc",
            extra_meta: "codec=h264\n",
        },
    )
    .unwrap();
    let (id, directory) = (started.id, started.directory.clone());
    let limits = crate::QueueLimits {
        max_bytes: usize::MAX,
        max_age: Duration::from_secs(3600),
    };
    let (mut worker, _events) =
        crate::RecFileWorker::start(&started, limits, std::sync::Arc::new(PLENTY)).unwrap();
    let key = [HEADER, IDR].concat();
    let format = VideoFormat {
        codec: Codec::H264,
        colour: Default::default(),
    };
    let mut writer = FragmentWriter::new_at(format, None, Cutting::Caller, 0).unwrap();
    for i in 0..4 {
        let sample = VideoSample {
            data: &key,
            time: i * SECOND,
            decode_time: None,
            key: true,
            cut_here: i > 0,
        };
        let bytes = writer.push_video(sample).unwrap();
        worker
            .submit(FragmentBatch::take(&mut writer, bytes), i * SECOND)
            .unwrap();
    }
    let bytes = writer.finish(Some(4 * SECOND));
    worker
        .submit(FragmentBatch::take(&mut writer, bytes), 4 * SECOND)
        .unwrap();
    let close = worker.close(Duration::from_secs(10));
    assert!(close.finished);
    crate::finish_recording(&lib.root, started, &close, &PLENTY)
        .unwrap()
        .unwrap();

    crate::thumbnail::publish(&lib.root, &directory, id, b"\x89PNG fixture").unwrap();
    crate::note_thumbnail_failure(&lib.root, &directory, id).unwrap();
    for name in [
        crate::owned::CUTS,
        crate::owned::CUTS_LOCK,
        crate::owned::CUTS_CORRUPT,
        // What a kill in the middle of each durable write leaves.
        "cuts.txt.4242.0.tmp",
        ".mdcap-4242-7.tmp",
    ] {
        fs::write(directory.join(name), b"x").unwrap();
    }
    let mut names: Vec<String> = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    for wanted in [
        crate::CLIP_FILE,
        crate::owned::META,
        crate::THUMBNAIL,
        crate::THUMBNAIL_FAILURES,
    ] {
        assert!(
            names.iter().any(|name| name == wanted),
            "{wanted}: {names:?}"
        );
    }
    let recent = lib.recent();
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!(report.deleted, [id], "{names:?} {report:?}");
    assert_eq!(
        (report.skipped, report.unmanaged, report.stopped.clone()),
        (0, 0, None),
        "{report:?}"
    );
    assert!(!directory.exists());
    assert!(recent.iter().all(|id| lib.exists(*id)));
}

/// The same under a size limit: an older fully written capture is the first to go, and so
/// does not stand in the way of the ones after it.
#[test]
fn fully_written_captures_do_not_block_the_size_limit() {
    let lib = Library::new("retention-writers-size");
    let day = DAY_MS;
    let first = fully_written_shot(&lib.root, NOW - 10 * day, 1);
    let second = fully_written_shot(&lib.root, NOW - 9 * day, 2);
    for n in 0..KEEP_NEWEST as u32 {
        fully_written_shot(&lib.root, NOW - 1000 + u64::from(n), 10 + n);
    }
    // A limit of one byte: everything cleanup may delete goes, oldest first.
    let report = sweep(&lib.root, Limits::new(0, 1, 1, DAY_MS), &PLENTY);
    assert_eq!(report.deleted, [first.id, second.id], "{report:?}");
    assert_eq!((report.skipped, report.unmanaged), (0, 0), "{report:?}");
}

/// A screenshot of an earlier build of this branch holds a `folder-copy.txt`. It stays
/// cleanable; a name no writer ever used still keeps a capture.
#[test]
fn the_retired_folder_copy_note_is_still_owned() {
    let lib = Library::new("retention-legacy-note");
    let old = fully_written_shot(&lib.root, NOW - 100 * DAY_MS, 1);
    fs::write(
        old.directory.join(crate::owned::LEGACY_FOLDER_COPY),
        "folder-copy=off\n",
    )
    .unwrap();
    let foreign = fully_written_shot(&lib.root, NOW - 99 * DAY_MS, 2);
    fs::write(foreign.directory.join("annotations.bin"), b"?").unwrap();
    for n in 0..KEEP_NEWEST as u32 {
        fully_written_shot(&lib.root, NOW - 1000 + u64::from(n), 10 + n);
    }
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!(report.deleted, [old.id], "{report:?}");
    assert_eq!(report.skipped, 1, "{report:?}");
    assert!(foreign.directory.exists());
}

// ---- Ownership -------------------------------------------------------------------------

/// One old capture, changed by `spoil`, beside one that stays deletable: the spoiled one is
/// kept and reported, the other still goes.
fn kept_because(label: &str, why: &str, spoil: impl FnOnce(&Library, CaptureId, &Path)) {
    let lib = Library::new(label);
    let spoiled = lib.shot(1, 100, 1);
    let clean = lib.shot(2, 100, 1);
    lib.recent();
    spoil(&lib, spoiled, &folder(&lib.root, spoiled));
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!(report.deleted, [clean], "{label}: {report:?}");
    assert_eq!(report.skipped, 1, "{label}: {report:?}");
    assert!(report.kept[0].contains(why), "{label}: {report:?}");
    assert!(lib.live(spoiled), "{label}");
    assert!(lib.exists(spoiled) || label.ends_with("-moved"), "{label}");
}

#[test]
fn a_folder_that_is_not_provably_the_captures_is_kept() {
    kept_because("retention-own-user-file", "did not write", |_, _, dir| {
        fs::write(dir.join("notes.txt"), b"mine").unwrap();
    });
    kept_because("retention-own-case", "did not write", |_, _, dir| {
        fs::rename(dir.join("original.png"), dir.join("Original.PNG")).unwrap();
    });
    kept_because("retention-own-temp", "did not write", |_, _, dir| {
        fs::write(dir.join("clip.mp4"), b"a recording's name in a screenshot").unwrap();
    });
    kept_because("retention-own-subdir", "not a plain file", |_, _, dir| {
        fs::create_dir(dir.join("thumb.png")).unwrap();
    });
    kept_because("retention-own-readonly", "read-only", |_, _, dir| {
        let path = dir.join("original.png");
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
    });
    kept_because("retention-own-hardlink", "single name", |lib, _, dir| {
        fs::hard_link(dir.join("original.png"), lib.root.join("second-name.png")).unwrap();
    });
    kept_because("retention-own-no-meta", "no meta.txt", |_, _, dir| {
        fs::remove_file(dir.join("meta.txt")).unwrap();
    });
    kept_because("retention-own-other-id", "capture's id", |_, _, dir| {
        let other = CaptureId::new(1, 1);
        fs::write(
            dir.join("meta.txt"),
            format!("id={other}\ntime_ms=1\nkind=screenshot\nregion=0,0,1,1\n"),
        )
        .unwrap();
    });
    kept_because("retention-own-twice", "twice", |_, id, dir| {
        let mut meta = fs::read_to_string(dir.join("meta.txt")).unwrap();
        meta.push_str(&format!("id={id}\n"));
        fs::write(dir.join("meta.txt"), meta).unwrap();
    });
    kept_because(
        "retention-own-region",
        "disagree about the region",
        |_, _, dir| {
            let meta = fs::read_to_string(dir.join("meta.txt")).unwrap();
            fs::write(dir.join("meta.txt"), meta.replace("0,0,1,1", "5,0,1,1")).unwrap();
        },
    );
    kept_because("retention-own-kind", "capture kind", |_, _, dir| {
        let meta = fs::read_to_string(dir.join("meta.txt")).unwrap();
        fs::write(
            dir.join("meta.txt"),
            meta.replace("screenshot", "recording"),
        )
        .unwrap();
    });
    kept_because("retention-own-copy", "another directory", |lib, id, dir| {
        let copy = lib.root.join("backup").join(dir.file_name().unwrap());
        fs::create_dir_all(&copy).unwrap();
        fs::write(copy.join("original.png"), b"the user's copy").unwrap();
        let _ = id;
    });
    kept_because("retention-own-second", "second folder", |lib, _, dir| {
        let copy = lib.root.join("2026").join("12").join("05");
        fs::create_dir_all(&copy).unwrap();
        fs::create_dir(copy.join(dir.file_name().unwrap())).unwrap();
    });
    kept_because("retention-own-moved", "not found", |lib, _, dir| {
        let elsewhere = lib.root.join("2026").join("12").join("140213-moved");
        fs::rename(dir, elsewhere).unwrap();
    });
}

#[test]
fn a_capture_without_a_committed_region_is_never_deleted() {
    let lib = Library::new("retention-legacy");
    let time_ms = NOW - 100 * DAY_MS;
    let id = CaptureId::new(time_ms, 1);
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
    fs::write(
        path.join("meta.txt"),
        format!("id={id}\ntime_ms={time_ms}\nkind=screenshot\nregion=0,0,1,1\n"),
    )
    .unwrap();
    lib.recent();
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!((report.deleted.len(), report.skipped), (0, 1), "{report:?}");
    assert!(report.kept[0].contains("predates verifiable records"));
}

#[test]
#[ignore = "needs the symbolic-link privilege (Developer Mode or elevation); run with --ignored"]
fn a_symbolic_link_member_keeps_the_capture_and_its_target() {
    let outside = Library::new("retention-symlink-target");
    let target = outside.root.join("outside.png");
    fs::write(&target, b"outside").unwrap();
    kept_because("retention-symlink", "not a plain file", |_, _, dir| {
        std::os::windows::fs::symlink_file(&target, dir.join("pointer.png"))
            .expect("this test requires the privilege to create symbolic links");
    });
    assert_eq!(fs::read(&target).unwrap(), b"outside");
}

// ---- Whole-pass refusal ----------------------------------------------------------------

/// A library with a deletable capture, spoiled as a whole: nothing at all is deleted.
fn pass_refused(label: &str, why: &str, spoil: impl FnOnce(&Library)) -> Library {
    let lib = Library::new(label);
    let old = lib.shot(1, 100, 1);
    lib.recent();
    spoil(&lib);
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert!(report.deleted.is_empty(), "{label}: {report:?}");
    assert!(report.uncertain(), "{label}: {report:?}");
    assert!(
        report.stopped.as_deref().is_some_and(|s| s.contains(why)),
        "{label}: expected {why:?} in {report:?}"
    );
    assert!(lib.exists(old) && lib.live(old), "{label}");
    lib
}

#[test]
fn a_journal_that_is_not_verified_whole_stops_the_pass() {
    pass_refused("retention-j-damaged", "damaged journal lines", |lib| {
        lib.append(b"starred\tnot-a-record\n");
    });
    pass_refused("retention-j-torn", "torn line", |lib| {
        lib.append(b"starred\t");
    });
    pass_refused("retention-j-unknown", "newer mdcap", |lib| {
        let line = journal::encode(&Record::Starred {
            id: CaptureId::new(1, 1),
            starred: true,
            extra: vec![],
        });
        // An intact line of a record kind this version does not know.
        let renamed = line.replacen("starred", "pinned", 1);
        let (payload, _) = renamed.trim_end().rsplit_once('\t').unwrap();
        lib.append(format!("{payload}\t{:016x}\n", checksum(payload.as_bytes())).as_bytes());
    });
    pass_refused("retention-j-no-header", "no header", |lib| {
        let text = fs::read_to_string(lib.root.join("journal.txt")).unwrap();
        let body = text.split_once('\n').unwrap().1;
        fs::write(lib.root.join("journal.txt"), body).unwrap();
    });
    pass_refused("retention-j-newer", "no header", |lib| {
        let text = fs::read_to_string(lib.root.join("journal.txt")).unwrap();
        let body = text.split_once('\n').unwrap().1;
        let payload = "#mdcap-journal 2";
        let header = format!("{payload}\t{:016x}\n", checksum(payload.as_bytes()));
        fs::write(lib.root.join("journal.txt"), header + body).unwrap();
    });
    pass_refused("retention-j-not-text", "not text", |lib| {
        lib.append(b"\xff\xfe\n");
    });
    pass_refused("retention-j-linked", "single name", |lib| {
        fs::hard_link(lib.root.join("journal.txt"), lib.root.join("journal-2.txt")).unwrap();
    });
    pass_refused("retention-j-duplicate", "twice", |lib| {
        let id = lib.shot(1, 100, 1);
        let _ = id;
    });
}

#[test]
fn an_unreadable_pending_intent_stops_the_pass() {
    pass_refused("retention-i-garbage", "is damaged", |lib| {
        fs::write(lib.root.join(INTENT_FILE), b"garbage").unwrap();
    });
    pass_refused("retention-i-flipped", "is damaged", |lib| {
        let body = format!("{INTENT_HEAD}\nid={}\n", CaptureId::new(1, 1));
        let text = sealed(&body).replace("id=", "id=0");
        fs::write(lib.root.join(INTENT_FILE), text).unwrap();
    });
    pass_refused("retention-i-older", "not one this version wrote", |lib| {
        let text = sealed("mdcap-retention-intent 0\nid=x\n");
        fs::write(lib.root.join(INTENT_FILE), text).unwrap();
    });
    pass_refused("retention-i-directory", "retention-intent", |lib| {
        fs::create_dir(lib.root.join(INTENT_FILE)).unwrap();
    });
    pass_refused("retention-i-unknown", "does not know", |lib| {
        let id = lib.shot(77, 100, 1);
        let folder = read_folder(&lib.root, &format!("2026/12/04/140213-{id}"), &idle()).unwrap();
        let mut intent = Intent::new(
            id,
            &CaptureKind::Screenshot,
            root_identity(&lib.root),
            &folder,
        );
        intent.id = CaptureId::new(5, 5);
        intent.rel = format!("2026/12/04/140213-{}", intent.id);
        write_state(&lib.root, INTENT_FILE, &intent.encode()).unwrap();
    });
    pass_refused("retention-i-elsewhere", "another library", |lib| {
        let id = lib.shot(77, 100, 1);
        let folder = read_folder(&lib.root, &format!("2026/12/04/140213-{id}"), &idle()).unwrap();
        let mut intent = Intent::new(
            id,
            &CaptureKind::Screenshot,
            root_identity(&lib.root),
            &folder,
        );
        intent.root.1 += 1;
        write_state(&lib.root, INTENT_FILE, &intent.encode()).unwrap();
    });
}

fn idle() -> Control<'static> {
    const ENV: Env<'static> = Env {
        now_ms: NOW,
        uptime_ms: UP,
        space: &PLENTY,
        foreground: &|| false,
        decided: &|| true,
    };
    Control {
        env: &ENV,
        deadline: Instant::now() + PASS_BUDGET,
        max: MAX_DELETIONS,
        step: &|_| Ok(()),
        preview: false,
    }
}

fn root_identity(root: &Path) -> Identity {
    Stat::of(&open_attributes(root).unwrap()).unwrap().identity
}

#[test]
fn a_directory_that_cannot_be_listed_stops_the_pass() {
    let outside = Library::new("retention-list-outside");
    let lib = pass_refused("retention-list-junction-day", "is a link", |lib| {
        junction(&lib.root.join("2026").join("12").join("09"), &outside.root);
    });
    drop(lib);
    pass_refused("retention-list-junction-other", "is a link", |lib| {
        fs::create_dir(lib.root.join("backup")).unwrap();
        junction(&lib.root.join("backup").join("old"), &outside.root);
    });
    // A date directory another process holds without sharing cannot be listed: it could
    // hold a second folder of a capture, so nothing is deleted.
    let held = Cell::new(None);
    pass_refused(
        "retention-list-denied",
        "cannot be listed completely",
        |lib| {
            let hidden = lib.root.join("2026").join("11");
            fs::create_dir(&hidden).unwrap();
            held.set(Some(
                OpenOptions::new()
                    .access_mode(FILE_LIST_DIRECTORY.0)
                    .share_mode(0)
                    .custom_flags(DIRECTORY)
                    .open(&hidden)
                    .unwrap(),
            ));
        },
    );
    drop(held);
    pass_refused("retention-list-tmp", "tmp", |lib| {
        junction(&lib.root.join("tmp"), &outside.root);
    });
    pass_refused("retention-high-water", "id-high-water", |lib| {
        fs::write(lib.root.join("id-high-water"), b"nonsense").unwrap();
    });
}

#[test]
fn a_library_reached_through_a_junction_is_listed_as_itself_but_a_linked_root_is_refused() {
    let lib = Library::new("retention-root-link");
    let old = lib.shot(1, 100, 1);
    lib.recent();
    let link = lib.root.with_extension("link");
    junction(&link, &lib.root);
    let report = sweep(&link, AGE, &PLENTY);
    fs::remove_dir(&link).unwrap();
    refused(&report, "is a link");
    assert!(lib.exists(old));
}

// ---- The clock -------------------------------------------------------------------------

fn at(root: &Path, now_ms: u64, uptime_ms: u64, limits: Limits, space: &dyn FreeSpace) -> Report {
    clean_in(
        root,
        limits,
        &Env {
            now_ms,
            uptime_ms,
            space,
            foreground: &|| false,
            decided: &|| true,
        },
    )
}

fn stored_clock(root: &Path) -> Clock {
    Clock::parse(&read_state(root, CLOCK_FILE).unwrap().unwrap()).unwrap()
}

#[test]
fn a_first_pass_only_records_a_baseline_and_it_is_trusted_after_it_held() {
    let lib = Library::new("retention-clock-first");
    fs::remove_file(lib.root.join(CLOCK_FILE)).unwrap();
    let old = lib.shot(1, 100, 1);
    lib.recent();
    // Every kind of deletion waits: age, size and low disk. Waiting is not a failure.
    let all = Limits::new(90, 1, 1, DAY_MS);
    waiting(&at(&lib.root, NOW, UP, all, &Space(0)), "first pass");
    assert_eq!(
        read_status(&lib.root).unwrap().unwrap().outcome,
        Outcome::Waiting
    );
    waiting(
        &at(&lib.root, NOW + 60_000, UP + 60_000, all, &Space(0)),
        "minutes old",
    );
    assert!(!stored_clock(&lib.root).verified);
    let held = CLOCK_HOLD_MS;
    let report = at(&lib.root, NOW + held, UP + held, AGE, &PLENTY);
    assert_eq!(report.deleted, [old], "{report:?}");
    assert!(stored_clock(&lib.root).verified);
}

#[test]
fn a_restart_and_a_step_wait_and_a_clock_behind_the_library_is_refused() {
    let lib = Library::new("retention-clock-jumps");
    let old = lib.shot(1, 80, 1);
    lib.recent();
    let all = Limits::new(90, 1, 1, DAY_MS);
    // A restart (the system's elapsed time starts again) with the clock 20 days on, which
    // would put the capture over its age: a new baseline, nothing deleted.
    let later = NOW + 20 * DAY_MS;
    waiting(
        &at(&lib.root, later, 1000, all, &Space(0)),
        "restart or clock change",
    );
    assert_eq!(
        stored_clock(&lib.root),
        Clock {
            wall: later,
            uptime: 1000,
            verified: false,
            trusted: NOW,
            hold: CLOCK_HOLD_MS,
            acknowledged: 0,
        }
    );
    // Passes cannot ratify it by repeating; only the baseline holding does.
    waiting(
        &at(&lib.root, later + 5, 1005, all, &Space(0)),
        "minutes old",
    );
    // A step within one run of the system starts over again.
    let stepped = later + DAY_MS;
    waiting(
        &at(&lib.root, stepped, 2000, all, &Space(0)),
        "restart or clock change",
    );
    assert!(lib.exists(old));
    // A clock behind the newest capture is wrong, not waiting, and the baseline is left.
    let before = stored_clock(&lib.root);
    refused(
        &at(&lib.root, NOW - DAY_MS, 9000, all, &Space(0)),
        "behind the newest capture",
    );
    assert_eq!(stored_clock(&lib.root), before);
    // Once the stepped baseline has held, the capture (now 101 days old) goes.
    let hold = CLOCK_HOLD_MS;
    let report = at(&lib.root, stepped + hold, 2000 + hold, AGE, &PLENTY);
    assert_eq!(report.deleted, [old], "{report:?}");

    // A clock behind the last trusted time is wrong as well.
    let young = Library::new("retention-clock-behind");
    young.shot(1, 100, 1);
    for _ in 0..2 {
        refused(
            &at(&young.root, NOW - 50 * DAY_MS, 1000, all, &Space(0)),
            "behind the last verified cleanup",
        );
        assert_eq!(stored_clock(&young.root).trusted, NOW);
    }
    assert_eq!(
        read_status(&young.root).unwrap().unwrap().outcome,
        Outcome::Uncertain
    );
}

#[test]
fn a_computer_that_was_off_for_months_cleans_again_after_a_longer_hold() {
    let lib = Library::new("retention-clock-off");
    let old = lib.shot(1, 80, 1);
    let recent = lib.recent();
    let far = NOW + 100 * DAY_MS;
    waiting(
        &at(&lib.root, far, 1000, AGE, &PLENTY),
        "100 days since the last cleanup",
    );
    assert_eq!(stored_clock(&lib.root).hold, CLOCK_LONG_HOLD_MS);
    // The ordinary ten minutes are not enough after such a step.
    let short = CLOCK_HOLD_MS;
    waiting(
        &at(&lib.root, far + short, 1000 + short, AGE, &PLENTY),
        "minutes old",
    );
    let long = CLOCK_LONG_HOLD_MS;
    let report = at(&lib.root, far + long, 1000 + long, AGE, &PLENTY);
    assert_eq!(report.deleted, [old], "{report:?}");
    assert!(recent.iter().all(|id| lib.exists(*id)));
    assert_eq!(stored_clock(&lib.root).hold, CLOCK_HOLD_MS);
}

#[test]
fn a_month_without_a_pass_in_one_run_of_the_system_is_no_jump() {
    let lib = Library::new("retention-clock-idle");
    let old = lib.shot(1, 80, 1);
    lib.recent();
    let month = 31 * DAY_MS;
    // The wall clock and the system's elapsed time drifted a minute apart meanwhile.
    let report = at(&lib.root, NOW + month, UP + month + 60_000, AGE, &PLENTY);
    assert_eq!(report.deleted, [old], "{report:?}");
}

#[test]
fn confirming_the_clock_replaces_any_baseline_and_still_waits_for_the_hold() {
    let lib = Library::new("retention-clock-confirm");
    let old = lib.shot(1, 100, 1);
    let recent = lib.recent();
    // The clock had been two days ahead and was corrected: it is now behind what cleanup
    // trusted and behind the newest captures. Passes refuse for good.
    let now = NOW - 2 * DAY_MS;
    for _ in 0..2 {
        refused(&at(&lib.root, now, 7000, AGE, &PLENTY), "confirm it");
    }
    assert_eq!(
        read_status(&lib.root).unwrap().unwrap().outcome,
        Outcome::Uncertain
    );
    let said = confirm_clock_at(&lib.root, now, 7000).unwrap();
    assert!(said.contains("10 minutes"), "{said}");
    let status = read_status(&lib.root).unwrap().unwrap();
    assert_eq!((status.outcome, status.reason), (Outcome::Waiting, said));
    assert_eq!(
        stored_clock(&lib.root),
        Clock {
            wall: now,
            uptime: 7000,
            verified: false,
            trusted: 0,
            hold: CLOCK_HOLD_MS,
            acknowledged: NOW,
        }
    );
    // Confirming trusts nothing at once.
    waiting(
        &at(&lib.root, now + 1000, 8000, AGE, &PLENTY),
        "minutes old",
    );
    let hold = CLOCK_HOLD_MS;
    let report = at(&lib.root, now + hold, 7000 + hold, AGE, &PLENTY);
    assert_eq!(report.deleted, [old], "{report:?}");
    // The captures dated after the confirmed time are kept, each until its own time.
    assert!(recent.iter().all(|id| lib.exists(*id)));
    // A capture dated later still, after the confirmation, makes the clock wrong again.
    lib.shot(999, 0, 1);
    let later = CaptureId::new(NOW + DAY_MS, 1);
    fs::write(lib.root.join("id-high-water"), later.to_text()).unwrap();
    refused(
        &at(&lib.root, now + hold + 1000, 8000 + hold, AGE, &PLENTY),
        "behind the newest capture",
    );

    // A baseline that cannot be read is replaced the same way.
    fs::write(lib.root.join(CLOCK_FILE), b"wall=1\n").unwrap();
    refused(
        &sweep(&lib.root, AGE, &PLENTY),
        "retention-clock is damaged",
    );
    confirm_clock_at(&lib.root, NOW + 2 * DAY_MS, 100).unwrap();
    waiting(
        &at(&lib.root, NOW + 2 * DAY_MS + 1, 101, AGE, &PLENTY),
        "minutes old",
    );
}

// ---- What a pass leaves for the user interface -----------------------------------------

#[test]
fn a_pass_leaves_its_status_and_one_that_yields_leaves_the_last_one() {
    let lib = Library::new("retention-status");
    assert_eq!(read_status(&lib.root).unwrap(), None);
    let stray = lib.shot(1, 100, 64 * 1024);
    fs::write(folder(&lib.root, stray).join("notes.txt"), b"mine").unwrap();
    let old = lib.shot(2, 100, 1);
    lib.recent();
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!(report.deleted, [old]);
    let status = read_status(&lib.root).unwrap().unwrap();
    assert_eq!(
        status,
        Status {
            time_ms: NOW,
            outcome: Outcome::Done,
            reason: String::new(),
            deleted: 1,
            kept: 1,
            unmanaged: 1,
            unmanaged_bytes: report.unmanaged_bytes,
            orphans: 0,
            still_over: false,
            low_disk: false,
            clock: false,
            deferred: 0,
            deferred_since_ms: 0,
            held: 0,
            held_captures: vec![],
        }
    );
    assert!(status.unmanaged_bytes >= 64 * 1024);
    // Making way for foreground work says nothing new about the library, but the holding
    // off is counted, from the first time on, so that it cannot go on unseen.
    for (n, now) in [(1, NOW + 5), (2, NOW + 9)] {
        let yielded = clean_in(
            &lib.root,
            AGE,
            &Env {
                now_ms: now,
                ..env(&PLENTY, &|| true)
            },
        );
        assert_eq!(yielded.outcome, Outcome::Foreground);
        assert_eq!(
            read_status(&lib.root).unwrap().unwrap(),
            Status {
                deferred: n,
                deferred_since_ms: NOW + 5,
                ..status.clone()
            }
        );
    }
    // The next pass that gets to run starts the count again.
    let ran = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!(ran.outcome, Outcome::Done);
    assert_eq!(read_status(&lib.root).unwrap().unwrap().deferred, 0);
    // A refusal is what the interface shows as "Cleanup paused".
    lib.append(b"starred\tbroken\n");
    refused(&sweep(&lib.root, AGE, &PLENTY), "damaged journal lines");
    let paused = read_status(&lib.root).unwrap().unwrap();
    assert_eq!(paused.outcome, Outcome::Uncertain);
    assert!(paused.reason.contains("damaged journal lines"));
    assert!(!paused.clock);
    // Confirming the clock does not clear a stop that is not about the clock.
    confirm_clock_at(&lib.root, NOW, UP).unwrap();
    assert_eq!(read_status(&lib.root).unwrap().unwrap(), paused);
    // A status of the first format still reads.
    let first = sealed(
        "mdcap-retention-status 1\ntime=5\noutcome=stopped\nreason=the system clock is \
         behind the newest capture; if the clock is right, confirm it (mdcap-app clean \
         --confirm-clock)\ndeleted=0\nkept=0\nunmanaged=0\nunmanaged_bytes=0\norphans=0\n\
         still_over=0\nlow_disk=0\n",
    );
    fs::write(lib.root.join(STATUS_FILE), first).unwrap();
    let old = read_status(&lib.root).unwrap().unwrap();
    assert!(old.clock && old.deferred == 0 && old.outcome == Outcome::Uncertain);
    // A status of the second format (0.3.0 and 0.4.0, with held captures) still reads.
    let id = CaptureId::new(NOW - 5, 77);
    let second = format!(
        "mdcap-retention-status 2\ntime=7\noutcome=ok\nreason=\ndeleted=1\nkept=0\n\
         unmanaged=0\nunmanaged_bytes=0\norphans=0\nstill_over=0\nlow_disk=0\nheld=1\n\
         held_capture={id} objects.pending interrupted drawing save\n"
    );
    fs::write(lib.root.join(STATUS_FILE), sealed(&second)).unwrap();
    let two = read_status(&lib.root).unwrap().unwrap();
    assert!(!two.clock && two.deferred == 0 && two.outcome == Outcome::Done);
    assert_eq!(two.held, 1);
    assert_eq!(two.held_captures[0].file, "objects.pending");
    // A deferral counted on a second-format status is written in the third, held kept.
    let yielded = clean_in(&lib.root, AGE, &env(&PLENTY, &|| true));
    assert_eq!(yielded.outcome, Outcome::Foreground);
    let three = read_status(&lib.root).unwrap().unwrap();
    assert_eq!(three.deferred, 1);
    assert_eq!(three.held_captures, two.held_captures);
    // A second-format body with a stray line is refused, not read loosely.
    let damaged = second.replace("held=1\n", "held=1\nclock=1\n");
    fs::write(lib.root.join(STATUS_FILE), sealed(&damaged)).unwrap();
    assert!(read_status(&lib.root).is_err());
    // A status that is not the cleaner's is an error, not "no status".
    fs::write(lib.root.join(STATUS_FILE), b"outcome=ok\n").unwrap();
    assert!(read_status(&lib.root).is_err());
}

#[test]
fn a_pass_that_yields_before_any_status_exists_writes_none() {
    let lib = Library::new("retention-status-none");
    lib.recent();
    let yielded = clean_in(&lib.root, AGE, &env(&PLENTY, &|| true));
    assert_eq!(yielded.outcome, Outcome::Foreground);
    assert_eq!(read_status(&lib.root).unwrap(), None);
}

#[test]
fn the_clock_is_confirmed_only_in_a_library() {
    let dir = std::env::temp_dir().join(format!(
        "mdcap-retention-not-library-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let untouched = |dir: &Path| fs::read_dir(dir).unwrap().count();
    // An empty directory, one with a file named like the journal, one with another
    // version's journal: nothing of ours is left in any of them.
    assert!(confirm_clock_at(&dir, NOW, UP).is_err());
    assert_eq!(untouched(&dir), 0);
    fs::write(dir.join("journal.txt"), b"notes\n").unwrap();
    assert!(confirm_clock_at(&dir, NOW, UP).is_err());
    assert_eq!(untouched(&dir), 1);
    fs::remove_file(dir.join("journal.txt")).unwrap();
    fs::create_dir(dir.join("journal.txt")).unwrap();
    assert!(confirm_clock_at(&dir, NOW, UP).is_err());
    assert_eq!(untouched(&dir), 1);
    fs::remove_dir_all(&dir).unwrap();
    // A library whose journal is damaged further down is still a library.
    let lib = Library::new("retention-clock-damaged-journal");
    lib.append(b"starred\tbroken\n");
    confirm_clock_at(&lib.root, NOW, UP).unwrap();
}

// ---- Size, and captures cleanup cannot manage ------------------------------------------

const KB: usize = 1024;

#[test]
fn captures_cleanup_cannot_manage_do_not_count_against_the_ones_it_can() {
    let lib = Library::new("retention-unmanaged");
    // An old capture that will never be cleaned, and larger than the whole limit.
    let stray = lib.shot(1, 80, 512 * KB);
    fs::write(folder(&lib.root, stray).join("notes.txt"), b"mine").unwrap();
    let a = lib.shot(2, 60, 64 * KB);
    let b = lib.shot(3, 50, 64 * KB);
    lib.recent();
    let report = sweep(
        &lib.root,
        Limits::new(0, 300 * KB as u64, 0, DAY_MS),
        &PLENTY,
    );
    assert_eq!(report.deleted, [], "{report:?}");
    assert_eq!(report.unmanaged, 1);
    assert!(report.unmanaged_bytes >= 512 * KB as u64);
    assert!(!report.still_over);
    assert!(lib.exists(a) && lib.exists(b) && lib.exists(stray));
}

#[test]
fn size_cleanup_never_passes_an_older_capture_it_had_to_keep() {
    let lib = Library::new("retention-barrier");
    let a = lib.shot(1, 70, 64 * KB);
    let stray = lib.shot(2, 60, 64 * KB);
    fs::write(folder(&lib.root, stray).join("notes.txt"), b"mine").unwrap();
    let b = lib.shot(3, 50, 64 * KB);
    let c = lib.shot(4, 40, 64 * KB);
    lib.recent();
    // Even with everything deletable gone the library would be over: only what is older
    // than the kept capture goes.
    let tight = Limits::new(0, 100 * KB as u64, 0, DAY_MS);
    let report = sweep(&lib.root, tight, &PLENTY);
    assert_eq!(report.deleted, [a], "{report:?}");
    assert!(report.still_over);
    assert!(lib.exists(stray) && lib.exists(b) && lib.exists(c));
    // The age rule is each capture's own and is not held back by it.
    let report = sweep(&lib.root, Limits::new(45, 0, 0, DAY_MS), &PLENTY);
    assert_eq!(report.deleted, [b], "{report:?}");
    assert!(lib.exists(stray) && lib.exists(c));
}

#[test]
fn a_capture_kept_at_the_moment_of_its_deletion_stops_the_size_rule_there() {
    let lib = Library::new("retention-barrier-late");
    let a = lib.shot(1, 70, 64 * KB);
    let b = lib.shot(2, 60, 64 * KB);
    lib.recent();
    let spoiled = Cell::new(false);
    let tight = Limits::new(0, 10 * KB as u64, 0, DAY_MS);
    let report = sweep_steps(&lib.root, tight, &|step| {
        if step == Step::BeforeIntent && !spoiled.replace(true) {
            fs::write(folder(&lib.root, a).join("notes.txt"), b"just now").unwrap();
        }
        Ok(())
    });
    assert_eq!(report.deleted, [], "{report:?}");
    assert!(report.kept[0].contains("new entry"), "{report:?}");
    assert!(report.still_over && report.stopped.is_none());
    assert!(lib.exists(a) && lib.live(a) && lib.exists(b) && lib.live(b));
    assert!(!lib.pending());
}

// ---- Low disk --------------------------------------------------------------------------

/// Short of the recorder's guard by less than one of the test's captures.
const SHORT: u64 = START_FREE_BYTES - 40 * 1024;

struct Refilling(Cell<u32>);

// SAFETY: the test uses it from one thread.
unsafe impl Sync for Refilling {}
// SAFETY: as above.
unsafe impl Send for Refilling {}

impl FreeSpace for Refilling {
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        let asked = self.0.get();
        self.0.set(asked + 1);
        // Short for the pass's first question and the first deletion's, then roomy.
        Ok(if asked < 2 { SHORT } else { u64::MAX })
    }
}

#[test]
fn low_disk_deletions_ask_for_the_free_space_again_before_each_one() {
    let lib = Library::new("retention-low-disk");
    let first = lib.shot(1, 30, 64 * KB);
    let second = lib.shot(2, 20, 64 * KB);
    let starred = lib.shot(3, 40, 64 * KB);
    lib.record(Record::Starred {
        id: starred,
        starred: true,
        extra: vec![],
    });
    lib.recent();
    let roomy = Limits::new(0, u64::MAX, 0, DAY_MS);
    let report = sweep(&lib.root, roomy, &Refilling(Cell::new(0)));
    assert_eq!(report.deleted, [first], "{report:?}");
    assert!(report.low_disk && !report.low_disk_unreachable);
    assert!(lib.exists(second) && lib.exists(starred));
    // Without a size limit the user has asked for no size cleanup at all.
    let report = sweep(&lib.root, Limits::new(0, 0, 0, DAY_MS), &Space(SHORT));
    assert_eq!(report.deleted, []);
    // Short all the way: what is deletable goes, the protections stay.
    let report = sweep(&lib.root, roomy, &Space(SHORT));
    assert_eq!(report.deleted, [second], "{report:?}");
    assert!(lib.exists(starred));
}

#[test]
fn low_disk_deletes_nothing_when_it_could_not_lift_the_volume_over_the_guard() {
    let lib = Library::new("retention-low-disk-hopeless");
    let a = lib.shot(1, 30, 64 * KB);
    let b = lib.shot(2, 20, 64 * KB);
    lib.recent();
    let roomy = Limits::new(0, u64::MAX, 0, DAY_MS);
    // Both captures together free 128 KiB; the volume is short by far more.
    for free in [0, START_FREE_BYTES - 1024 * 1024] {
        let report = sweep(&lib.root, roomy, &Space(free));
        assert_eq!(report.deleted, [], "{report:?}");
        assert!(report.low_disk && report.low_disk_unreachable);
        assert_eq!(report.stopped, None);
    }
    // Short by what the two can free: both go.
    let report = sweep(&lib.root, roomy, &Space(START_FREE_BYTES - 100 * 1024));
    assert_eq!(report.deleted, [a, b], "{report:?}");

    // What lies behind a capture that has to be kept does not count as deletable.
    let lib = Library::new("retention-low-disk-barrier");
    let stray = lib.shot(1, 30, 64 * KB);
    fs::write(folder(&lib.root, stray).join("notes.txt"), b"mine").unwrap();
    let newer = lib.shot(2, 20, 64 * KB);
    lib.recent();
    let report = sweep(&lib.root, roomy, &Space(SHORT));
    assert_eq!(report.deleted, [], "{report:?}");
    assert!(report.low_disk_unreachable && lib.exists(newer));
}

// ---- Yielding to foreground work -------------------------------------------------------

#[test]
fn a_foreground_role_at_any_moment_ends_the_pass_without_another_operation() {
    // Count the questions a complete pass asks, then answer yes at each one in turn.
    let questions = {
        let lib = Library::new("retention-yield-count");
        lib.shot(1, 100, 1);
        lib.shot(2, 100, 1);
        lib.recent();
        let asked = Cell::new(0u32);
        let foreground = || {
            asked.set(asked.get() + 1);
            false
        };
        let report = clean_in(&lib.root, AGE, &env(&PLENTY, &foreground));
        assert_eq!(report.deleted.len(), 2);
        asked.get()
    };
    assert!(questions > 20, "the pass asks before every operation");
    for appear_at in 1..=questions {
        let lib = Library::new("retention-yield");
        let ids = [lib.shot(1, 100, 1), lib.shot(2, 100, 1)];
        lib.recent();
        let asked = Cell::new(0u32);
        let foreground = || {
            asked.set(asked.get() + 1);
            asked.get() >= appear_at
        };
        let report = clean_in(&lib.root, AGE, &env(&PLENTY, &foreground));
        assert!(!report.uncertain(), "{appear_at}: {report:?}");
        assert!(
            report
                .stopped
                .as_deref()
                .is_some_and(|s| s.contains("foreground")),
            "{appear_at}: {report:?}"
        );
        assert_eq!(
            asked.get(),
            appear_at,
            "nothing was asked or done after the answer"
        );
        // Whatever was deleted was deleted whole, and nothing is left half done.
        for id in ids {
            assert_eq!(lib.exists(id), lib.live(id), "{appear_at}");
            assert_eq!(lib.exists(id), !report.deleted.contains(&id), "{appear_at}");
        }
        assert!(!lib.pending(), "{appear_at}");
    }
}

#[test]
fn the_real_foreground_entry_points_work_at_every_point_of_a_pass() {
    // At each step of a deletion, a screenshot is stored and finished, the history is read,
    // a capture is looked up and the start-up recovery walks the library: none waits and none
    // fails.
    for step in [
        Step::BeforeIntent,
        Step::Opened,
        Step::Intent,
        Step::Journaled,
        Step::Verified,
        Step::File,
        Step::Directory,
        Step::Flushed,
        Step::Complete,
    ] {
        let lib = Library::new("retention-foreground");
        let old = lib.shot(1, 100, 1);
        let other = lib.shot(2, 100, 1);
        lib.recent();
        let done = Cell::new(false);
        let report = sweep_steps(&lib.root, AGE, &|at| {
            if at == step && !done.replace(true) {
                let started = Instant::now();
                let stored = real_shot(&lib.root, NOW, 30);
                crate::finish(&lib.root, &stored, None, "cancelled", None, "", &[]).unwrap();
                crate::history(&lib.root).unwrap();
                crate::capture_by_id(&lib.root, other).unwrap();
                // What every screenshot and window start runs over the whole library.
                crate::recover(&lib.root, None).unwrap();
                assert!(
                    started.elapsed() < Duration::from_millis(1500),
                    "{step:?}: foreground work waited {:?}",
                    started.elapsed()
                );
            }
            Ok(())
        });
        assert!(done.get(), "{step:?} was not reached");
        assert!(!report.uncertain(), "{step:?}: {report:?}");
        // The capture's journal append is seen: the pass deletes nothing more after it.
        assert!(report.deleted.len() <= 1, "{step:?}: {report:?}");
        assert_eq!(lib.exists(old), lib.live(old), "{step:?}");
        assert!(lib.exists(other) == lib.live(other), "{step:?}");
        assert!(!lib.pending(), "{step:?}");
    }
}

#[test]
fn a_held_journal_lock_is_not_waited_for() {
    let lib = Library::new("retention-journal-busy");
    let old = lib.shot(1, 100, 1);
    lib.recent();
    let holder = crate::lock(&lib.root).unwrap();
    let started = Instant::now();
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(report.stopped.as_deref(), Some("the journal is in use"));
    assert!(!report.uncertain() && report.deleted.is_empty());
    assert!(lib.exists(old) && lib.live(old) && !lib.pending());
    drop(holder);
    assert_eq!(sweep(&lib.root, AGE, &PLENTY).deleted, [old]);
}

#[test]
fn a_journal_that_changed_since_it_was_verified_is_not_appended_to() {
    let lib = Library::new("retention-journal-moved");
    let old = lib.shot(1, 100, 1);
    lib.recent();
    let report = sweep_steps(&lib.root, AGE, &|step| {
        if step == Step::BeforeIntent {
            // The user stars the capture in the main window at the last moment.
            lib.record(Record::Starred {
                id: old,
                starred: true,
                extra: vec![],
            });
        }
        Ok(())
    });
    assert_eq!(
        report.stopped.as_deref(),
        Some("the journal changed since it was verified")
    );
    assert!(report.deleted.is_empty() && !report.uncertain());
    assert!(lib.exists(old) && lib.live(old) && !lib.pending());
    assert_eq!(sweep(&lib.root, AGE, &PLENTY).deleted, []);
}

#[test]
fn a_second_cleaner_and_an_expired_budget_do_nothing() {
    let lib = Library::new("retention-budget");
    let ids: Vec<_> = (1..=4).map(|seq| lib.shot(seq, 100, 1)).collect();
    lib.recent();
    let run_with = |deadline: Instant, max: usize| {
        run(
            &lib.root,
            AGE,
            &Control {
                env: &env(&PLENTY, &|| false),
                deadline,
                max,
                step: &|_| Ok(()),
                preview: false,
            },
        )
    };
    let report = run_with(Instant::now(), MAX_DELETIONS);
    assert_eq!(report.stopped.as_deref(), Some("the pass ran out of time"));
    assert!(report.deleted.is_empty() && !lib.pending());

    let worker = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lib.root.join(WORKER_FILE))
        .unwrap();
    worker.lock().unwrap();
    let report = run_with(Instant::now() + PASS_BUDGET, MAX_DELETIONS);
    assert_eq!(
        report.stopped.as_deref(),
        Some("another cleanup pass is running")
    );
    drop(worker);

    let report = run_with(Instant::now() + PASS_BUDGET, 3);
    assert_eq!(report.deleted, ids[..3]);
    assert!(report.stopped.is_some() && !report.uncertain());
    assert!(lib.exists(ids[3]) && lib.live(ids[3]));
}

// ---- Crashes and replay ----------------------------------------------------------------

#[test]
fn retention_crash_child() {
    let (Some(root), Ok(stage)) = (
        std::env::var_os("MDCAP_RETENTION_CRASH_ROOT"),
        std::env::var("MDCAP_RETENTION_CRASH_STEP"),
    ) else {
        return;
    };
    sweep_steps(Path::new(&root), AGE, &|step| {
        if format!("{step:?}") == stage {
            std::process::exit(90);
        }
        Ok(())
    });
    panic!("step {stage} not reached");
}

fn crash_at(lib: &Library, step: Step) {
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "retention::tests::retention_crash_child",
            "--nocapture",
        ])
        .env("MDCAP_RETENTION_CRASH_ROOT", &lib.root)
        .env("MDCAP_RETENTION_CRASH_STEP", format!("{step:?}"))
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(90), "{step:?}");
}

#[test]
fn a_process_killed_at_any_step_is_settled_by_the_next_pass() {
    for step in [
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
        let lib = Library::new("retention-crash");
        let old = lib.shot(1, 100, 4096);
        fs::write(folder(&lib.root, old).join("pointer.png"), b"pointer").unwrap();
        let other = lib.shot(2, 99, 1);
        lib.recent();
        crash_at(&lib, step);
        let committed = !lib.live(old);
        assert_eq!(
            committed,
            !matches!(
                step,
                Step::BeforeIntent | Step::Opened | Step::Intent | Step::Locked
            ),
            "{step:?}: nothing is unlinked before the journal has the deletion"
        );
        if !committed {
            assert_eq!(fs::read_dir(folder(&lib.root, old)).unwrap().count(), 3);
        }
        let report = sweep(&lib.root, AGE, &PLENTY);
        assert_eq!(report.deleted, [old, other], "{step:?}: {report:?}");
        assert_eq!(report.stopped, None, "{step:?}");
        assert!(
            !lib.exists(old) && !lib.live(old) && !lib.pending(),
            "{step:?}"
        );
    }
}

#[test]
fn an_intent_the_journal_never_committed_deletes_nothing_later() {
    let lib = Library::new("retention-void-intent");
    let old = lib.shot(1, 100, 1);
    lib.recent();
    crash_at(&lib, Step::Intent);
    assert!(lib.pending() && lib.live(old));
    // The user stars it before the next pass: the old intent must not carry the deletion.
    lib.record(Record::Starred {
        id: old,
        starred: true,
        extra: vec![],
    });
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!((report.deleted.len(), report.stopped), (0, None));
    assert!(lib.exists(old) && lib.live(old) && !lib.pending());
}

/// A deletion killed after its journal record, then the folder changed by `change`: the
/// next pass unlinks nothing of it, gives the deletion up, says so, and goes on. The folder
/// is counted as left over from then on and never touched.
fn replay_given_up(label: &str, why: &str, change: impl FnOnce(&Path)) {
    let lib = Library::new(label);
    let old = lib.shot(1, 100, 4096);
    fs::write(folder(&lib.root, old).join("pointer.png"), b"pointer").unwrap();
    let other = lib.shot(2, 99, 1);
    lib.recent();
    crash_at(&lib, Step::Journaled);
    let dir = folder(&lib.root, old);
    change(&dir);
    let entries = || -> Vec<_> {
        fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect()
    };
    let before = entries();
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert!(
        report.abandoned.as_deref().is_some_and(|s| s.contains(why)),
        "{label}: expected {why:?} in {report:?}"
    );
    assert!(
        !report.uncertain() && report.stopped.is_none(),
        "{label}: {report:?}"
    );
    assert_eq!(before, entries(), "{label}: nothing was unlinked");
    assert!(!lib.pending(), "{label}: the intent is dropped");
    // The pass was not blocked: the other capture went.
    assert_eq!(report.deleted, [other], "{label}: {report:?}");
    // Where the whole day was moved aside, both the moved folder and the new one are named
    // for the deleted capture.
    let orphans = if label.ends_with("-day") { 2 } else { 1 };
    assert_eq!(report.orphans, orphans, "{label}: {report:?}");
    let status = read_status(&lib.root).unwrap().unwrap();
    assert!(status.reason.contains("given up"), "{label}: {status:?}");
    // Later passes count the folder and leave it.
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!(
        (report.abandoned, report.orphans),
        (None, orphans),
        "{label}"
    );
    assert!(report.deleted.is_empty() && report.stopped.is_none());
    assert_eq!(before, entries(), "{label}: nothing was unlinked later");
}

#[test]
fn a_committed_deletion_whose_folder_changed_is_given_up_and_blocks_nothing() {
    replay_given_up("retention-replay-new", "new entry", |dir| {
        fs::write(
            dir.join("exact.png"),
            b"an allowed name, but not in the intent",
        )
        .unwrap();
    });
    replay_given_up("retention-replay-rewritten", "replaced or changed", |dir| {
        // Rewritten in place: the same file identity and the same size.
        let mut file = OpenOptions::new()
            .write(true)
            .open(dir.join("pointer.png"))
            .unwrap();
        file.write_all(b"POINTER").unwrap();
    });
    replay_given_up("retention-replay-replaced", "replaced or changed", |dir| {
        fs::remove_file(dir.join("pointer.png")).unwrap();
        fs::write(dir.join("pointer.png"), b"pointer").unwrap();
    });
    replay_given_up("retention-replay-linked", "replaced or changed", |dir| {
        fs::hard_link(
            dir.join("original.png"),
            dir.parent().unwrap().join("kept.png"),
        )
        .unwrap();
    });
    replay_given_up("retention-replay-folder", "was replaced", |dir| {
        let moved = dir.with_file_name("moved-away");
        fs::rename(dir, &moved).unwrap();
        fs::create_dir(dir).unwrap();
        fs::copy(moved.join("pointer.png"), dir.join("pointer.png")).unwrap();
    });
    replay_given_up("retention-replay-day", "was replaced", |dir| {
        let day = dir.parent().unwrap();
        let moved = day.with_file_name("99");
        fs::rename(day, &moved).unwrap();
        fs::create_dir(day).unwrap();
        fs::create_dir(dir).unwrap();
        fs::write(dir.join("pointer.png"), b"pointer").unwrap();
    });
}

#[test]
fn a_committed_deletion_waits_for_a_member_that_is_open_elsewhere() {
    let lib = Library::new("retention-replay-busy");
    let old = lib.shot(1, 100, 4096);
    lib.recent();
    crash_at(&lib, Step::Journaled);
    let path = folder(&lib.root, old).join("original.png");
    let writer = OpenOptions::new().write(true).open(&path).unwrap();
    // Nothing shows that it changed; it cannot be examined now. The deletion stays pending.
    refused(&sweep(&lib.root, AGE, &PLENTY), "is pending");
    assert!(lib.pending() && path.exists());
    drop(writer);
    assert_eq!(sweep(&lib.root, AGE, &PLENTY).deleted, [old]);
    assert!(!lib.pending() && !lib.exists(old));
}

// ---- Verified under handles before anything is committed -------------------------------

#[test]
fn whatever_does_not_fit_before_the_commit_keeps_the_capture_with_nothing_written() {
    type Spoil = fn(&Path) -> Option<File>;
    let spoilers: [(&str, &str, Spoil); 4] = [
        ("new entry", "added", |dir| {
            fs::write(dir.join("exact.png"), b"new").unwrap();
            None
        }),
        ("replaced or changed", "rewritten", |dir| {
            let mut file = OpenOptions::new()
                .write(true)
                .open(dir.join("original.png"))
                .unwrap();
            file.write_all(b"X").unwrap();
            None
        }),
        ("is gone", "removed", |dir| {
            fs::remove_file(dir.join("original.png")).unwrap();
            None
        }),
        // Open for writing elsewhere: it cannot be held against writers, so it is left.
        ("original.png", "busy", |dir| {
            Some(
                OpenOptions::new()
                    .write(true)
                    .open(dir.join("original.png"))
                    .unwrap(),
            )
        }),
    ];
    for (why, label, spoil) in spoilers {
        let lib = Library::new("retention-precommit");
        let old = lib.shot(1, 100, 4096);
        let other = lib.shot(2, 99, 1);
        lib.recent();
        let journal = fs::read(lib.root.join("journal.txt")).unwrap();
        let held = Cell::new(None);
        let done = Cell::new(false);
        let report = sweep_steps(&lib.root, AGE, &|step| {
            if step == Step::BeforeIntent && !done.replace(true) {
                held.set(spoil(&folder(&lib.root, old)));
                // Nothing has been committed when the folder is compared.
                assert!(!lib.pending());
                assert_eq!(fs::read(lib.root.join("journal.txt")).unwrap(), journal);
            }
            Ok(())
        });
        drop(held);
        assert!(report.kept[0].contains(why), "{label}: {report:?}");
        // Kept, with the capture still in the journal, and the pass went on.
        assert_eq!(report.deleted, [other], "{label}: {report:?}");
        assert!(
            lib.exists(old) && lib.live(old) && !lib.pending(),
            "{label}"
        );
        assert!(
            report.stopped.is_none() && report.abandoned.is_none(),
            "{label}"
        );
    }
}

#[test]
fn the_folder_is_held_against_writers_from_before_the_commit_until_it_is_unlinked() {
    let lib = Library::new("retention-held");
    let old = lib.shot(1, 100, 4096);
    lib.recent();
    let dir = folder(&lib.root, old);
    let seen = Cell::new(0);
    let report = sweep_steps(&lib.root, AGE, &|step| {
        if matches!(
            step,
            Step::Opened | Step::Intent | Step::Locked | Step::Journaled | Step::Verified
        ) {
            seen.set(seen.get() + 1);
            let member = dir.join("original.png");
            assert!(
                OpenOptions::new().write(true).open(&member).is_err(),
                "{step:?}"
            );
            assert!(
                OpenOptions::new().append(true).open(&member).is_err(),
                "{step:?}"
            );
            assert!(
                fs::remove_file(&member).is_err() || member.exists(),
                "{step:?}"
            );
            assert!(
                fs::rename(&dir, dir.with_file_name("moved")).is_err(),
                "{step:?}"
            );
            // Reading stays possible throughout.
            assert!(!fs::read(dir.join("meta.txt")).unwrap().is_empty());
        }
        Ok(())
    });
    assert_eq!(seen.get(), 5);
    assert_eq!(report.deleted, [old], "{report:?}");
}

#[test]
fn a_new_entry_after_the_commit_leaves_the_folder_whole_and_the_next_pass_gives_it_up() {
    let lib = Library::new("retention-late-entry");
    let old = lib.shot(1, 100, 4096);
    lib.recent();
    let dir = folder(&lib.root, old);
    // The one thing the handles cannot prevent: a new file created in the folder.
    let report = sweep_steps(&lib.root, AGE, &|step| {
        if step == Step::Journaled {
            fs::write(dir.join("exact.png"), b"created after the commit").unwrap();
        }
        Ok(())
    });
    refused(&report, "holds a new entry");
    assert_eq!(
        fs::read_dir(&dir).unwrap().count(),
        3,
        "nothing was unlinked"
    );
    assert!(lib.pending() && !lib.live(old));
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert!(
        report.abandoned.is_some() && report.stopped.is_none(),
        "{report:?}"
    );
    assert_eq!(report.orphans, 1);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
    assert!(!lib.pending());
}

// ---- The journal lock and background mode ----------------------------------------------

#[test]
fn foreground_work_that_meets_the_held_journal_lock_waits_only_for_one_append() {
    let lib = Library::new("retention-lock-meet");
    let old = lib.shot(1, 100, 4096);
    lib.recent();
    let (locked, wait) = std::sync::mpsc::channel();
    let root = lib.root.clone();
    std::thread::scope(|scope| {
        let foreground = scope.spawn(move || {
            wait.recv().unwrap();
            let started = Instant::now();
            let stored = real_shot(&root, NOW, 30);
            crate::finish(&root, &stored, None, "cancelled", None, "", &[]).unwrap();
            started.elapsed()
        });
        let report = sweep_steps(&lib.root, AGE, &|step| {
            if step == Step::Locked {
                // The lock is held here. Let the screenshot run into it.
                locked.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(())
        });
        let waited = foreground.join().unwrap();
        // The writer's own limit is two seconds; it got through in a fraction of that,
        // the test's own 100 ms included.
        assert!(waited < Duration::from_millis(900), "waited {waited:?}");
        assert_eq!(report.deleted, [old], "{report:?}");
    });
}

#[test]
fn retention_priority_child() {
    if std::env::var_os("MDCAP_RETENTION_PRIORITY_CHILD").is_none() {
        return;
    }
    // Not in background mode: there is nothing to leave and nothing to enter again.
    assert!(!NormalPriority::enter().0);
    enter_background().unwrap();
    let normal = NormalPriority::enter();
    assert!(normal.0, "background mode was left");
    assert!(!NormalPriority::enter().0, "and is not active inside");
    drop(normal);
    assert!(NormalPriority::enter().0, "and was entered again after");
    std::process::exit(91);
}

#[test]
fn the_journal_locked_section_leaves_background_mode_and_enters_it_again() {
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "retention::tests::retention_priority_child",
            "--nocapture",
        ])
        .env("MDCAP_RETENTION_PRIORITY_CHILD", "1")
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(91));
}

#[test]
fn replay_tolerates_members_that_are_already_gone() {
    let lib = Library::new("retention-replay-missing");
    let old = lib.shot(1, 100, 4096);
    lib.recent();
    crash_at(&lib, Step::Journaled);
    fs::remove_file(folder(&lib.root, old).join("original.png")).unwrap();
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!(report.deleted, [old], "{report:?}");
    assert!(!lib.exists(old) && !lib.pending());
}

#[test]
fn a_pending_deletion_waits_for_every_whole_pass_condition() {
    let lib = Library::new("retention-replay-gated");
    let old = lib.shot(1, 100, 4096);
    lib.recent();
    crash_at(&lib, Step::Journaled);
    let members = || fs::read_dir(folder(&lib.root, old)).unwrap().count();
    // An untrusted clock.
    waiting(
        &at(&lib.root, NOW + DAY_MS, 5, AGE, &PLENTY),
        "restart or clock change",
    );
    assert_eq!(members(), 2);
    lib.trust_clock();
    // A damaged journal line.
    let journal = fs::read(lib.root.join("journal.txt")).unwrap();
    lib.append(b"starred\tbroken\n");
    refused(&sweep(&lib.root, AGE, &PLENTY), "damaged journal lines");
    assert_eq!(members(), 2);
    fs::write(lib.root.join("journal.txt"), journal).unwrap();
    // A foreground role.
    let report = clean_in(&lib.root, AGE, &env(&PLENTY, &|| true));
    assert!(report.stopped.is_some() && report.deleted.is_empty());
    assert_eq!(members(), 2);
    assert_eq!(sweep(&lib.root, AGE, &PLENTY).deleted, [old]);
}

// ---- The cleaner's own files -----------------------------------------------------------

#[test]
fn state_is_published_only_over_plain_files_of_the_cleaners_own() {
    let lib = Library::new("retention-state");
    let outside = lib.root.join("outside.txt");
    fs::write(&outside, b"not the cleaner's").unwrap();
    // A second name of some other file where the state would go: refused, and untouched.
    fs::hard_link(&outside, lib.root.join("retention-probe")).unwrap();
    assert!(write_state(&lib.root, "retention-probe", "x\n").is_err());
    fs::remove_file(lib.root.join("retention-probe")).unwrap();
    fs::hard_link(&outside, lib.root.join("retention-probe.tmp")).unwrap();
    assert!(write_state(&lib.root, "retention-probe", "x\n").is_err());
    fs::remove_file(lib.root.join("retention-probe.tmp")).unwrap();
    fs::create_dir(lib.root.join("retention-probe.tmp")).unwrap();
    assert!(write_state(&lib.root, "retention-probe", "x\n").is_err());
    fs::remove_dir(lib.root.join("retention-probe.tmp")).unwrap();
    assert_eq!(fs::read(&outside).unwrap(), b"not the cleaner's");
    // A leftover temporary file of an earlier, killed cleaner is replaced.
    fs::write(lib.root.join("retention-probe.tmp"), b"leftover").unwrap();
    write_state(&lib.root, "retention-probe", "x\n").unwrap();
    assert_eq!(
        read_state(&lib.root, "retention-probe").unwrap().as_deref(),
        Some("x\n")
    );
    assert!(!lib.root.join("retention-probe.tmp").exists());
}

#[test]
fn an_intent_reads_back_only_as_exactly_what_was_written() {
    let lib = Library::new("retention-intent-text");
    let id = lib.shot(1, 100, 10);
    let rel = format!("2026/12/04/140213-{id}");
    let folder = read_folder(&lib.root, &rel, &idle()).unwrap();
    let intent = Intent::new(
        id,
        &CaptureKind::Screenshot,
        root_identity(&lib.root),
        &folder,
    );
    let text = intent.encode();
    assert_eq!(Intent::parse(&text), Some(intent.clone()));
    assert_eq!(intent.members.len(), 2);
    for (from, to) in [
        ("kind=screenshot", "kind=other"),
        ("member=meta.txt", "member=notes.txt"),
        ("member=meta.txt", "member=original.png"),
        ("path=2026/12/04", "path=2026/12/../04"),
        ("path=2026/12/04", "path=C:/2026/12/04"),
        ("140213-", "140213-0"),
        ("\nid=", "\nid= "),
    ] {
        assert!(text.contains(from));
        assert_eq!(Intent::parse(&text.replacen(from, to, 1)), None, "{to}");
    }
    assert_eq!(Intent::parse(&format!("{text}member=\n")), None);
    assert_eq!(unsealed(&sealed(&text)), Some(text.as_str()));
    assert_eq!(unsealed(&sealed(&text).replacen("meta", "mate", 1)), None);
    assert_eq!(unsealed(&text), None);
}

#[path = "retention/user_tests.rs"]
mod user;

/// Every file under the library with its bytes and its last write.
fn everything(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
    let mut found = BTreeMap::new();
    let mut open = vec![root.to_owned()];
    while let Some(directory) = open.pop() {
        for entry in fs::read_dir(directory).unwrap().map(Result::unwrap) {
            let path = entry.path();
            if path.is_dir() {
                open.push(path);
            } else {
                let written = entry.metadata().unwrap().modified().unwrap();
                found.insert(path.clone(), (fs::read(path).unwrap(), written));
            }
        }
    }
    found
}

#[test]
fn a_preview_counts_what_the_pass_then_deletes_and_changes_nothing() {
    for (label, limits) in [
        ("preview-age", AGE),
        ("preview-size", Limits::new(0, 300_000, 0, DAY_MS)),
        ("preview-both", Limits::new(90, 300_000, 0, DAY_MS)),
        ("preview-none", Limits::new(0, 0, 0, DAY_MS)),
    ] {
        let lib = Library::new(label);
        for seq in 0..4 {
            lib.shot(seq, 100, 50_000);
        }
        for seq in 10..18 {
            lib.shot(seq, 20, 100_000);
        }
        lib.recent();
        // Also in a library cleanup has never seen: no baseline, no status, no lock file.
        fs::remove_file(lib.root.join(CLOCK_FILE)).unwrap();
        let before = everything(&lib.root);
        let preview = preview_at(&lib.root, limits, NOW, &PLENTY).unwrap();
        assert_eq!(everything(&lib.root), before, "{label}");

        lib.trust_clock();
        let report = sweep(&lib.root, limits, &PLENTY);
        assert_eq!(report.outcome, Outcome::Done, "{label}: {report:?}");
        assert_eq!(
            preview,
            Preview {
                captures: report.deleted.len(),
                bytes: report.deleted_bytes,
                low_disk: 0,
                still_over: report.still_over,
            },
            "{label}"
        );
        assert_eq!(preview.captures == 0, label == "preview-none", "{label}");
        assert_eq!(preview.bytes == 0, label == "preview-none", "{label}");
    }
}

/// What goes for low disk space goes below the size limit too, so the count has to name it.
#[test]
fn a_preview_counts_what_low_disk_space_deletes_below_the_limits() {
    let lib = Library::new("preview-low-disk");
    let old = lib.shot(1, 100, 64 * KB);
    let first = lib.shot(2, 30, 64 * KB);
    let second = lib.shot(3, 20, 64 * KB);
    lib.recent();
    let roomy = Limits::new(0, u64::MAX, 0, DAY_MS);
    let aged = Limits::new(90, u64::MAX, 0, DAY_MS);
    let count = |limits, free| {
        let before = everything(&lib.root);
        let preview = preview_at(&lib.root, limits, NOW, &Space(free)).unwrap();
        assert_eq!(everything(&lib.root), before);
        (preview.captures, preview.low_disk)
    };
    assert_eq!(count(roomy, START_FREE_BYTES), (0, 0));
    // Short by less than one capture: one is enough, whichever rule takes it.
    assert_eq!(count(roomy, SHORT), (1, 1));
    assert_eq!(count(aged, SHORT), (1, 0));
    // Short by two captures' worth: the aged one counts toward it.
    let two_short = START_FREE_BYTES - 100 * 1024;
    assert_eq!(count(roomy, two_short), (2, 2));
    assert_eq!(count(aged, two_short), (2, 1));
    // Out of reach, or without a size limit: nothing goes for the disk.
    assert_eq!(count(roomy, 0), (0, 0));
    assert_eq!(count(Limits::new(0, 0, 0, DAY_MS), SHORT), (0, 0));

    // The pass agrees; its own deletions free the space the fake volume then has.
    let report = sweep(&lib.root, aged, &Refilling(Cell::new(0)));
    assert_eq!(report.deleted, [old, first], "{report:?}");
    assert_eq!(report.deleted_for_low_disk, 1);
    assert!(lib.exists(second));
}

#[test]
fn a_preview_counts_past_one_pass_and_says_when_it_cannot_tell() {
    let lib = Library::new("preview-many");
    let old = MAX_DELETIONS as u64 + 3;
    for seq in 0..old {
        lib.shot(seq, 100, 10);
    }
    lib.recent();
    assert_eq!(
        preview_at(&lib.root, AGE, NOW, &PLENTY).unwrap().captures as u64,
        old
    );
    // The same doubts that stop a pass leave the count unknown.
    lib.append(b"not a record\n");
    let before = everything(&lib.root);
    assert!(preview_at(&lib.root, AGE, NOW, &PLENTY).is_err());
    assert_eq!(everything(&lib.root), before);
    // No library, nothing to count, and none is made.
    let absent = lib.root.join("absent");
    assert_eq!(
        preview_at(&absent, AGE, NOW, &PLENTY).unwrap(),
        Preview::default()
    );
    assert!(!absent.exists());
}

#[test]
fn a_decision_withdrawn_during_a_pass_stops_it_before_the_next_deletion() {
    let lib = Library::new("undecided");
    let ids: Vec<_> = (0..3).map(|seq| lib.shot(seq, 100, 10)).collect();
    lib.recent();
    let asked = Cell::new(0);
    let withdrawn = || {
        // Twice for the first: before it is read, and before its deletion is written.
        asked.set(asked.get() + 1);
        asked.get() <= 2
    };
    let report = clean_in(
        &lib.root,
        AGE,
        &Env {
            decided: &withdrawn,
            ..env(&PLENTY, &|| false)
        },
    );
    assert_eq!(report.outcome, Outcome::Foreground);
    assert!(report.stopped.unwrap().contains("turned off"));
    assert_eq!(report.deleted, [ids[0]]);
    assert!(!lib.exists(ids[0]) && lib.exists(ids[1]) && lib.exists(ids[2]));
    assert!(!lib.pending(), "nothing is left half done");
    // Withdrawn while the next one was being read: it stays, and nothing is left half done.
    asked.set(1);
    let withdrawn = || {
        asked.set(asked.get() + 1);
        asked.get() <= 2
    };
    let report = clean_in(
        &lib.root,
        AGE,
        &Env {
            decided: &withdrawn,
            ..env(&PLENTY, &|| false)
        },
    );
    assert!(
        report.deleted.is_empty() && lib.exists(ids[1]),
        "{report:?}"
    );
    assert!(!lib.pending());
    // Withdrawn from the start: nothing goes.
    let report = clean_in(
        &lib.root,
        AGE,
        &Env {
            decided: &|| false,
            ..env(&PLENTY, &|| false)
        },
    );
    assert!(report.deleted.is_empty() && lib.exists(ids[1]));
}
