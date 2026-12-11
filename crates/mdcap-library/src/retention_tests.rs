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
        write_state(
            &root.join(CLOCK),
            &Clock {
                wall: NOW,
                uptime: uptime(),
            },
        )
        .unwrap();
        Self { root }
    }

    fn record(&mut self, record: Record) {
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

    fn add(&mut self, seq: u64, age_days: u64, kind: CaptureKind, bytes: usize) -> CaptureId {
        let id = CaptureId::new(1, seq);
        self.record(Record::Created {
            id,
            time_ms: NOW - age_days * DAY_MS,
            kind: kind.clone(),
            width: 1,
            height: 1,
            app: String::new(),
            title: String::new(),
            taken: String::new(),
            extra: vec![],
        });
        let path = folder(&self.root, id);
        fs::create_dir_all(&path).unwrap();
        let primary = if kind == CaptureKind::Recording {
            crate::CLIP_FILE
        } else {
            "original.png"
        };
        fs::write(path.join(primary), vec![0; bytes]).unwrap();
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
    let expired = lib.shot(1, 95, 8192);
    let unused = lib.shot(2, 2, 8192);
    lib.record(Record::Used {
        id: unused,
        used: false,
        extra: vec![journal::EXPLICIT_UNUSED.into()],
    });
    let oldest_for_size = lib.shot(3, 60, 16384);
    let fits = lib.shot(4, 30, 8192);
    let starred = lib.shot(5, 100, 16384);
    lib.record(Record::Starred {
        id: starred,
        starred: true,
        extra: vec![],
    });
    let unfinished = lib.add(6, 100, CaptureKind::Recording, 16384);
    let finishing = lib.add(7, 100, CaptureKind::Recording, 16384);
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
    limits.max_bytes = 57_344;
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
fn any_damaged_line_blocks_every_deletion_until_repair() {
    let mut lib = Library::new("retention-damage");
    let damaged = lib.shot(1, 100, 1);
    let old = lib.shot(2, 100, 1);
    lib.recent(2, 0);
    let good = fs::read(lib.root.join("journal.txt")).unwrap();
    let line = journal::encode(&Record::Starred {
        id: damaged,
        starred: true,
        extra: vec![],
    });
    lib.append(line.replace(&damaged.to_text(), &old.to_text()).as_bytes());
    lib.append(b"deleted\torn");
    let contaminated = fs::read(lib.root.join("journal.txt")).unwrap();
    let error = clean(&lib.root, AGE, NOW, &PLENTY, || false).unwrap_err();
    assert!(error.to_string().contains("library needs repair"));
    assert!(lib.exists(damaged) && lib.exists(old));
    assert_eq!(
        fs::read(lib.root.join("journal.txt")).unwrap(),
        contaminated
    );
    fs::write(lib.root.join("journal.txt"), good).unwrap();
    assert_eq!(sweep(&lib.root, AGE, &PLENTY).completed, 2);
}

#[test]
fn low_disk_uses_the_start_guard_and_keeps_the_normal_exclusions() {
    let mut lib = Library::new("retention-low-space");
    let old = lib.shot(1, 10, 8192);
    let starred = lib.shot(2, 11, 8192);
    lib.record(Record::Starred {
        id: starred,
        starred: true,
        extra: vec![],
    });
    let young = lib.shot(3, 0, 8192);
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
        fs::write(folder(&lib.root, id).join("pointer.png"), b"pixels").unwrap();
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
    assert!(pass.stopped && folder(&lib.root, id).join("original.png").exists());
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
    fs::write(outside_folder.join("original.png"), b"outside").unwrap();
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
    assert_eq!(
        fs::read(outside_folder.join("original.png")).unwrap(),
        b"outside"
    );
    assert_eq!(fs::read(&original).unwrap(), b"external file");
}

#[test]
fn a_shared_allocation_cannot_trigger_size_cleanup() {
    let mut lib = Library::new("retention-hardlink");
    let external = Library::new("retention-hardlink-target");
    let external_file = external.root.join("outside.png");
    fs::write(&external_file, vec![0; 131072]).unwrap();
    let old = lib.shot(1, 10, 8192);
    let linked = lib.shot(2, 10, 1);
    let path = folder(&lib.root, linked).join("original.png");
    fs::remove_file(&path).unwrap();
    fs::hard_link(&external_file, &path).unwrap();
    lib.recent(2, 0);
    let report = sweep(&lib.root, Limits::new(0, 16384, 0, DAY_MS), &PLENTY);
    assert_eq!(report.completed, 0, "{report:?}");
    assert_eq!(report.skipped, 1);
    assert!(lib.exists(old) && lib.exists(linked));
    assert_eq!(fs::metadata(external_file).unwrap().len(), 131072);
}

#[test]
fn file_symlinks_are_refused_in_the_symlink_capable_lane() {
    if std::env::var_os("MDCAP_TEST_SYMLINKS").is_none() {
        return;
    }
    let mut lib = Library::new("retention-symlink");
    let external = Library::new("retention-symlink-target");
    let original = external.root.join("outside.png");
    fs::write(&original, b"outside").unwrap();
    let id = lib.shot(1, 100, 1);
    let link = folder(&lib.root, id).join("pointer.png");
    std::os::windows::fs::symlink_file(&original, &link)
        .expect("MDCAP_TEST_SYMLINKS requires symlink creation privileges");
    lib.recent(1, 0);
    assert_eq!(sweep(&lib.root, AGE, &PLENTY).skipped, 1);
    assert!(link.is_symlink());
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

fn leave_pending(lib: &Library, check: impl Fn(Step)) {
    let cancel = Cell::new(false);
    let pass = run(
        &lib.root,
        AGE,
        NOW,
        &PLENTY,
        &Control {
            end: Instant::now() + RUN_TIME,
            max: MAX_CAPTURES,
            cancelled: &|| cancel.get(),
            checkpoint: &|step| {
                check(step);
                if step == Step::Intent {
                    cancel.set(true);
                }
                Ok(())
            },
        },
    )
    .unwrap();
    assert!(pass.stopped);
}

#[test]
fn replay_refuses_a_replaced_ordinary_directory_and_replaced_original() {
    for replace_directory in [false, true] {
        let mut lib = Library::new("retention-replaced");
        let id = lib.shot(1, 100, 1);
        let path = folder(&lib.root, id);
        fs::write(path.join("pointer.png"), b"original pointer").unwrap();
        lib.recent(1, 0);
        leave_pending(&lib, |_| {});
        if replace_directory {
            fs::rename(&path, lib.root.join("moved")).unwrap();
            fs::create_dir(&path).unwrap();
        } else {
            fs::rename(
                path.join("original.png"),
                lib.root.join("moved-original.png"),
            )
            .unwrap();
        }
        fs::write(path.join("original.png"), b"user replacement").unwrap();
        let report = sweep(&lib.root, AGE, &PLENTY);
        assert_eq!(report.completed, 0, "{report:?}");
        assert_eq!(report.skipped, 1);
        assert!(lib.state().retention_pending.contains_key(&id));
        assert_eq!(
            fs::read(path.join("original.png")).unwrap(),
            b"user replacement"
        );
        if !replace_directory {
            assert_eq!(
                fs::read(path.join("pointer.png")).unwrap(),
                b"original pointer"
            );
        }
    }
}

#[test]
fn root_is_pinned_and_an_ordinary_ancestor_swap_before_prepare_is_refused() {
    let mut lib = Library::new("retention-preparation-race");
    let id = lib.shot(1, 100, 1);
    lib.recent(1, 0);
    let path = folder(&lib.root, id);
    let day = path.parent().unwrap();
    let moved = lib.root.join("moved-day");
    let report = run(
        &lib.root,
        AGE,
        NOW,
        &PLENTY,
        &Control {
            end: Instant::now() + RUN_TIME,
            max: MAX_CAPTURES,
            cancelled: &|| false,
            checkpoint: &|step| {
                if step == Step::BeforePrepare {
                    assert!(fs::rename(&lib.root, lib.root.with_extension("swapped")).is_err());
                    fs::rename(day, &moved).unwrap();
                    fs::create_dir_all(&path).unwrap();
                    fs::write(path.join("original.png"), b"user replacement").unwrap();
                }
                Ok(())
            },
        },
    )
    .unwrap();
    assert_eq!(report.completed, 0, "{report:?}");
    assert_eq!(report.skipped, 1);
    assert_eq!(
        fs::read(path.join("original.png")).unwrap(),
        b"user replacement"
    );
    assert!(
        lib.root
            .join("moved-day")
            .join(path.file_name().unwrap())
            .join("original.png")
            .is_file()
    );
    assert!(lib.state().get(id).is_some());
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

#[test]
fn a_user_file_and_a_read_only_member_each_keep_the_entire_capture() {
    let mut lib = Library::new("retention-unexpected");
    let unexpected = lib.shot(1, 100, 8192);
    let readonly_id = lib.shot(2, 100, 8192);
    let ordinary = lib.shot(3, 100, 8192);
    fs::write(
        folder(&lib.root, unexpected).join("notes.txt"),
        b"user data",
    )
    .unwrap();
    let readonly = folder(&lib.root, readonly_id).join("original.png");
    let original_permissions = fs::metadata(&readonly).unwrap().permissions();
    let mut permissions = original_permissions.clone();
    permissions.set_readonly(true);
    fs::set_permissions(&readonly, permissions).unwrap();
    fs::write(folder(&lib.root, ordinary).join("PoInTeR.PnG"), b"allowed").unwrap();
    lib.recent(3, 0);
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!((report.completed, report.skipped), (1, 2), "{report:?}");
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.contains("notes.txt"))
    );
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.contains("read-only"))
    );
    assert!(lib.state().get(unexpected).is_some() && lib.state().get(readonly_id).is_some());
    fs::set_permissions(readonly, original_permissions).unwrap();
}

