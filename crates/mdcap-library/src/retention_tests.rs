use super::*;
use mdcap_model::retention::DAY_MS;
use std::{io::Write, process::Command, sync::Barrier};

const NOW: u64 = 200 * DAY_MS;
const PLENTY: Space = Space(u64::MAX);
const AGE: Limits = Limits::new(90, 0, 1, DAY_MS);

struct Space(u64);

impl FreeSpace for Space {
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        Ok(self.0)
    }
}

struct Library {
    root: PathBuf,
    journal: File,
}

impl Library {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "mdcap-{label}-{}-{}",
            std::process::id(),
            crate::NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        ));
        fs::create_dir_all(&root).unwrap();
        let mut journal = File::create(root.join("journal.txt")).unwrap();
        journal.write_all(journal::header().as_bytes()).unwrap();
        Self { root, journal }
    }

    fn record(&mut self, record: Record) {
        self.journal
            .write_all(journal::encode(&record).as_bytes())
            .unwrap();
    }

    fn add(&mut self, seq: u64, age_days: u64, kind: CaptureKind, bytes: usize) -> CaptureId {
        let id = CaptureId::new(1, seq);
        self.record(Record::Created {
            id,
            time_ms: NOW - age_days * DAY_MS,
            kind,
            width: 1,
            height: 1,
            app: String::new(),
            title: String::new(),
            taken: String::new(),
            extra: vec![],
        });
        let path = folder(&self.root, id);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("data"), vec![0; bytes]).unwrap();
        id
    }

    fn shot(&mut self, seq: u64, age_days: u64, bytes: usize) -> CaptureId {
        self.add(seq, age_days, CaptureKind::Screenshot, bytes)
    }

    fn recent(&mut self, after: u64, age_days: u64) -> Vec<CaptureId> {
        (1..=KEEP_NEWEST)
            .map(|offset| self.shot(after + offset as u64, age_days, 0))
            .collect()
    }

    fn exists(&self, id: CaptureId) -> bool {
        folder(&self.root, id).exists()
    }

    fn state(&self) -> journal::Replayed {
        journal::replay(&fs::read_to_string(self.root.join("journal.txt")).unwrap())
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

fn sweep(root: &Path, limits: Limits, space: &dyn FreeSpace) -> Report {
    clean(root, limits, NOW, space, || false).unwrap()
}

#[test]
fn planner_and_executor_apply_all_limits_with_library_protections() {
    let mut lib = Library::new("retention-policy");
    let expired = lib.shot(1, 95, 6);
    let unused = lib.shot(2, 2, 6);
    lib.record(Record::Used {
        id: unused,
        used: false,
        extra: vec![],
    });
    let oldest_for_size = lib.shot(3, 60, 20);
    let fits = lib.shot(4, 30, 6);
    let starred = lib.shot(5, 100, 40);
    lib.record(Record::Starred {
        id: starred,
        starred: true,
        extra: vec![],
    });
    let unfinished = lib.add(6, 100, CaptureKind::Recording, 40);
    let finishing = lib.add(7, 100, CaptureKind::Recording, 40);
    lib.record(Record::Finished {
        id: finishing,
        duration_ms: 1,
        bytes: 40,
        extra: vec![],
    });
    fs::create_dir(lib.root.join("tmp")).unwrap();
    fs::write(
        lib.root.join("tmp").join(format!("{finishing}.recording")),
        "",
    )
    .unwrap();
    let recent = lib.recent(7, 100);
    let mut limits = AGE;
    limits.max_bytes = 126;
    let report = sweep(&lib.root, limits, &PLENTY);
    assert_eq!(report.completed, 3);
    assert!(!report.stopped);
    for id in [expired, unused, oldest_for_size] {
        assert!(!lib.exists(id));
        assert!(lib.state().get(id).is_none());
    }
    for id in [fits, starred, unfinished, finishing]
        .into_iter()
        .chain(recent)
    {
        assert!(lib.exists(id));
    }
}

#[test]
fn damaged_star_is_protected_and_torn_journal_tail_is_repaired_on_append() {
    let mut lib = Library::new("retention-damage");
    let damaged = lib.shot(1, 100, 1);
    let old = lib.shot(2, 100, 1);
    lib.recent(2, 0);
    writeln!(lib.journal, "starred\t{damaged}\t1\tbad").unwrap();
    write!(lib.journal, "trailing garbage").unwrap();
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!(report.completed, 1);
    assert!(lib.exists(damaged));
    assert!(!lib.exists(old));
    let state = lib.state();
    assert!(state.get(old).is_none());
    assert_eq!(state.damaged, 2);
    assert!(state.retention_pending.is_empty());
}

#[test]
fn low_disk_uses_the_start_guard_and_keeps_the_normal_exclusions() {
    let mut lib = Library::new("retention-low-space");
    let old = lib.shot(1, 10, 8);
    let starred = lib.shot(2, 11, 30);
    lib.record(Record::Starred {
        id: starred,
        starred: true,
        extra: vec![],
    });
    let young = lib.shot(3, 0, 20);
    lib.recent(3, 0);

    assert_eq!(sweep(&lib.root, AGE, &Space(START_FREE_BYTES)).completed, 0);
    let active = protect(&lib.root).unwrap();
    assert!(sweep(&lib.root, AGE, &Space(START_FREE_BYTES - 5)).stopped);
    assert!(lib.exists(old));
    drop(active);

    let report = sweep(&lib.root, AGE, &Space(START_FREE_BYTES - 5));
    assert!(report.low_disk);
    assert_eq!(report.completed, 1);
    assert!(!lib.exists(old));
    assert!(lib.exists(starred));
    assert!(lib.exists(young));
}

#[test]
fn an_active_take_lease_stops_cleanup_even_without_the_app_role_guard() {
    let mut lib = Library::new("retention-recording");
    let old = lib.shot(1, 100, 8);
    lib.recent(1, 0);
    let started = crate::start_recording(
        &lib.root,
        &crate::RecordingStart {
            time_ms: NOW,
            fields: mdcap_model::names::Fields {
                year: 2026,
                month: 12,
                day: 4,
                ..Default::default()
            },
            region: mdcap_model::geom::Rect::new(0, 0, 1, 1),
            source: "test",
            extra_meta: "",
        },
    )
    .unwrap();
    assert!(sweep(&lib.root, AGE, &Space(0)).stopped);
    assert!(lib.exists(old));
    started.release();
    assert_eq!(sweep(&lib.root, AGE, &PLENTY).completed, 1);
}

#[test]
fn a_capture_start_during_inventory_supersedes_the_snapshot() {
    struct Gate<'a> {
        entered: &'a Barrier,
        proceed: &'a Barrier,
    }
    impl FreeSpace for Gate<'_> {
        fn free_bytes(&self, _: &Path) -> io::Result<u64> {
            self.entered.wait();
            self.proceed.wait();
            Ok(u64::MAX)
        }
    }
    let mut lib = Library::new("retention-capture-race");
    let old = lib.shot(1, 100, 1);
    lib.recent(1, 0);
    let entered = Barrier::new(2);
    let proceed = Barrier::new(2);
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            sweep(
                &lib.root,
                AGE,
                &Gate {
                    entered: &entered,
                    proceed: &proceed,
                },
            )
        });
        entered.wait();
        let shot = crate::Shot {
            time_ms: NOW,
            fields: mdcap_model::names::Fields {
                year: 2026,
                month: 12,
                day: 4,
                ..Default::default()
            },
            bounds: mdcap_model::geom::Rect::new(0, 0, 1, 1),
            pointer: None,
            cursor: None,
            displays: "",
            coverage: &[],
        };
        let stored = crate::store_fast(&lib.root, &shot, &[0]).map(|stored| stored.directory);
        proceed.wait();
        let stored = stored.unwrap();
        assert!(worker.join().unwrap().stopped);
        assert!(stored.join("original.png").is_file());
    });
    assert!(lib.exists(old));
    assert_eq!(sweep(&lib.root, AGE, &PLENTY).completed, 1);
}

