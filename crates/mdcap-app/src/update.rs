//! The updater's processes: `mdcap-app update --check` and
//! `mdcap-update update --setup --app DIR --release X.Y.Z --manifest SHA256`.
//!
//! **`--check`** is started by the resident once after it has started, when the settings file
//! holds the user's decision to look for updates. It asks GitHub, keeps what it found for the
//! window, tells the resident about a version it has not announced before, and exits. A failure
//! is a line in the log and nothing on screen.
//!
//! **`--setup`** runs in a copy of this program under another name (`mdcap_update::stage::RUNNER`),
//! because Setup waits for every `mdcap.exe` and `mdcap-app.exe` to end before it replaces them.
//! It is started when the window has closed, waits until that process is gone, checks the
//! downloaded Setup once more, against the manifest the user's press was about, and holds it while
//! it runs, waits for it, keeps what became of it
//! and opens the window again, which says so. It never ends a process: mdcap is asked to quit by
//! Setup, as in any other installation, and refuses while a capture or recording is running.
//!
//! The window's side is in `ui/updates.rs`.

use std::{
    ffi::OsString,
    io::Write as _,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, TryLockError},
    time::{Duration, Instant},
};

use mdcap::sys::{
    child::{Priority, Process},
    single,
};
use mdcap_proto::{exit, update::CHECK_ARG, update::Event};
use mdcap_update::{
    Answer, Failure, Offer, Place, Stage, Transport, Version,
    check::{CHECK_LIMIT, within},
    http::{self, Http},
    managed_by_hub,
    setup::{Ended, Outcome},
    stage::{Lock, Prepared, beside, open_checked},
};

const SETUP_ARG: &str = "--setup";
const APP_ARG: &str = "--app";
const RELEASE_ARG: &str = "--release";
const MANIFEST_ARG: &str = "--manifest";
/// How long a check may take before it is given up on, whatever the system does.
const CHECK_END: Duration = CHECK_LIMIT.saturating_add(Duration::from_secs(10));
/// At sign-in the network is often not up yet: one more try, after this.
const SECOND_TRY: Duration = Duration::from_secs(30);
/// How long a download that was stopped may take to notice: it asks between two pieces, and
/// WinHTTP waits this long for one, and a few seconds more, as it rounds its limits up.
const DOWNLOAD_STOPS: Duration = http::STEP.saturating_add(Duration::from_secs(10));
/// How long the runner waits for the window's process to end. Setup itself waits 12 seconds more.
const WINDOW_ENDS: Duration = Duration::from_secs(60);
/// How long the runner waits for Setup.
const SETUP_ENDS: Duration = Duration::from_secs(20 * 60);
/// How long Setup's own restart of the tray may take to show.
const TRAY_STARTS: Duration = Duration::from_secs(5);

/// This build's version.
pub(crate) fn current() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("a package version is one")
}

pub(crate) fn local_app_data() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

/// Ask GitHub, within a hard limit.
pub(crate) fn ask() -> Result<Answer, Failure> {
    within(CHECK_END, || mdcap_update::check(&Http::new(), &current()))
}

/// Where Setup installed mdcap for this user, by its uninstall entry.
fn installed_folder() -> Option<PathBuf> {
    let key = format!(
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{}",
        mdcap_update::UNINSTALL
    );
    match mdcap::sys::registry::read(&key, "InstallLocation") {
        Ok(mdcap::takeover::Val::Sz(path)) if !path.is_empty() => Some(path.into()),
        _ => None,
    }
}

