use super::*;
use mdcap_update::stage::RUNNER;
use std::{cell::RefCell, fs};

const SAMPLE: &str = include_str!("../../../mdcap-update/tests/samples/hub-0.5.0.txt");
const SHA: &str = "bae12f4720d5316feaad5af945958d3e047a48d8ddebe5c4cfb60802e2a63626";

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("mdcap-updater-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn version(text: &str) -> Version {
    Version::parse(text).unwrap()
}

/// A manifest of `version` whose Setup is `setup`, run with `silent`.
fn manifest(version: &str, setup: &[u8], silent: &str) -> String {
    SAMPLE
        .replace("0.5.0", version)
        .replace(SHA, &mdshared_app::update::sha256_hex(setup))
        .replace("9913923", &setup.len().to_string())
        .replace("/VERYSILENT /SUPPRESSMSGBOXES /NORESTART", silent)
}

fn newer(text: &str) -> Result<Answer, Failure> {
    mdcap_update::check::judge(
        SAMPLE.replace("0.5.0", text).into_bytes(),
        &version("0.5.0"),
    )
}

/// Answers every request with the same bytes.
struct Served(Vec<u8>);

impl Transport for Served {
    fn get(
        &self,
        _: &str,
        _: u64,
        _: Instant,
        out: &mut dyn std::io::Write,
        more: &mut dyn FnMut(u64) -> bool,
    ) -> Result<(), Failure> {
        out.write_all(&self.0).unwrap();
        if more(self.0.len() as u64) {
            Ok(())
        } else {
            Err(Failure::Cancelled)
        }
    }
}

#[test]
fn this_build_has_a_version() {
    assert_eq!(current().to_string(), env!("CARGO_PKG_VERSION"));
}

/// Runs one look with these answers; what it told the resident, and how often it waited.
fn look_with(stage: &Stage, answers: Vec<Result<Answer, Failure>>) -> (Vec<Event>, usize) {
    let answers = RefCell::new(answers);
    let mut said = Vec::new();
    let mut waits = 0;
    look(
        stage,
        &mut || answers.borrow_mut().remove(0),
        &mut || waits += 1,
        &mut |event| said.push(Event::decode(&event.encode()).unwrap()),
    );
    assert!(answers.borrow().is_empty());
    (said, waits)
}

#[test]
fn a_newer_release_is_announced_once_and_kept_for_the_window() {
    let dir = Scratch::new("look");
    let stage = Stage::new(&dir.0);
    let old = version("0.5.0");
    let (said, waits) = look_with(&stage, vec![newer("0.5.1")]);
    assert_eq!(said[0], Event::Newer("0.5.1".into()));
    assert_eq!(waits, 0);
    assert_eq!(stage.known(&old).unwrap().0.version, version("0.5.1"));
    // The next start: still on offer, and no second notice.
    let (said, _) = look_with(&stage, vec![newer("0.5.1")]);
    assert!(
        said.iter()
            .all(|event| matches!(event, Event::Diagnostic(_)))
    );
    let (said, _) = look_with(&stage, vec![newer("0.5.2")]);
    assert_eq!(said[0], Event::Newer("0.5.2".into()));
    // Taken back: no longer on offer.
    look_with(&stage, vec![Ok(Answer::Newest)]);
    assert!(stage.known(&old).is_none());
}

#[test]
fn a_failed_look_is_quiet_tries_once_more_and_keeps_what_was_known() {
    let dir = Scratch::new("quiet");
    let stage = Stage::new(&dir.0);
    look_with(&stage, vec![newer("0.5.1")]);
    let (said, waits) = look_with(&stage, vec![Err(Failure::Offline), Err(Failure::Offline)]);
    assert_eq!(waits, 1);
    assert!(matches!(said.as_slice(), [Event::Diagnostic(_)]));
    assert!(stage.known(&version("0.5.0")).is_some());
    let (said, waits) = look_with(&stage, vec![Err(Failure::Offline), newer("0.5.2")]);
    assert_eq!((said[0] == Event::Newer("0.5.2".into()), waits), (true, 1));
    // Trying a damaged manifest again at once helps nobody.
    for failure in [
        Failure::Damaged("line 3".into()),
        Failure::Status(404),
        Failure::Length,
    ] {
        let (said, waits) = look_with(&stage, vec![Err(failure)]);
        assert_eq!(waits, 0);
        assert!(matches!(said.as_slice(), [Event::Diagnostic(_)]));
    }
}