#[test]
fn retention_crash_child() {
    let (Some(root), Ok(stage)) = (
        std::env::var_os("MDCAP_RETENTION_CRASH_ROOT"),
        std::env::var("MDCAP_RETENTION_CRASH_STEP"),
    ) else {
        return;
    };
    run(
        Path::new(&root),
        AGE,
        NOW,
        &PLENTY,
        &Control {
            end: Instant::now() + RUN_TIME,
            max: MAX_CAPTURES,
            cancelled: &|| false,
            checkpoint: &|step| {
                if format!("{step:?}") == stage {
                    std::process::exit(90);
                }
                Ok(())
            },
        },
    )
    .unwrap();
    panic!("checkpoint {stage} not reached");
}

#[test]
fn process_exit_at_every_deletion_step_replays_idempotently() {
    for stage in [
        Step::BeforeIntent,
        Step::Intent,
        Step::File,
        Step::Directory,
        Step::Flushed,
        Step::Complete,
    ] {
        let mut lib = Library::new("retention-crash");
        let id = lib.shot(1, 100, 1);
        fs::write(folder(&lib.root, id).join("another"), b"pixels").unwrap();
        lib.recent(1, 0);
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "retention::tests::retention_crash_child"])
            .env("MDCAP_RETENTION_CRASH_ROOT", &lib.root)
            .env("MDCAP_RETENTION_CRASH_STEP", format!("{stage:?}"))
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(90), "{stage:?}: {result:?}");
        let replay = lib.state();
        assert_eq!(replay.get(id).is_some(), stage == Step::BeforeIntent);
        let pending = matches!(
            stage,
            Step::Intent | Step::File | Step::Directory | Step::Flushed
        );
        assert_eq!(replay.retention_pending.contains_key(&id), pending);
        let compact = journal::replay(&journal::compact(&replay));
        assert_eq!(compact.retention_pending, replay.retention_pending);
        if stage == Step::File {
            assert_eq!(fs::read_dir(folder(&lib.root, id)).unwrap().count(), 1);
        }
        sweep(&lib.root, AGE, &PLENTY);
        assert!(!lib.exists(id));
        assert!(lib.state().retention_pending.is_empty());
        assert_eq!(sweep(&lib.root, AGE, &PLENTY).completed, 0);
    }
}

