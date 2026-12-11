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
        let root = std::env::temp_dir().join(format!(
            "mdcap-{label}-{}-{}",
            std::process::id(),
            crate::NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("journal.txt"), journal::header()).unwrap();
        let lib = Self { root };
        lib.trust_clock();
        lib
    }

    fn trust_clock(&self) {
        let clock = Clock {
            wall: NOW,
            uptime: UP,
            verified: true,
            trusted: NOW,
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
        },
    )
}

fn refused(report: &Report, why: &str) {
    assert!(report.deleted.is_empty(), "{report:?}");
    assert!(report.uncertain, "{report:?}");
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
    for kept in [starred, unfinished, owed, offered, writing, young] {
        assert!(lib.exists(kept) && lib.live(kept), "{kept}");
    }
    assert!(recent.iter().all(|id| lib.exists(*id)));
    assert!(!lib.exists(expired) && !lib.live(expired));
    assert!(!lib.pending());
    // A second pass has nothing left to do and is not confused by the first.
    let again = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!((again.deleted.len(), again.stopped), (0, None));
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
    assert!(report.uncertain, "{label}: {report:?}");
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
    };
    Control {
        env: &ENV,
        deadline: Instant::now() + PASS_BUDGET,
        max: MAX_DELETIONS,
        step: &|_| Ok(()),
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
    // Every kind of deletion waits: age, size and low disk.
    let all = Limits::new(90, 1, 1, DAY_MS);
    refused(&at(&lib.root, NOW, UP, all, &Space(0)), "first pass");
    refused(
        &at(&lib.root, NOW + 60_000, UP + 60_000, all, &Space(0)),
        "is trusted after",
    );
    assert!(!stored_clock(&lib.root).verified);
    let held = CLOCK_HOLD_MS;
    let report = at(&lib.root, NOW + held, UP + held, AGE, &PLENTY);
    assert_eq!(report.deleted, [old], "{report:?}");
    assert!(stored_clock(&lib.root).verified);
}

#[test]
fn a_restart_a_step_and_a_clock_behind_the_library_each_delete_nothing() {
    let lib = Library::new("retention-clock-jumps");
    let old = lib.shot(1, 80, 1);
    lib.recent();
    let all = Limits::new(90, 1, 1, DAY_MS);
    // A restart (the system's elapsed time starts again) with the clock 20 days on, which
    // would put the capture over its age: a new baseline, nothing deleted.
    let later = NOW + 20 * DAY_MS;
    refused(
        &at(&lib.root, later, 1000, all, &Space(0)),
        "restart or clock change",
    );
    assert_eq!(
        stored_clock(&lib.root),
        Clock {
            wall: later,
            uptime: 1000,
            verified: false,
            trusted: NOW
        }
    );
    // Passes cannot ratify it by repeating; only the baseline holding does.
    refused(
        &at(&lib.root, later + 5, 1005, all, &Space(0)),
        "is trusted after",
    );
    // A step within one run of the system starts over again.
    refused(
        &at(&lib.root, later + DAY_MS, 2000, all, &Space(0)),
        "restart or clock change",
    );
    // A clock behind the last trusted time, or behind the newest capture, is refused and
    // the baseline is left alone.
    let before = stored_clock(&lib.root);
    refused(
        &at(&lib.root, NOW - DAY_MS, 9000, all, &Space(0)),
        "behind the newest capture",
    );
    lib.trust_clock();
    let young = Library::new("retention-clock-behind");
    young.shot(1, 100, 1);
    refused(
        &at(&young.root, NOW - 50 * DAY_MS, 1000, all, &Space(0)),
        "behind the last verified cleanup",
    );
    assert_eq!(stored_clock(&young.root).trusted, NOW);
    let _ = before;
    assert!(lib.exists(old));
}

#[test]
fn a_clock_far_past_the_last_cleanup_is_refused_until_a_person_resets_the_baseline() {
    let lib = Library::new("retention-clock-far");
    let old = lib.shot(1, 80, 1);
    lib.recent();
    let far = NOW + 31 * DAY_MS;
    for uptime in [1000, 2000 + CLOCK_HOLD_MS] {
        refused(
            &at(&lib.root, far, uptime, AGE, &PLENTY),
            "days past the last verified",
        );
        assert_eq!(
            stored_clock(&lib.root).wall,
            NOW,
            "the baseline is not replaced"
        );
    }
    pass_refused(
        "retention-clock-damaged",
        "retention-clock is damaged",
        |lib| {
            fs::write(lib.root.join(CLOCK_FILE), b"wall=1\n").unwrap();
        },
    );
    assert!(lib.exists(old));
}

// ---- Low disk --------------------------------------------------------------------------

struct Refilling(Cell<u32>);