#[test]
fn only_the_installed_folder_is_updated() {
    let dir = Scratch::new("place");
    let (here, there) = (dir.0.join("here"), dir.0.join("there"));
    fs::create_dir_all(&here).unwrap();
    fs::create_dir_all(&there).unwrap();
    let program = here.join("mdcap-app.exe");
    let mut trailing = here.as_os_str().to_owned();
    trailing.push("\\");
    assert_eq!(
        place_of(Some(&program), Some(Path::new(&trailing))),
        Place::Installed
    );
    assert_eq!(
        place_of(Some(&program), Some(&dir.0.join("HERE"))),
        Place::Installed
    );
    assert_eq!(place_of(Some(&program), Some(&there)), Place::Portable);
    assert_eq!(
        place_of(Some(&program), Some(&dir.0.join("gone"))),
        Place::Portable
    );
    assert_eq!(place_of(Some(&program), None), Place::Portable);
    assert_eq!(place_of(None, Some(&here)), Place::Portable);
}

/// The whole way of a Setup, with Windows' own command processor in its place: downloaded,
/// checked, copied beside its runner, checked again and run with the manifest's arguments.
#[test]
fn a_checked_setup_runs_with_the_manifests_arguments_and_its_code_comes_back() {
    let dir = Scratch::new("run");
    let stage = Stage::new(&dir.0);
    let system = std::env::var_os("SystemRoot").unwrap();
    let setup = fs::read(Path::new(&system).join("System32").join("cmd.exe")).unwrap();
    let program = dir.0.join("mdcap-app.exe");
    fs::write(&program, "the program").unwrap();
    for code in [0, 7] {
        let text = manifest("99.0.0", &setup, &format!("/d /c exit {code}"));
        stage.remember(text.as_bytes()).unwrap();
        let (offer, _) = stage.known(&current()).unwrap();
        let mut seen = 0;
        let (prepared, lock) = prepare_in(
            &stage,
            &Served(setup.clone()),
            &offer,
            &program,
            &mut |done| {
                seen = done;
                true
            },
        )
        .unwrap();
        assert_eq!(seen, setup.len() as u64);
        assert!(prepared.runner.ends_with(RUNNER));
        // While this window holds it, nobody else updates.
        assert!(stage.lock().unwrap().is_none());
        drop(lock);
        let new = version("99.0.0");
        assert_eq!(
            install(&prepared.runner, &new, &current()),
            Ended::Code(code)
        );
        // Not the release that was asked for, or no longer a newer one.
        for (asked, now) in [("99.0.1", "0.5.0"), ("99.0.0", "99.0.0")] {
            assert!(matches!(
                install(&prepared.runner, &version(asked), &version(now)),
                Ended::NotRun(_)
            ));
        }
        // Another file in its place is not run.
        let path = beside(&prepared.runner).unwrap().0;
        fs::write(&path, vec![0; setup.len()]).unwrap();
        assert!(matches!(
            install(&prepared.runner, &new, &current()),
            Ended::NotRun(_)
        ));
    }
}

#[test]
fn a_release_that_changed_or_was_stopped_is_not_prepared() {
    let dir = Scratch::new("changed");
    let stage = Stage::new(&dir.0);
    let program = dir.0.join("mdcap-app.exe");
    fs::write(&program, "the program").unwrap();
    let setup = b"a setup".to_vec();
    stage
        .remember(manifest("99.0.0", &setup, "/S").as_bytes())
        .unwrap();
    let (offer, _) = stage.known(&current()).unwrap();
    let served = Served(setup.clone());
    assert_eq!(
        prepare_in(&stage, &served, &offer, &program, &mut |_| false).err(),
        Some(Failure::Cancelled)
    );
    stage
        .remember(manifest("99.0.1", &setup, "/S").as_bytes())
        .unwrap();
    assert!(prepare_in(&stage, &served, &offer, &program, &mut |_| true).is_err());
    let _held = stage.lock().unwrap().unwrap();
    let (offer, _) = stage.known(&current()).unwrap();
    assert!(prepare_in(&stage, &served, &offer, &program, &mut |_| true).is_err());
}

#[test]
fn the_runner_is_told_by_its_arguments() {
    let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
    let good = args(&[
        "update",
        "--setup",
        "--app",
        r"C:\App Folder",
        "--release",
        "0.5.1",
    ]);
    assert!(is_runner(&good));
    assert_eq!(
        runner_args(&good),
        Some((PathBuf::from(r"C:\App Folder"), version("0.5.1")))
    );
    for other in [
        args(&["update", "--check"]),
        args(&["ui", "--setup"]),
        args(&["update"]),
        args(&[]),
    ] {
        assert!(!is_runner(&other));
    }
    for bad in [
        args(&["update", "--setup"]),
        args(&[
            "update",
            "--setup",
            "--app",
            "relative",
            "--release",
            "0.5.1",
        ]),
        args(&["update", "--setup", "--app", r"C:\App", "--release", "new"]),
        args(&["update", "--setup", "--app", r"C:\App"]),
    ] {
        assert_eq!(runner_args(&bad), None);
        assert_eq!(runner(&bad), exit::BAD_ARGUMENTS);
    }
    assert_eq!(run(args(&["--setup"]).into_iter()), exit::BAD_ARGUMENTS);
    assert_eq!(run(args(&[]).into_iter()), exit::BAD_ARGUMENTS);
}