#[test]
fn cancelled_after_intent_leaves_a_resumable_deletion() {
    let mut lib = Library::new("retention-cancel");
    let id = lib.shot(1, 100, 1);
    lib.recent(1, 0);
    let cancelled = Cell::new(false);
    let pass = run(
        &lib.root,
        AGE,
        NOW,
        &PLENTY,
        &Control {
            end: Instant::now() + RUN_TIME,
            max: MAX_CAPTURES,
            cancelled: &|| cancelled.get(),
            checkpoint: &|step| {
                if step == Step::Intent {
                    cancelled.set(true);
                }
                Ok(())
            },
        },
    )
    .unwrap();
    assert!(pass.stopped && lib.exists(id));
    assert_eq!(sweep(&lib.root, Limits::default(), &PLENTY).completed, 1);
    assert!(!lib.exists(id));
}

#[test]
fn a_waiting_capture_gets_priority_between_intent_and_file_removal() {
    let mut lib = Library::new("retention-waiting-capture");
    let id = lib.shot(1, 100, 1);
    lib.recent(1, 0);
    let request = lock_file(&lib.root.join(REQUEST)).unwrap();
    let pass = run(
        &lib.root,
        AGE,
        NOW,
        &PLENTY,
        &Control {
            end: Instant::now() + RUN_TIME,
            max: MAX_CAPTURES,
            cancelled: &|| false,
            checkpoint: &|step| {
                if step == Step::Intent {
                    request.lock_shared()?;
                }
                Ok(())
            },
        },
    )
    .unwrap();
    assert!(pass.stopped && folder(&lib.root, id).join("data").exists());
    assert!(lib.state().retention_pending.contains_key(&id));
    drop(request);
    assert_eq!(sweep(&lib.root, AGE, &PLENTY).completed, 1);
}

fn junction(link: &Path, target: &Path) {
    let result = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command",
            "New-Item -ItemType Junction -Path $env:MDCAP_TEST_LINK -Target $env:MDCAP_TEST_DEST -ErrorAction Stop | Out-Null"])
        .env("MDCAP_TEST_LINK", link)
        .env("MDCAP_TEST_DEST", target)
        .output().unwrap();
    assert!(result.status.success(), "{result:?}");
}

#[test]
fn junctions_at_any_capture_level_and_external_copies_survive() {
    let mut lib = Library::new("retention-links");
    let external = Library::new("retention-external");
    let original = external.root.join("outside.png");
    fs::write(&original, b"external file").unwrap();

    let leaf = lib.shot(1, 100, 1);
    fs::remove_dir_all(folder(&lib.root, leaf)).unwrap();
    junction(&folder(&lib.root, leaf), &external.root);

    let nested = lib.shot(2, 100, 1);
    junction(&folder(&lib.root, nested).join("subdir"), &external.root);

    let day = lib.shot(3, 100, 1);
    let outside_folder = external.root.join(format!("140213-{day}"));
    fs::create_dir(&outside_folder).unwrap();
    fs::write(outside_folder.join("data"), b"outside").unwrap();
    fs::remove_dir_all(folder(&lib.root, day)).unwrap();
    junction(&lib.root.join("2026").join("12").join("05"), &external.root);

    let ordinary = lib.shot(4, 100, 1);
    lib.record(Record::Exported {
        id: ordinary,
        path: original.to_string_lossy().into_owned(),
        extra: vec![],
    });
    lib.recent(4, 0);
    assert_eq!(sweep(&lib.root, AGE, &PLENTY).completed, 1);
    assert!(!lib.exists(ordinary));
    assert!(lib.exists(leaf));
    assert!(lib.exists(nested));
    assert_eq!(fs::read(outside_folder.join("data")).unwrap(), b"outside");
    assert_eq!(fs::read(&original).unwrap(), b"external file");
}