#[test]
fn copy_then_crash_before_final_journal_uses_the_general_lifetime() {
    let mut lib = Library::new("retention-copy-crash");
    let clipboard = Library::new("retention-clipboard-fixture");
    let interrupted = lib.shot(1, 2, 8192);
    let recovered = lib.shot(2, 2, 8192);
    let cancelled = lib.shot(3, 2, 8192);
    for id in [interrupted, recovered, cancelled] {
        lib.record(Record::Used {
            id,
            used: false,
            extra: vec![],
        });
    }
    fs::write(clipboard.root.join("published.png"), b"already delivered").unwrap();
    // No final journal record was written for the delivered screenshot.
    lib.record(Record::Used {
        id: cancelled,
        used: false,
        extra: vec![journal::EXPLICIT_UNUSED.into()],
    });
    lib.recent(3, 0);
    assert_eq!(sweep(&lib.root, AGE, &PLENTY).completed, 1);
    assert!(lib.exists(interrupted) && lib.exists(recovered));
    assert!(!lib.exists(cancelled));
    assert_eq!(
        fs::read(clipboard.root.join("published.png")).unwrap(),
        b"already delivered"
    );
}

#[test]
fn a_hard_linked_journal_is_refused_before_any_append() {
    let mut lib = Library::new("retention-shared-journal");
    let alias = Library::new("retention-shared-journal-other");
    let id = lib.shot(1, 100, 8192);
    lib.recent(1, 0);
    let source = lib.root.join("journal.txt");
    let target = alias.root.join("journal.txt");
    let original = fs::read(&source).unwrap();
    fs::remove_file(&target).unwrap();
    fs::hard_link(&source, &target).unwrap();
    let err = clean(&lib.root, AGE, NOW, &PLENTY, || false).unwrap_err();
    assert!(err.to_string().contains("journal ownership"));
    assert!(lib.exists(id));
    assert_eq!(fs::read(target).unwrap(), original);
}