// SAFETY: the test uses it from one thread.
unsafe impl Sync for Refilling {}
// SAFETY: as above.
unsafe impl Send for Refilling {}

impl FreeSpace for Refilling {
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        let asked = self.0.get();
        self.0.set(asked + 1);
        // Short for the report's question and the first deletion's, then roomy.
        Ok(if asked < 2 { 0 } else { u64::MAX })
    }
}

#[test]
fn low_disk_deletions_ask_for_the_free_space_again_before_each_one() {
    let lib = Library::new("retention-low-disk");
    let first = lib.shot(1, 30, 1);
    let second = lib.shot(2, 20, 1);
    let starred = lib.shot(3, 40, 1);
    lib.record(Record::Starred {
        id: starred,
        starred: true,
        extra: vec![],
    });
    lib.recent();
    let roomy = Limits::new(0, u64::MAX, 0, DAY_MS);
    let report = sweep(&lib.root, roomy, &Refilling(Cell::new(0)));
    assert_eq!(report.deleted, [first], "{report:?}");
    assert!(report.low_disk);
    assert!(lib.exists(second) && lib.exists(starred));
    // Short all the way: everything deletable goes, the protections stay.
    let report = sweep(&lib.root, roomy, &Space(0));
    assert_eq!(report.deleted, [second], "{report:?}");
    assert!(lib.exists(starred));
    // Without a size limit the user has asked for no size cleanup at all.
    let third = lib.shot(4, 30, 1);
    let report = sweep(&lib.root, Limits::new(0, 0, 0, DAY_MS), &Space(0));
    assert_eq!(report.deleted.len(), 0);
    assert!(lib.exists(third));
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
        assert!(!report.uncertain, "{appear_at}: {report:?}");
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
        assert!(!report.uncertain, "{step:?}: {report:?}");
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
    assert!(!report.uncertain && report.deleted.is_empty());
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
    assert!(report.deleted.is_empty() && !report.uncertain);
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
    assert!(report.stopped.is_some() && !report.uncertain);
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
        Step::Intent,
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
            !matches!(step, Step::BeforeIntent | Step::Intent),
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
/// next pass unlinks nothing, deletes nothing else, and says the deletion is pending.
fn replay_stopped(label: &str, why: &str, change: impl FnOnce(&Path)) {
    let lib = Library::new(label);
    let old = lib.shot(1, 100, 4096);
    fs::write(folder(&lib.root, old).join("pointer.png"), b"pointer").unwrap();
    let other = lib.shot(2, 99, 1);
    lib.recent();
    crash_at(&lib, Step::Journaled);
    let dir = folder(&lib.root, old);
    change(&dir);
    let before: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    for _ in 0..2 {
        let report = sweep(&lib.root, AGE, &PLENTY);
        refused(&report, why);
        let after: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(before, after, "{label}: nothing was unlinked");
        assert!(lib.live(other) && lib.pending(), "{label}");
    }
}

#[test]
fn replay_unlinks_only_members_that_are_still_exactly_what_the_intent_recorded() {
    replay_stopped("retention-replay-new", "new entry", |dir| {
        fs::write(
            dir.join("exact.png"),
            b"an allowed name, but not in the intent",
        )
        .unwrap();
    });
    replay_stopped("retention-replay-rewritten", "replaced or changed", |dir| {
        // Rewritten in place: the same file identity and the same size.
        let mut file = OpenOptions::new()
            .write(true)
            .open(dir.join("pointer.png"))
            .unwrap();
        file.write_all(b"POINTER").unwrap();
    });
    replay_stopped("retention-replay-replaced", "replaced or changed", |dir| {
        fs::remove_file(dir.join("pointer.png")).unwrap();
        fs::write(dir.join("pointer.png"), b"pointer").unwrap();
    });
    replay_stopped("retention-replay-linked", "replaced or changed", |dir| {
        fs::hard_link(
            dir.join("original.png"),
            dir.parent().unwrap().join("kept.png"),
        )
        .unwrap();
    });
    replay_stopped("retention-replay-folder", "was replaced", |dir| {
        let moved = dir.with_file_name("moved-away");
        fs::rename(dir, &moved).unwrap();
        fs::create_dir(dir).unwrap();
        fs::copy(moved.join("pointer.png"), dir.join("pointer.png")).unwrap();
    });
    replay_stopped("retention-replay-day", "was replaced", |dir| {
        let day = dir.parent().unwrap();
        let moved = day.with_file_name("99");
        fs::rename(day, &moved).unwrap();
        fs::create_dir(day).unwrap();
        fs::create_dir(dir).unwrap();
        fs::write(dir.join("pointer.png"), b"pointer").unwrap();
    });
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
    refused(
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
