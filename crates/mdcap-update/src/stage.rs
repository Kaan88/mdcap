//! The updater's own folder, `%LOCALAPPDATA%\mdcap\update`.
//!
//! ```text
//! found.txt       the manifest of the newest release a check found, so that the window can say
//!                 so without asking again. Read as strictly as from the network.
//! announced.txt   the last version the tray announced: one notice for each.
//! outcome.txt     what became of the last installation, until it has been shown.
//! lock            held by the process that downloads or installs.
//! setup\          the downloaded Setup, its manifest and the program that runs it.
//! ```
//!
//! Nothing here is worth more than another check: a file that cannot be read counts as missing.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use mdshared_app::update::{Sha256, Version, sha256_hex};

use crate::{
    check::{Answer, Failure, Transport, judge},
    manifest::{self, Offer, Setup},
    setup::Outcome,
};

/// How long a download may take, whatever its speed.
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(30 * 60);
/// The file name of the program that runs Setup. Setup waits for every `mdcap.exe` and
/// `mdcap-app.exe` to end, so the one that waits for Setup has another name.
pub const RUNNER: &str = "mdcap-update.exe";
const MANIFEST: &str = "hub.txt";

/// The updater's folder.
#[derive(Clone, Debug)]
pub struct Stage(PathBuf);