#[test]
fn recovery_offer_is_protected_until_acknowledged_even_with_mixed_case() {
    let mut lib = Library::new("retention-offer");
    let id = lib.add(1, 100, CaptureKind::Recording, 8192);
    lib.record(Record::Finished {
        id,
        duration_ms: 1,
        bytes: 8192,
        extra: vec![],
    });
    lib.recent(1, 0);
    let offer = crate::recovery::offer_path(&lib.root, id);
    fs::create_dir_all(offer.parent().unwrap()).unwrap();
    fs::write(
        offer.with_extension(crate::recovery::OFFER_EXTENSION.to_ascii_uppercase()),
        b"",
    )
    .unwrap();
    assert_eq!(sweep(&lib.root, AGE, &PLENTY).completed, 0);
    assert!(lib.exists(id));
    crate::acknowledge_recovery_offers(&lib.root, &[id]).unwrap();
    assert_eq!(sweep(&lib.root, AGE, &PLENTY).completed, 1);
}

#[test]
fn clock_jump_defers_age_and_size_uses_the_capture_ids_time_floor() {
    let mut lib = Library::new("retention-clock-jump");
    let old = lib.shot(1, 100, 8192);
    let id = CaptureId::new(NOW, 0);
    lib.record(Record::Created {
        id,
        time_ms: NOW - 100 * DAY_MS,
        kind: CaptureKind::Screenshot,
        width: 1,
        height: 1,
        app: String::new(),
        title: String::new(),
        taken: String::new(),
        extra: vec![],
    });
    fs::create_dir_all(folder(&lib.root, id)).unwrap();
    fs::write(folder(&lib.root, id).join("original.png"), vec![0; 8192]).unwrap();
    for seq in 1..=KEEP_NEWEST as u64 {
        let recent = CaptureId::new(NOW, seq);
        lib.record(Record::Created {
            id: recent,
            time_ms: NOW,
            kind: CaptureKind::Screenshot,
            width: 1,
            height: 1,
            app: String::new(),
            title: String::new(),
            taken: String::new(),
            extra: vec![],
        });
    }
    for _ in 0..2 {
        let report = clean(&lib.root, AGE, NOW + 100 * DAY_MS, &PLENTY, || false).unwrap();
        assert_eq!(report.completed, 0);
        assert!(report.deferred.unwrap().contains("clock"));
    }
    let report = clean(
        &lib.root,
        Limits::new(90, 1, 1, DAY_MS),
        NOW + 100 * DAY_MS,
        &PLENTY,
        || false,
    )
    .unwrap();
    assert_eq!(report.completed, 1, "{report:?}");
    assert!(!lib.exists(old));
    assert!(lib.exists(id));
}