/// Whether two paths are the same folder on disk.
fn same_folder(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Whether this program runs from the folder Setup installed it to. Only that one can be
/// updated by Setup: a copy unpacked elsewhere would be left as it is beside a second one.
pub(crate) fn place() -> Place {
    let here = std::env::current_exe().ok();
    place_of(here.as_deref(), installed_folder().as_deref())
}

fn place_of(program: Option<&Path>, installed: Option<&Path>) -> Place {
    match (program.and_then(Path::parent), installed) {
        (Some(here), Some(installed)) if same_folder(here, installed) => Place::Installed,
        _ => Place::Portable,
    }
}

/// The `update` role.
pub(crate) fn run(args: impl Iterator<Item = OsString>) -> i32 {
    match args.collect::<Vec<_>>().as_slice() {
        [only] if only == CHECK_ARG => check_role(),
        _ => exit::BAD_ARGUMENTS,
    }
}

fn say(event: &Event) {
    let mut out = std::io::stdout().lock();
    let _ = out
        .write_all(event.encode().as_bytes())
        .and_then(|()| out.flush());
}

fn check_role() -> i32 {
    let Some(local) = local_app_data() else {
        return exit::FAILED;
    };
    // The decision is read here too: started by hand or by mistake, it still does nothing.
    let decided = mdcap_settings::Store::per_user()
        .and_then(|store| store.load())
        .is_ok_and(|loaded| loaded.check_updates_at_start() == Some(true));
    if !decided {
        say(&Event::Diagnostic(
            "Update check: not turned on in Settings".into(),
        ));
        return exit::OK;
    }
    if managed_by_hub(&local) {
        say(&Event::Diagnostic(
            "Update check: updates come through Hub".into(),
        ));
        return exit::OK;
    }
    let stage = Stage::new(&local);
    look(
        &stage,
        &mut ask,
        &mut || std::thread::sleep(SECOND_TRY),
        &mut say,
    );
    exit::OK
}

/// One look for a newer release: keep it, and announce it once.
fn look(
    stage: &Stage,
    ask: &mut dyn FnMut() -> Result<Answer, Failure>,
    wait: &mut dyn FnMut(),
    say: &mut dyn FnMut(&Event),
) {
    if let Ok(Some(lock)) = stage.lock() {
        stage.sweep(&lock);
    }
    let mut answer = ask();
    if matches!(&answer, Err(failure) if failure.passing()) {
        wait();
        answer = ask();
    }
    keep(stage, &answer);
    match answer {
        Ok(Answer::Newer(offer)) => {
            if !stage.announced(&offer.version) {
                say(&Event::Newer(offer.version.to_string()));
                if let Err(error) = stage.set_announced(&offer.version) {
                    say(&Event::Diagnostic(format!(
                        "Update check: the notice could not be noted: {error}"
                    )));
                }
            }
            say(&Event::Diagnostic(format!(
                "Update check: {} is available",
                offer.version
            )));
        }
        Ok(_) => say(&Event::Diagnostic("Update check: nothing newer".into())),
        Err(failure) => say(&Event::Diagnostic(format!(
            "Update check: {}",
            failure.detail()
        ))),
    }
}

/// Keep what a check found for the windows opened later. A failed check changes nothing.
pub(crate) fn keep(stage: &Stage, answer: &Result<Answer, Failure>) {
    match answer {
        // The window that asked has the offer whether or not this can be written.
        Ok(Answer::Newer(offer)) => {
            if let Err(error) = stage.remember(&offer.manifest) {
                eprintln!("The newer release could not be noted: {error}");
            }
        }
        Ok(_) => stage.forget(),
        Err(_) => {}
    }
}

const BUSY: &str = "mdcap is taking a capture or recording. Finish it, then try again";

/// Whether a capture or recording is running, as far as the resident knows. Setup asks again.
fn capturing() -> bool {
    single::editor_admission(None, 250) == single::Admission::Busy
}

/// Download and check the Setup of `offer`, for the window. `more` hears how much has come and
/// stops it with `false`.
pub(crate) fn prepare(
    offer: &Offer,
    more: &mut dyn FnMut(u64) -> bool,
) -> Result<(Prepared, Lock), Failure> {
    let local = local_app_data().ok_or_else(|| Failure::Local("LOCALAPPDATA is not set".into()))?;
    if managed_by_hub(&local) {
        return Err(Failure::Local("Updates come through Hub now".into()));
    }
    if capturing() {
        return Err(Failure::Local(BUSY.into()));
    }
    let program = std::env::current_exe()
        .map_err(|error| Failure::Local(format!("mdcap cannot find itself: {error}")))?;
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = turn(&TURN, DOWNLOAD_STOPS, more)?;
    let prepared = prepare_in(&Stage::new(&local), &Http::new(), offer, &program, more)?;
    if capturing() {
        return Err(Failure::Local(BUSY.into()));
    }
    Ok(prepared)
}

/// Wait for this window's own last download to end. Stopped while it waits for a piece, it goes
/// on holding the folder until the piece comes or its time is up.
fn turn<'a>(
    turn: &'a Mutex<()>,
    limit: Duration,
    more: &mut dyn FnMut(u64) -> bool,
) -> Result<MutexGuard<'a, ()>, Failure> {
    let until = Instant::now() + limit;
    loop {
        match turn.try_lock() {
            Ok(held) => return Ok(held),
            Err(TryLockError::Poisoned(held)) => return Ok(held.into_inner()),
            Err(TryLockError::WouldBlock) => {}
        }
        if !more(0) {
            return Err(Failure::Cancelled);
        }
        if Instant::now() >= until {
            return Err(Failure::Local(
                "The last download is still stopping. Try again in a moment".into(),
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn prepare_in(
    stage: &Stage,
    transport: &dyn Transport,
    offer: &Offer,
    program: &Path,
    more: &mut dyn FnMut(u64) -> bool,
) -> Result<(Prepared, Lock), Failure> {
    // A prepared Setup that was taken back, or the sweep of a page just opened, may be letting go.
    let lock = wait_for_lock(stage, Duration::from_secs(3))?.ok_or_else(|| {
        Failure::Local("mdcap is being updated from another window already".into())
    })?;
    let prepared = stage.prepare(&lock, transport, offer, program, more)?;
    Ok((prepared, lock))
}

fn wait_for_lock(stage: &Stage, limit: Duration) -> Result<Option<Lock>, Failure> {
    let until = Instant::now() + limit;
    loop {
        let lock = stage
            .lock()
            .map_err(|error| Failure::Local(format!("The update folder: {error}")))?;
        if lock.is_some() || Instant::now() >= until {
            return Ok(lock);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// What the closing window leaves to run. The lock is held until this process has ended, which
/// is what the runner waits for.
static NEXT: Mutex<Option<(Prepared, Lock)>> = Mutex::new(None);

fn next() -> MutexGuard<'static, Option<(Prepared, Lock)>> {
    NEXT.lock().unwrap_or_else(|error| error.into_inner())
}

/// Run this Setup once the window has closed, or (`None`) do not.
pub(crate) fn when_closed(prepared: Option<(Prepared, Lock)>) {
    *next() = prepared;
}

/// The window has closed with `status`: start what it left to run.
pub(crate) fn after_window(status: i32) -> i32 {
    if let Some((prepared, _)) = &*next() {
        let app = std::env::current_exe()
            .ok()
            .and_then(|program| program.parent().map(Path::to_owned))
            .unwrap_or_default();
        let started = hand_over(prepared, &app, |runner, args| {
            Process::start(runner, args, Priority::Normal, false).map(drop)
        });
        if let Err(ended) = started {
            tell(&prepared.version, ended, &app);
        }
    }
    status
}

/// Start the runner of `prepared` for the application in `app`; how it ended if that fails.
fn hand_over(
    prepared: &Prepared,
    app: &Path,
    start: impl FnOnce(&Path, &[String]) -> std::io::Result<()>,
) -> Result<(), Ended> {
    let args = [
        mdcap_proto::args::UPDATE.into(),
        SETUP_ARG.into(),
        APP_ARG.into(),
        app.to_string_lossy().into_owned(),
        RELEASE_ARG.into(),
        prepared.version.to_string(),
        MANIFEST_ARG.into(),
        prepared.approved.clone(),
    ];
    start(&prepared.runner, &args)
        .map_err(|error| Ended::NotRun(format!("The updater could not be started: {error}.")))
}

/// Keep what became of an installation for the window opened next.
fn keep_outcome(stage: &Stage, version: &Version, ended: Ended) {
    let outcome = Outcome {
        version: version.clone(),
        ended,
    };
    if outcome.installed() {
        stage.forget();
    }
    if let Err(error) = stage.set_outcome(&outcome) {
        eprintln!("The outcome could not be kept: {error}");
    }
}

/// Keep what became of an installation and open the window that says it.
fn tell(version: &Version, ended: Ended, app: &Path) {
    if let Some(local) = local_app_data() {
        keep_outcome(&Stage::new(&local), version, ended);
    }
    let args = ["ui", "--page", "updates"].map(String::from);
    if let Err(error) = mdcap::sys::child::start_role(&app.join("mdcap-app.exe"), &args) {
        eprintln!("The window could not be opened again: {error}");
    }
}

/// Whether these are the runner's arguments. Asked before anything else in `main`: the runner
/// must not hold the launch gate, which Setup takes for itself.
pub(crate) fn is_runner(args: &[OsString]) -> bool {
    matches!(args, [role, what, ..] if role == mdcap_proto::args::UPDATE && what == SETUP_ARG)
}

/// What the user's press was about, as the runner is told it.
#[derive(Debug, PartialEq, Eq)]
struct Asked {
    /// The application's folder.
    app: PathBuf,
    version: Version,
    /// [`Prepared::approved`].
    manifest: String,
}

/// Reads the runner's arguments.
fn runner_args(args: &[OsString]) -> Option<Asked> {
    let [
        _,
        _,
        app_arg,
        app,
        release_arg,
        release,
        manifest_arg,
        manifest,
    ] = args
    else {
        return None;
    };
    let app = PathBuf::from(app);
    if app_arg != APP_ARG
        || release_arg != RELEASE_ARG
        || manifest_arg != MANIFEST_ARG
        || !app.is_absolute()
    {
        return None;
    }
    Some(Asked {
        app,
        version: Version::parse(release.to_str()?).ok()?,
        manifest: manifest.to_str()?.to_owned(),
    })
}

/// The runner. See the head of this file.
pub(crate) fn runner(args: &[OsString]) -> i32 {
    let Some(asked) = runner_args(args) else {
        return exit::BAD_ARGUMENTS;
    };
    let app = &asked.app;
    let (Some(local), Ok(me)) = (local_app_data(), std::env::current_exe()) else {
        return exit::FAILED;
    };
    // Neither the application's folder nor the updater's is held as a current folder.
    let _ = std::env::set_current_dir(&local);
    let (_, title) = mdcap::args::names(None);
    let tray = || single::find(&title, 0).is_some();
    let had_tray = tray();
    let ended = match wait_for_lock(&Stage::new(&local), WINDOW_ENDS) {
        Ok(Some(lock)) => {
            let ended = if managed_by_hub(&local) {
                Ended::NotRun("Updates come through Hub now.".into())
            } else if !installed_folder().is_some_and(|installed| same_folder(app, &installed)) {
                Ended::NotRun("This copy of mdcap was not installed by Setup.".into())
            } else {
                install(&me, &asked, &current())
            };
            drop(lock);
            ended
        }
        Ok(None) => Ended::NotRun("The window did not close in time.".into()),
        Err(failure) => Ended::NotRun(failure.text()),
    };
    if had_tray && ended != Ended::StillRunning {
        // Setup starts the tray again itself, but not when it failed after asking it to quit.
        let until = Instant::now() + TRAY_STARTS;
        while !tray() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(200));
        }
        if !tray()
            && let Err(error) = Process::start(&app.join("mdcap.exe"), &[], Priority::Normal, false)
        {
            eprintln!("The tray could not be started again: {error}");
        }
    }
    let code = if ended == Ended::Code(0) {
        exit::OK
    } else {
        exit::FAILED
    };
    tell(&asked.version, ended, app);
    code
}

/// Check the Setup beside `me` once more and run it, held so that nobody can swap it.
fn install(me: &Path, asked: &Asked, current: &Version) -> Ended {
    let (path, offer, setup) = match beside(me, &asked.manifest) {
        Ok(found) => found,
        Err(failure) => return Ended::NotRun(failure.text()),
    };
    if offer.version != asked.version || offer.version <= *current || offer.version.is_prerelease()
    {
        return Ended::NotRun("The downloaded release is not the one that was asked for.".into());
    }
    match open_checked(&path, &setup) {
        Ok(held) => {
            let ended = mdcap_update::setup::run(&path, &setup.silent, SETUP_ENDS);
            drop(held);
            ended
        }
        Err(failure) => Ended::NotRun(failure.text()),
    }
}

#[cfg(test)]
#[path = "update/tests.rs"]
mod tests;