/// Held while Setup is downloaded and while it runs. It ends with its process.
#[derive(Debug)]
pub struct Lock(#[allow(dead_code)] File);

/// A Setup that is downloaded and checked, and the program to run it with.
#[derive(Debug)]
pub struct Prepared {
    pub version: Version,
    /// The copy of this program, beside the Setup and its manifest.
    pub runner: PathBuf,
    /// The SHA-256 of the manifest the user's press was about, which names the Setup's own. The
    /// runner gets it on its command line: the manifest beside it is only a file.
    pub approved: String,
}

impl Stage {
    /// The folder for this user, under `%LOCALAPPDATA%`.
    pub fn new(local_app_data: &Path) -> Self {
        Self(local_app_data.join("mdcap").join("update"))
    }

    fn setup_dir(&self) -> PathBuf {
        self.0.join("setup")
    }

    /// Take the lock, unless another process has it.
    pub fn lock(&self) -> io::Result<Option<Lock>> {
        fs::create_dir_all(&self.0)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.0.join("lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Lock(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    /// Remove what an earlier download or installation left. Holding the lock shows that
    /// nobody uses it. A file that Windows still holds stays for the next time.
    /// Whether nothing is left.
    pub fn sweep(&self, _: &Lock) -> bool {
        match fs::remove_dir_all(self.setup_dir()) {
            Ok(()) => true,
            Err(error) => error.kind() == io::ErrorKind::NotFound,
        }
    }

    /// Keep the manifest of a newer release.
    pub fn remember(&self, manifest: &[u8]) -> io::Result<()> {
        self.write("found.txt", manifest)
    }

    /// Forget it: it was installed, or taken back.
    pub fn forget(&self) {
        let _ = fs::remove_file(self.0.join("found.txt"));
    }

    /// The newer release a check found last.
    pub fn known(&self, current: &Version) -> Option<Offer> {
        let bytes = self.read("found.txt", manifest::MAX_BYTES)?;
        match judge(&bytes, current) {
            Ok(Answer::Newer(offer)) => Some(*offer),
            _ => None,
        }
    }

    /// Whether the tray announced this version before.
    pub fn announced(&self, version: &Version) -> bool {
        self.read("announced.txt", 64)
            .is_some_and(|bytes| bytes == version.to_string().as_bytes())
    }

    /// Note that it did.
    pub fn set_announced(&self, version: &Version) -> io::Result<()> {
        self.write("announced.txt", version.to_string().as_bytes())
    }

    /// Keep what became of an installation for the window that is opened next.
    pub fn set_outcome(&self, outcome: &Outcome) -> io::Result<()> {
        self.write("outcome.txt", outcome.to_text().as_bytes())
    }

    /// What became of the last installation, once.
    pub fn take_outcome(&self) -> Option<Outcome> {
        let bytes = self.read("outcome.txt", 4096)?;
        let _ = fs::remove_file(self.0.join("outcome.txt"));
        Outcome::parse(std::str::from_utf8(&bytes).ok()?)
    }

    /// Download the Setup of the release `offer`, check it, and put a copy of
    /// `program` beside it to run it with. On a failure nothing stays behind.
    pub fn prepare(
        &self,
        lock: &Lock,
        transport: &dyn Transport,
        offer: &Offer,
        program: &Path,
        more: &mut dyn FnMut(u64) -> bool,
    ) -> Result<Prepared, Failure> {
        self.sweep(lock);
        let result = self.fill(transport, offer, program, more);
        if result.is_err() {
            self.sweep(lock);
        }
        result
    }

    fn fill(
        &self,
        transport: &dyn Transport,
        offer: &Offer,
        program: &Path,
        more: &mut dyn FnMut(u64) -> bool,
    ) -> Result<Prepared, Failure> {
        let setup = offer
            .setup
            .as_ref()
            .ok_or_else(|| Failure::Local("This release has no Setup".into()))?;
        let dir = self.setup_dir();
        let path = dir.join(&setup.name);
        fs::create_dir_all(&dir).map_err(|error| cannot("create", &dir, &error))?;
        // A name that exists after the sweep is not ours: it is not written over.
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| cannot("create", &path, &error))?;
        transport
            .get(
                &setup.url,
                setup.size,
                Instant::now() + DOWNLOAD_LIMIT,
                &mut file,
                more,
            )
            .map_err(|failure| match failure {
                Failure::Status(404) => {
                    Failure::Local("That release's Setup is no longer there. Check again".into())
                }
                other => other,
            })?;
        file.sync_all()
            .map_err(|error| cannot("write", &path, &error))?;
        drop(file);
        drop(open_checked(&path, setup)?);
        let beside = dir.join(MANIFEST);
        fs::write(&beside, &offer.manifest).map_err(|error| cannot("write", &beside, &error))?;
        let runner = dir.join(RUNNER);
        fs::copy(program, &runner).map_err(|error| cannot("write", &runner, &error))?;
        Ok(Prepared {
            version: offer.version.clone(),
            runner,
            approved: sha256_hex(&offer.manifest),
        })
    }

    fn read(&self, name: &str, max: usize) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        File::open(self.0.join(name))
            .ok()?
            .take(max as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        (bytes.len() <= max).then_some(bytes)
    }

    /// Replace a small file whole.
    fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        fs::create_dir_all(&self.0)?;
        let temporary = self.0.join(format!("{name}.{}.new", std::process::id()));
        let result = File::create(&temporary)
            .and_then(|mut file| file.write_all(bytes).and_then(|()| file.sync_all()))
            .and_then(|()| fs::rename(&temporary, self.0.join(name)));
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }
}

/// The Setup and its manifest as they lie beside the running copy of this program. The manifest
/// has to be the one with this SHA-256 ([`Prepared::approved`]).
pub fn beside(runner: &Path, approved: &str) -> Result<(PathBuf, Offer, Setup), Failure> {
    let dir = runner
        .parent()
        .ok_or_else(|| Failure::Local("The updater has no folder".into()))?;
    let path = dir.join(MANIFEST);
    let mut bytes = Vec::new();
    File::open(&path)
        .and_then(|file| {
            file.take(manifest::MAX_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|error| cannot("read", &path, &error))?;
    if sha256_hex(&bytes) != approved {
        return Err(Failure::Local(
            "The release's information was changed after the download, so nothing was run".into(),
        ));
    }
    let offer = manifest::parse(&bytes).map_err(Failure::Damaged)?;
    let setup = offer
        .setup
        .clone()
        .ok_or_else(|| Failure::Local("This release has no Setup".into()))?;
    Ok((dir.join(&setup.name), offer, setup))
}

fn cannot(what: &str, path: &Path, error: &io::Error) -> Failure {
    Failure::Local(format!("Could not {what} {}: {error}", path.display()))
}

/// Open the Setup so that nobody can write, replace or delete it while the file is held, and
/// check its size and SHA-256 through that same handle. It is run while the file is held.
pub fn open_checked(path: &Path, setup: &Setup) -> Result<File, Failure> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        options.share_mode(windows::Win32::Storage::FileSystem::FILE_SHARE_READ.0);
    }
    let mut file = options
        .open(path)
        .map_err(|error| cannot("read", path, &error))?;
    let mut hash = Sha256::new();
    let mut size = 0u64;
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| cannot("read", path, &error))?;
        let Some(piece) = buffer.get(..read).filter(|piece| !piece.is_empty()) else {
            break;
        };
        size += read as u64;
        if size > setup.size {
            return Err(Failure::Length);
        }
        hash.update(piece);
    }
    if size != setup.size {
        return Err(Failure::Length);
    }
    let digest = hash
        .finish()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if digest != setup.sha256 {
        return Err(Failure::Local(
            "The downloaded Setup is not the one the release names, so it was not run".into(),
        ));
    }
    Ok(file)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        check::tests::Fake,
        manifest::tests::{SAMPLE, release},
        testing::Scratch,
    };

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    /// A release whose Setup is `bytes`.
    fn release_of(version: &str, bytes: &[u8]) -> Offer {
        let text = release(version)
            .replace(
                "ea7edafb53a32bcd83343811351e19fc54bd1bdf979bcffac769fa02e1a18c58",
                &sha256_hex(bytes),
            )
            .replace("4867517", &bytes.len().to_string());
        manifest::parse(text.as_bytes()).unwrap()
    }

    #[test]
    fn what_was_found_is_kept_until_it_is_no_longer_newer() {
        let dir = Scratch::new();
        let stage = Stage::new(dir.path());
        assert!(stage.known(&version("0.5.0")).is_none());
        stage.remember(release("0.5.1").as_bytes()).unwrap();
        let offer = stage.known(&version("0.5.0")).unwrap();
        assert_eq!(offer.version, version("0.5.1"));
        assert_eq!(offer.manifest, release("0.5.1").as_bytes());
        assert!(stage.known(&version("0.5.1")).is_none());
        stage.remember(b"damaged").unwrap();
        assert!(stage.known(&version("0.5.0")).is_none());
        stage.remember(&vec![b'#'; 20_000]).unwrap();
        assert!(stage.known(&version("0.5.0")).is_none());
        stage.remember(release("0.5.2").as_bytes()).unwrap();
        stage.forget();
        assert!(stage.known(&version("0.5.0")).is_none());
    }

    #[test]
    fn a_version_is_announced_once() {
        let dir = Scratch::new();
        let stage = Stage::new(dir.path());
        assert!(!stage.announced(&version("0.5.1")));
        stage.set_announced(&version("0.5.1")).unwrap();
        assert!(stage.announced(&version("0.5.1")));
        assert!(!stage.announced(&version("0.5.2")));
    }

    #[test]
    fn a_setup_is_downloaded_checked_and_put_beside_its_runner() {
        let dir = Scratch::new();
        let stage = Stage::new(dir.path());
        let program = dir.path().join("mdcap-app.exe");
        fs::write(&program, "the program").unwrap();
        let bytes = vec![7u8; 5000];
        let offer = release_of("0.5.1", &bytes);
        let lock = stage.lock().unwrap().unwrap();
        let fake = Fake::with(Ok(bytes.clone()));
        let mut seen = Vec::new();
        let prepared = stage
            .prepare(&lock, &fake, &offer, &program, &mut |done| {
                seen.push(done);
                true
            })
            .unwrap();
        assert_eq!(prepared.version, version("0.5.1"));
        assert_eq!(fs::read(&prepared.runner).unwrap(), b"the program");
        assert_eq!(seen.last(), Some(&5000));
        assert_eq!(
            *fake.asked.borrow(),
            ["https://github.com/Kaan88/mdcap/releases/download/v0.5.1/mdcap-Setup-0.5.1.exe"]
        );
        // Another manifest in its place is refused, also one that is a good release's.
        assert!(beside(&prepared.runner, &sha256_hex(SAMPLE.as_bytes())).is_err());
        let (path, found, setup) = beside(&prepared.runner, &prepared.approved).unwrap();
        assert_eq!(found, offer);
        assert_eq!(offer.version, version("0.5.1"));
        let held = open_checked(&path, &setup).unwrap();
        // Held, it cannot be swapped for another file before it runs.
        #[cfg(windows)]
        {
            assert!(OpenOptions::new().write(true).open(&path).is_err());
            assert!(fs::remove_file(&path).is_err());
            assert!(fs::rename(&path, dir.path().join("x")).is_err());
        }
        drop(held);
        // Swapped before that, it is refused.
        fs::write(&path, vec![8u8; 5000]).unwrap();
        assert!(matches!(
            open_checked(&path, &setup),
            Err(Failure::Local(_))
        ));
        fs::write(&path, vec![7u8; 5001]).unwrap();
        assert_eq!(open_checked(&path, &setup).err(), Some(Failure::Length));
        // The next download starts from an empty folder.
        assert!(stage.sweep(&lock));
        assert!(!path.exists() && !prepared.runner.exists());
        assert!(stage.sweep(&lock));
    }

    #[test]
    fn a_bad_download_leaves_nothing_behind() {
        let dir = Scratch::new();
        let stage = Stage::new(dir.path());
        let program = dir.path().join("mdcap-app.exe");
        fs::write(&program, "the program").unwrap();
        let bytes = vec![7u8; 5000];
        let offer = release_of("0.5.1", &bytes);
        let lock = stage.lock().unwrap().unwrap();
        let mut wrong = bytes.clone();
        wrong[4999] = 0;
        for (answer, more) in [
            (Ok(wrong), true),
            (Ok(bytes[..4999].to_vec()), true),
            (Ok([bytes.clone(), vec![0]].concat()), true),
            (Err(Failure::Offline), true),
            (Err(Failure::Status(404)), true),
            (Ok(bytes.clone()), false),
        ] {
            let fake = Fake::with(answer);
            let failure = stage
                .prepare(&lock, &fake, &offer, &program, &mut |_| more)
                .unwrap_err();
            // 404 means another thing here than for the manifest.
            assert!(!failure.text().contains("update information"));
            assert!(!stage.setup_dir().exists());
        }
        // A release without a Setup, and a program that is gone.
        let bare = manifest::parse(b"hub: 1\napp: mdcap\nversion: 0.6.0\n").unwrap();
        assert!(
            stage
                .prepare(&lock, &Fake::default(), &bare, &program, &mut |_| true)
                .is_err()
        );
        let fake = Fake::with(Ok(bytes));
        let gone = dir.path().join("gone.exe");
        assert!(
            stage
                .prepare(&lock, &fake, &offer, &gone, &mut |_| true)
                .is_err()
        );
        assert!(!stage.setup_dir().exists());
    }

    #[test]
    fn one_process_at_a_time_downloads_or_installs() {
        let dir = Scratch::new();
        let stage = Stage::new(dir.path());
        let lock = stage.lock().unwrap().unwrap();
        assert!(stage.lock().unwrap().is_none());
        drop(lock);
        assert!(stage.lock().unwrap().is_some());
    }

    #[test]
    fn an_outcome_is_told_once() {
        let dir = Scratch::new();
        let stage = Stage::new(dir.path());
        assert!(stage.take_outcome().is_none());
        let outcome = Outcome {
            version: version("0.5.1"),
            ended: crate::setup::Ended::Code(7),
        };
        stage.set_outcome(&outcome).unwrap();
        assert_eq!(stage.take_outcome(), Some(outcome));
        assert!(stage.take_outcome().is_none());
    }

    #[test]
    fn a_runner_without_its_manifest_says_so() {
        let dir = Scratch::new();
        let runner = dir.path().join(RUNNER);
        let approved = sha256_hex(SAMPLE.as_bytes());
        assert!(beside(&runner, &approved).is_err());
        fs::write(dir.path().join(MANIFEST), SAMPLE).unwrap();
        assert!(beside(&runner, &approved).is_ok());
    }
}