#[test]
fn sparse_allocation_cannot_trigger_unnecessary_size_cleanup() {
    let mut lib = Library::new("retention-sparse");
    let old = lib.shot(1, 10, 8192);
    let id = lib.shot(2, 10, 0);
    let sparse = folder(&lib.root, id).join("original.png");
    let command = Command::new("fsutil")
        .args(["sparse", "setflag"])
        .arg(&sparse)
        .output()
        .unwrap();
    assert!(command.status.success(), "{command:?}");
    OpenOptions::new()
        .write(true)
        .open(&sparse)
        .unwrap()
        .set_len(1 << 30)
        .unwrap();
    lib.recent(2, 0);
    assert_eq!(
        sweep(&lib.root, Limits::new(0, 16384, 0, DAY_MS), &PLENTY).completed,
        0
    );
    assert!(lib.exists(old) && lib.exists(id));
}

#[test]
fn a_partial_deletion_is_reported_and_unrelated_captures_still_progress() {
    let mut lib = Library::new("retention-partial");
    let partial = lib.shot(1, 110, 8192);
    fs::write(folder(&lib.root, partial).join("pointer.png"), b"fixture").unwrap();
    let later = lib.shot(2, 100, 8192);
    lib.recent(2, 0);
    let fail_once = Cell::new(true);
    let report = run(
        &lib.root,
        AGE,
        NOW,
        &PLENTY,
        &Control {
            end: Instant::now() + RUN_TIME,
            max: MAX_CAPTURES,
            cancelled: &|| false,
            checkpoint: &|step| {
                if step == Step::File && fail_once.replace(false) {
                    return Err(io::Error::other("injected disposition failure"));
                }
                Ok(())
            },
        },
    )
    .unwrap();
    assert_eq!((report.completed, report.skipped), (1, 1), "{report:?}");
    assert!(lib.state().retention_pending.contains_key(&partial));
    assert!(!lib.exists(later));
    assert_eq!(sweep(&lib.root, AGE, &PLENTY).completed, 1);
}

#[test]
fn large_journal_resumes_validation_before_replaying_a_pending_intent() {
    let mut lib = Library::new("retention-large-journal");
    let pending = lib.shot(1, 100, 8192);
    let recent = lib.recent(1, 0)[0];
    leave_pending(&lib, |_| {});
    let line = journal::encode(&Record::Used {
        id: recent,
        used: true,
        extra: vec!["x".repeat(840_000)],
    });
    let mut file = OpenOptions::new()
        .append(true)
        .open(lib.root.join("journal.txt"))
        .unwrap();
    for _ in 0..42 {
        file.write_all(line.as_bytes()).unwrap();
    }
    assert!(file.metadata().unwrap().len() > 32 * 1024 * 1024);
    drop(file);

    let lines = Cell::new(0);
    let report = run(
        &lib.root,
        AGE,
        NOW,
        &PLENTY,
        &Control {
            end: Instant::now() + RUN_TIME,
            max: MAX_CAPTURES,
            cancelled: &|| lines.get() == 15,
            checkpoint: &|step| {
                if step == Step::ScanLine {
                    lines.set(lines.get() + 1);
                }
                Ok(())
            },
        },
    )
    .unwrap();
    assert_eq!(report.completed, 0);
    assert!(report.stopped && lib.exists(pending));

    let next = Cell::new(0);
    let report = run(
        &lib.root,
        AGE,
        NOW,
        &PLENTY,
        &Control {
            end: Instant::now() + RUN_TIME,
            max: MAX_CAPTURES,
            cancelled: &|| false,
            checkpoint: &|step| {
                if step == Step::ScanLine {
                    next.set(next.get() + 1);
                }
                Ok(())
            },
        },
    )
    .unwrap();
    assert!(
        next.get() < 42,
        "journal validation restarted from the beginning"
    );
    assert_eq!(report.completed, 1, "{report:?}");
    assert!(!lib.exists(pending));
}