#[test]
fn files_linked_from_outside_keep_their_external_names_and_contents() {
    let mut lib = Library::new("retention-file-links");
    let external = Library::new("retention-file-links-target");
    let original = external.root.join("outside.png");
    fs::write(&original, b"outside").unwrap();
    let hardlink = lib.shot(1, 100, 1);
    fs::hard_link(&original, folder(&lib.root, hardlink).join("hardlink.png")).unwrap();
    let symlink = lib.shot(2, 100, 1);
    let link = folder(&lib.root, symlink).join("symlink.png");
    let linked = match std::os::windows::fs::symlink_file(&original, &link) {
        Ok(()) => true,
        Err(error) if error.raw_os_error() == Some(1314) => {
            // Windows can reserve symlink creation for administrators. The junction
            // tests exercise reparse points on hosts with that restriction.
            eprintln!("File symlink creation is unavailable: {error}");
            false
        }
        Err(error) => panic!("{error}"),
    };
    lib.recent(2, 0);
    assert_eq!(
        sweep(&lib.root, AGE, &PLENTY).completed,
        if linked { 1 } else { 2 }
    );
    assert!(!lib.exists(hardlink));
    assert_eq!(lib.exists(symlink), linked);
    assert_eq!(fs::read(original).unwrap(), b"outside");
}

#[test]
fn a_pinned_ancestor_cannot_be_swapped_between_intent_and_removal() {
    let mut lib = Library::new("retention-rename-race");
    let id = lib.shot(1, 100, 1);
    lib.recent(1, 0);
    let path = folder(&lib.root, id);
    let day = path.parent().unwrap();
    let attempts = Cell::new(0);
    let pass = run(
        &lib.root,
        AGE,
        NOW,
        &PLENTY,
        &Control {
            end: Instant::now() + RUN_TIME,
            max: MAX_CAPTURES,
            cancelled: &|| false,
            checkpoint: &|step| {
                if step == Step::Intent {
                    assert!(fs::rename(day, lib.root.join("elsewhere")).is_err());
                    assert!(fs::rename(&path, lib.root.join("new-name")).is_err());
                    attempts.set(attempts.get() + 1);
                }
                Ok(())
            },
        },
    )
    .unwrap();
    assert_eq!(attempts.get(), 1);
    assert_eq!(pass.completed, 1);
    assert!(!lib.exists(id));
}

#[test]
fn replay_rejects_a_replaced_directory_and_escaping_intent() {
    let mut lib = Library::new("retention-replaced");
    let external = Library::new("retention-replay-external");
    let id = lib.shot(1, 100, 1);
    let other = lib.shot(2, 100, 1);
    lib.recent(2, 0);
    let path = folder(&lib.root, id);
    let identity = named_identity(&pin_directory(&path).unwrap()).unwrap();
    lib.record(
        Intent {
            id,
            path: path.strip_prefix(&lib.root).unwrap().into(),
            identity: None,
        }
        .record(identity),
    );
    fs::rename(&path, lib.root.join("moved")).unwrap();
    junction(&path, &external.root);
    lib.record(
        Intent {
            id: other,
            path: PathBuf::from("../outside"),
            identity: None,
        }
        .record(identity),
    );

    assert_eq!(sweep(&lib.root, AGE, &PLENTY).completed, 0);
    assert!(lib.root.join("moved").join("data").exists());
    assert!(external.root.join("journal.txt").exists());
    assert!(lib.exists(other));
}

#[test]
fn ten_thousand_captures_respect_count_and_time_budgets() {
    let mut lib = Library::new("retention-10k");
    for seq in 1..=10_000 {
        lib.shot(seq, 100, 1);
    }
    let started = Instant::now();
    let report = sweep(&lib.root, AGE, &PLENTY);
    let elapsed = started.elapsed();
    assert_eq!(
        report.completed, MAX_CAPTURES,
        "{report:?} after {elapsed:?}"
    );
    assert!(
        report.stopped && elapsed < RUN_TIME + Duration::from_secs(1),
        "{elapsed:?}"
    );
    let bounded = run(
        &lib.root,
        AGE,
        NOW,
        &PLENTY,
        &Control {
            end: Instant::now() + Duration::from_millis(10),
            max: MAX_CAPTURES,
            cancelled: &|| false,
            checkpoint: &|_| Ok(()),
        },
    )
    .unwrap();
    assert!(bounded.stopped);
    assert_eq!(bounded.completed, 0);
}