#[test]
fn inventory_continues_from_its_saved_frontier() {
    let mut lib = Library::new("retention-inventory-resume");
    let old = lib.shot(1, 100, 8192);
    lib.recent(1, 0);
    let folders = Cell::new(0);
    let pass = || {
        folders.set(0);
        run(
            &lib.root,
            AGE,
            NOW,
            &PLENTY,
            &Control {
                end: Instant::now() + RUN_TIME,
                max: MAX_CAPTURES,
                cancelled: &|| folders.get() == 2,
                checkpoint: &|step| {
                    if step == Step::ScanFolder {
                        folders.set(folders.get() + 1);
                    }
                    Ok(())
                },
            },
        )
        .unwrap()
    };
    for _ in 0..3 {
        assert!(pass().stopped);
        assert!(lib.exists(old));
    }
    assert_eq!(pass().completed, 1);
}

#[test]
fn a_role_lease_cannot_be_renamed_or_replaced() {
    let lib = Library::new("retention-lease-names");
    let active = protect(&lib.root).unwrap();
    for name in [ACTIVITY, REQUEST] {
        let path = lib.root.join(name);
        assert!(fs::rename(&path, lib.root.join("replaced")).is_err());
        assert!(fs::remove_file(&path).is_err());
    }
    drop(active);
    assert!(fs::rename(lib.root.join(ACTIVITY), lib.root.join("released")).is_ok());
}

#[test]
fn repairing_a_torn_completion_preserves_the_verified_intent() {
    let mut lib = Library::new("retention-repair-preserves-intents");
    let id = lib.shot(1, 100, 8192);
    lib.recent(1, 0);
    leave_pending(&lib, |_| {});
    let valid = fs::read(lib.root.join("journal.txt")).unwrap();
    lib.append(format!("deleted\t{id}\tretention-comp").as_bytes());
    let error = clean(&lib.root, AGE, NOW, &PLENTY, || false).unwrap_err();
    assert!(error.to_string().contains("library needs repair"));
    assert!(lib.exists(id));

    // Product Repair retains complete, verified records and drops the torn line.
    // Use that same verified prefix as a replacement to test replay in this branch.
    let replacement = lib.root.join("repaired-journal");
    fs::write(&replacement, valid).unwrap();
    crate::replace_file(&replacement, &lib.root.join("journal.txt")).unwrap();
    assert_eq!(sweep(&lib.root, AGE, &PLENTY).completed, 1);
    assert!(!lib.exists(id));
}

#[test]
fn an_old_checkpoint_cannot_hide_damage_in_the_prefix() {
    let mut lib = Library::new("retention-stale-checkpoint");
    let id = lib.shot(1, 100, 8192);
    lib.recent(1, 0);
    let lines = Cell::new(0);
    let report = run(
        &lib.root,
        AGE,
        NOW,
        &PLENTY,
        &Control {
            end: Instant::now() + RUN_TIME,
            max: MAX_CAPTURES,
            cancelled: &|| lines.get() == 3,
            checkpoint: &|step| {
                if step == Step::ScanLine {
                    lines.set(lines.get() + 1);
                }
                Ok(())
            },
        },
    )
    .unwrap();
    assert!(report.stopped);
    let path = lib.root.join("journal.txt");
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let mut text = fs::read(&path).unwrap();
    let header = journal::header();
    text[header.len() + 1] ^= 1;
    fs::write(&path, text).unwrap();
    OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(modified))
        .unwrap();
    let error = clean(&lib.root, AGE, NOW, &PLENTY, || false).unwrap_err();
    assert!(error.to_string().contains("library needs repair"));
    assert!(lib.exists(id));
}

#[test]
fn a_new_allowed_name_in_a_pending_directory_preserves_the_other_members() {
    let mut lib = Library::new("retention-new-member");
    let id = lib.shot(1, 100, 8192);
    lib.recent(1, 0);
    leave_pending(&lib, |_| {});
    let path = folder(&lib.root, id);
    fs::write(path.join("pointer.png"), b"introduced later").unwrap();
    let report = sweep(&lib.root, AGE, &PLENTY);
    assert_eq!((report.completed, report.skipped), (0, 1));
    assert!(path.join("original.png").is_file());
    assert_eq!(
        fs::read(path.join("pointer.png")).unwrap(),
        b"introduced later"
    );
}
