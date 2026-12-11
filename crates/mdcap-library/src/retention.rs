//! The library cleaner: the only code that deletes captures the user did not ask to delete.
//!
//! One rule governs it: **when anything is uncertain, the pass deletes nothing more and says
//! why.** A pass is one straight line with no state carried over from an earlier pass:
//!
//! 1. Yield if a foreground role is announced ([`crate::presence`]). The same question is
//!    asked again before every later operation.
//! 2. Read and verify the whole journal: a supported header, no damaged line, no record of an
//!    unknown kind, no duplicate id.
//! 3. Read the one pending deletion intent, if there is one. An unreadable intent ends the pass.
//! 4. Check the clock against the stored baseline. An untrusted clock ends the pass, for age,
//!    size and low-disk deletions alike.
//! 5. List every directory under the library. A directory that cannot be listed, or a link in
//!    place of one, ends the pass.
//! 6. Finish the pending deletion, if the journal says it was committed.
//! 7. Decide with the pure rule in `mdcap_model::retention`, then delete oldest first. Each
//!    capture is read again from disk and verified immediately before its deletion.
//!
//! **Ownership.** A folder is deleted only when it is the single folder in the library named
//! for the capture's id, at `YYYY\MM\DD\HHMMSS-<id>`; its `meta.txt` states the same id, kind
//! and time as the journal's checksummed `created` record and the same rectangle; and every
//! entry in it is a plain, single-link file with exactly a name mdcap's writers use for that
//! kind of capture. Anything else keeps the capture and is reported.
//!
//! **A deletion** is: write the intent (the folder's and every member's file identity, size and
//! times) and flush it; append the journal's `deleted` record and flush it; open the folder and
//! every member that is still there, denying writers, and compare each with the intent; unlink
//! them through those handles; flush the parent; remove the intent. A crash anywhere leaves
//! either an intent the journal never committed (dropped by the next pass, nothing was
//! unlinked) or a committed one that the next pass finishes with the same comparison. A member
//! that is new or differs from the intent stops everything until a person has looked.
//!
//! **Foreground work never waits for this.** No foreground role takes a lock, a lease or a file
//! operation on the cleaner's behalf. The cleaner opens everything it shares with them (the
//! library's directories, the journal) with full sharing, reads other captures by attributes
//! only, never opens the files of the five newest captures or of a capture with a marker, and
//! holds the shared journal lock only for one unflushed append, taken with a try-lock.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use mdcap_model::{
    ids::CaptureId,
    journal::{self, Capture, CaptureKind, Record, Replayed},
    retention::{DAY_MS, Entry, Limits, plan},
};
use windows::Win32::{
    Foundation::GENERIC_WRITE,
    Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
    System::SystemInformation::GetTickCount64,
};

use crate::{
    FreeSpace, START_FREE_BYTES, USER_CANCEL, capture_dir_id, digits,
    disk::{
        delete_on_close, file_allocated, file_basic, file_identity, file_standard,
        stable_file_identity, sync_directory_handle,
    },
    reserved_path, sync_dir,
};

/// The newest captures a pass never touches.
pub const KEEP_NEWEST: usize = 5;
/// The most captures one pass deletes.
pub const MAX_DELETIONS: usize = 64;
/// How long one pass may work. A library that cannot be listed in this time is not cleaned.
pub const PASS_BUDGET: Duration = Duration::from_secs(60);

/// How far the wall clock may be from the baseline plus the elapsed system time.
const CLOCK_DRIFT_MS: u64 = 5 * 60 * 1000;
/// How long a new baseline must hold before it is trusted.
pub const CLOCK_HOLD_MS: u64 = 10 * 60 * 1000;
/// The longest step across a restart that is accepted without a person confirming the clock.
const CLOCK_MAX_GAP_MS: u64 = 30 * DAY_MS;

const MAX_JOURNAL_BYTES: u64 = 256 * 1024 * 1024;
const MAX_STATE_BYTES: u64 = 1024 * 1024;
const MAX_DEPTH: usize = 12;
const MAX_KEPT: usize = 8;

/// The pending deletion, in the library's root.
pub const INTENT_FILE: &str = "retention-intent";
/// The clock baseline, in the library's root.
pub const CLOCK_FILE: &str = "retention-clock";
const WORKER_FILE: &str = "retention-worker.lock";

const INTENT_HEAD: &str = "mdcap-retention-intent 1";
const CLOCK_HEAD: &str = "mdcap-retention-clock 1";

const ALL: u32 = FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0;
const NO_FOLLOW: u32 = FILE_FLAG_OPEN_REPARSE_POINT.0;
const DIRECTORY: u32 = NO_FOLLOW | FILE_FLAG_BACKUP_SEMANTICS.0;

type Identity = (u64, u128);

/// What a pass needs from outside; tests substitute each part.
pub struct Env<'a> {
    /// The wall clock, in milliseconds since the Unix epoch.
    pub now_ms: u64,
    /// The system's elapsed time since it started, in milliseconds.
    pub uptime_ms: u64,
    /// Free space on the library's volume.
    pub space: &'a dyn FreeSpace,
    /// Whether a foreground role is announced. Asked before every operation.
    pub foreground: &'a dyn Fn() -> bool,
}

/// The system's elapsed time since it started, in milliseconds.
pub fn uptime_ms() -> u64 {
    // SAFETY: GetTickCount64 only reads the system's tick counter.
    unsafe { GetTickCount64() }
}

/// What one pass did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// The captures deleted, in order.
    pub deleted: Vec<CaptureId>,
    /// Why the pass ended before its end, if it did.
    pub stopped: Option<String>,
    /// Whether it ended because something was uncertain, rather than to yield.
    pub uncertain: bool,
    /// Why single captures were kept, the first few.
    pub kept: Vec<String>,
    /// How many captures were kept for a reason in `kept`.
    pub skipped: usize,
    /// Whether free space was below the recorder's start guard.
    pub low_disk: bool,
    /// Whether the library stays over its size limit after everything deletable is gone.
    pub still_over: bool,
}

impl Report {
    fn keep(&mut self, id: CaptureId, reason: &str) {
        self.skipped += 1;
        if self.kept.len() < MAX_KEPT {
            let reason: String = reason.chars().take(160).collect();
            self.kept.push(format!("{id}: {reason}"));
        }
    }
}

/// Why a pass ends early.
#[derive(Debug)]
enum Stop {
    /// Something could not be verified. Nothing more is deleted.
    Uncertain(String),
    /// Foreground work, another pass, or the budget. Nothing is wrong.
    Yield(String),
}

fn uncertain(what: impl std::fmt::Display) -> Stop {
    Stop::Uncertain(what.to_string())
}

fn unreadable(what: &str) -> impl Fn(io::Error) -> Stop + '_ {
    move |error| Stop::Uncertain(format!("{what}: {error}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Replay,
    BeforeIntent,
    Intent,
    Journaled,
    Verified,
    File,
    Directory,
    Flushed,
    Complete,
}

struct Control<'a> {
    env: &'a Env<'a>,
    deadline: Instant,
    max: usize,
    step: &'a dyn Fn(Step) -> Result<(), Stop>,
}

impl Control<'_> {
    fn check(&self) -> Result<(), Stop> {
        if (self.env.foreground)() {
            return Err(Stop::Yield("a foreground mdcap role is active".into()));
        }
        if Instant::now() >= self.deadline {
            return Err(Stop::Yield("the pass ran out of time".into()));
        }
        Ok(())
    }
}

/// One pass with the real clock and the real foreground signal.
pub fn clean(root: &Path, limits: Limits, space: &dyn FreeSpace) -> Report {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|now| u64::try_from(now.as_millis()).ok());
    let Some(now_ms) = now_ms else {
        return Report {
            stopped: Some("the system clock cannot be read".into()),
            uncertain: true,
            ..Report::default()
        };
    };
    clean_in(
        root,
        limits,
        &Env {
            now_ms,
            uptime_ms: uptime_ms(),
            space,
            foreground: &crate::presence::active,
        },
    )
}

/// One pass in an explicit environment.
pub fn clean_in(root: &Path, limits: Limits, env: &Env<'_>) -> Report {
    run(
        root,
        limits,
        &Control {
            env,
            deadline: Instant::now() + PASS_BUDGET,
            max: MAX_DELETIONS,
            step: &|_| Ok(()),
        },
    )
}

fn run(root: &Path, limits: Limits, control: &Control<'_>) -> Report {
    let mut report = Report::default();
    match pass(root, limits, control, &mut report) {
        Ok(()) => {}
        Err(Stop::Uncertain(why)) => {
            report.uncertain = true;
            report.stopped = Some(why);
        }
        Err(Stop::Yield(why)) => report.stopped = Some(why),
    }
    report
}

// ---------------------------------------------------------------------------------------
// Handles and what they say about a file.

/// What identifies a file and shows that it was not rewritten.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stat {
    identity: Identity,
    size: u64,
    allocated: u64,
    created: i64,
    written: i64,
    changed: i64,
    links: u32,
    directory: bool,
    reparse: bool,
    readonly: bool,
    delete_pending: bool,
}

impl Stat {
    fn of(file: &File) -> io::Result<Stat> {
        let identity = file_identity(file)?;
        if identity.1 == 0 {
            return Err(io::Error::other("the file system returned no file ID"));
        }
        let standard = file_standard(file)?;
        let basic = file_basic(file)?;
        let directory = basic.FileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
        Ok(Stat {
            identity,
            size: u64::try_from(standard.EndOfFile).map_err(io::Error::other)?,
            allocated: if directory {
                0
            } else {
                file_allocated(file, &standard)?
            },
            created: basic.CreationTime,
            written: basic.LastWriteTime,
            changed: basic.ChangeTime,
            links: standard.NumberOfLinks,
            directory,
            reparse: basic.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0,
            readonly: basic.FileAttributes & FILE_ATTRIBUTE_READONLY.0 != 0,
            delete_pending: standard.DeletePending,
        })
    }

    /// A plain file with one name, which no link, junction or second name can stand in for.
    fn plain_file(&self) -> bool {
        !self.directory && !self.reparse && self.links == 1 && !self.delete_pending
    }

    fn plain_directory(&self) -> bool {
        self.directory && !self.reparse && !self.delete_pending
    }
}

/// Open for attributes only. Such an open takes part in no sharing check, so it can neither
/// fail because of another process nor make another process's open fail.
fn open_attributes(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(ALL)
        .custom_flags(DIRECTORY)
        .open(path)
}

fn open_directory(path: &Path, extra_access: u32, share: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY.0 | FILE_READ_ATTRIBUTES.0 | extra_access)
        .share_mode(share)
        .custom_flags(DIRECTORY)
        .open(path)
}

fn open_shared_read(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .share_mode(ALL)
        .custom_flags(NO_FOLLOW)
        .open(path)
}

fn not_found(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
}

// ---------------------------------------------------------------------------------------
// The cleaner's two small state files.

fn checksum(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for &byte in bytes {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// A state file's text: the body and a last line with its checksum.
pub fn sealed(body: &str) -> String {
    format!("{body}check={:016x}\n", checksum(body.as_bytes()))
}

fn unsealed(text: &str) -> Option<&str> {
    let rest = text.strip_suffix('\n')?;
    let (body, check) = rest.split_at(rest.rfind('\n')? + 1);
    let check = check.strip_prefix("check=")?;
    (check.len() == 16 && u64::from_str_radix(check, 16).ok()? == checksum(body.as_bytes()))
        .then_some(body)
}

/// The body of a state file; `None` when there is none. A file that is not a plain, sealed
/// file of ours is uncertain, never "absent".
fn read_state(root: &Path, name: &str) -> Result<Option<String>, Stop> {
    let mut file = match open_shared_read(&root.join(name)) {
        Ok(file) => file,
        Err(error) if not_found(&error) => return Ok(None),
        Err(error) => return Err(uncertain(format!("{name} cannot be opened: {error}"))),
    };
    let stat = Stat::of(&file).map_err(unreadable(name))?;
    if !stat.plain_file() || stat.size > MAX_STATE_BYTES {
        return Err(uncertain(format!("{name} is not a plain file of mdcap's")));
    }
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(unreadable(name))?;
    match unsealed(&text) {
        Some(body) => Ok(Some(body.to_owned())),
        None => Err(uncertain(format!("{name} is damaged"))),
    }
}

/// Unlink a file of the cleaner's own by handle, if it is a plain single-link file.
fn remove_own(path: &Path) -> io::Result<()> {
    let file = match OpenOptions::new()
        .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
        .share_mode(ALL)
        .custom_flags(NO_FOLLOW)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if not_found(&error) => return Ok(()),
        Err(error) => return Err(error),
    };
    if !Stat::of(&file)?.plain_file() {
        return Err(io::Error::other("not a plain file of mdcap's"));
    }
    delete_on_close(&file)
}

/// Publish a state file: a new temporary file, flushed, renamed over a name that is absent or
/// a plain single-link file, and the directory flushed.
fn write_state(root: &Path, name: &str, body: &str) -> io::Result<()> {
    let path = root.join(name);
    match open_attributes(&path) {
        Ok(file) => {
            if !Stat::of(&file)?.plain_file() {
                return Err(io::Error::other(format!(
                    "{name} is not a plain file of mdcap's"
                )));
            }
        }
        Err(error) if not_found(&error) => {}
        Err(error) => return Err(error),
    }
    let temp = root.join(format!("{name}.tmp"));
    remove_own(&temp)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(NO_FOLLOW)
        .open(&temp)?;
    file.write_all(sealed(body).as_bytes())?;
    file.sync_all()?;
    drop(file);
    crate::replace_file(&temp, &path)?;
    sync_dir(root)
}

fn remove_state(root: &Path, name: &str) -> io::Result<()> {
    remove_own(&root.join(name))?;
    sync_dir(root)
}

// ---------------------------------------------------------------------------------------
// The clock.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Clock {
    wall: u64,
    uptime: u64,
    verified: bool,
    /// The latest wall time a pass trusted; zero when none has.
    trusted: u64,
}

impl Clock {
    fn encode(&self) -> String {
        format!(
            "{CLOCK_HEAD}\nwall={}\nuptime={}\nverified={}\ntrusted={}\n",
            self.wall,
            self.uptime,
            u8::from(self.verified),
            self.trusted
        )
    }

    fn parse(body: &str) -> Option<Clock> {
        let mut lines = body.lines();
        if lines.next()? != CLOCK_HEAD {
            return None;
        }
        let mut number = |key: &str| -> Option<u64> {
            lines
                .next()?
                .strip_prefix(key)?
                .strip_prefix('=')?
                .parse()
                .ok()
        };
        let clock = Clock {
            wall: number("wall")?,
            uptime: number("uptime")?,
            verified: match number("verified")? {
                0 => false,
                1 => true,
                _ => return None,
            },
            trusted: number("trusted")?,
        };
        (clock.encode() == body).then_some(clock)
    }
}

/// The time the rule may use, or the reason the clock is not trusted.
///
/// A wall clock is trusted only while it agrees with a baseline that an earlier pass wrote
/// and the system's elapsed time since: the baseline must have held for [`CLOCK_HOLD_MS`]
/// within one run of the system. A first pass, a restart and a stepped clock each record a
/// new baseline and delete nothing. A clock behind the newest capture or behind the last
/// trusted time, or more than thirty days past it across a restart, is refused without
/// replacing the baseline, so repeated passes cannot ratify it.
fn trusted_now(root: &Path, env: &Env<'_>, newest_ms: u64) -> Result<u64, Stop> {
    let now = env.now_ms;
    if newest_ms > now {
        return Err(uncertain(
            "the system clock is behind the newest capture; nothing is deleted",
        ));
    }
    let stored = match read_state(root, CLOCK_FILE)? {
        Some(body) => Some(
            Clock::parse(&body)
                .ok_or_else(|| uncertain("retention-clock is not a baseline this version wrote"))?,
        ),
        None => None,
    };
    let record = |clock: Clock| {
        write_state(root, CLOCK_FILE, &clock.encode())
            .map_err(unreadable("the clock baseline cannot be written"))
    };
    let Some(stored) = stored else {
        record(Clock {
            wall: now,
            uptime: env.uptime_ms,
            verified: false,
            trusted: 0,
        })?;
        return Err(uncertain(
            "first pass: the clock baseline was recorded and nothing is deleted",
        ));
    };
    let predicted = env
        .uptime_ms
        .checked_sub(stored.uptime)
        .map(|elapsed| (elapsed, stored.wall.saturating_add(elapsed)));
    if let Some((elapsed, predicted)) = predicted
        && now.abs_diff(predicted) <= CLOCK_DRIFT_MS
    {
        if !stored.verified && elapsed < CLOCK_HOLD_MS {
            return Err(uncertain(format!(
                "the clock baseline is {} s old and is trusted after {} s; nothing is deleted",
                elapsed / 1000,
                CLOCK_HOLD_MS / 1000
            )));
        }
        // Never move the trusted time on by more than the system's own elapsed time.
        let policy = now.min(predicted);
        if policy < stored.trusted {
            return Err(uncertain(
                "the system clock is behind the last verified cleanup; nothing is deleted",
            ));
        }
        record(Clock {
            wall: policy,
            uptime: env.uptime_ms,
            verified: true,
            trusted: policy,
        })?;
        return Ok(policy);
    }
    if now < stored.trusted {
        return Err(uncertain(
            "the system clock is behind the last verified cleanup; nothing is deleted",
        ));
    }
    if stored.trusted != 0 && now - stored.trusted > CLOCK_MAX_GAP_MS {
        return Err(uncertain(format!(
            "the system clock is {} days past the last verified cleanup; check the clock, then \
             delete {CLOCK_FILE} in the library to let cleanup start again",
            (now - stored.trusted) / DAY_MS
        )));
    }
    record(Clock {
        wall: now,
        uptime: env.uptime_ms,
        verified: false,
        trusted: stored.trusted,
    })?;
    Err(uncertain(
        "restart or clock change: a new clock baseline was recorded and nothing is deleted",
    ))
}

// ---------------------------------------------------------------------------------------
// The journal.

/// What shows that the journal is the same file with the same content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    identity: Identity,
    len: u64,
    created: i64,
    written: i64,
    changed: i64,
}

impl Stamp {
    fn of(file: &File) -> Result<Stamp, Stop> {
        let stat = Stat::of(file).map_err(unreadable("the journal cannot be examined"))?;
        if !stat.plain_file() {
            return Err(uncertain(
                "the journal is not one plain file with a single name",
            ));
        }
        Ok(Stamp {
            identity: stat.identity,
            len: stat.size,
            created: stat.created,
            written: stat.written,
            changed: stat.changed,
        })
    }
}

struct Journal {
    stamp: Stamp,
    replayed: Replayed,
    deleted: BTreeSet<CaptureId>,
}

/// The whole journal, verified; `None` when there is no journal or it is empty.
fn read_journal(root: &Path) -> Result<Option<Journal>, Stop> {
    let mut file = match open_shared_read(&root.join("journal.txt")) {
        Ok(file) => file,
        Err(error) if not_found(&error) => return Ok(None),
        Err(error) => return Err(uncertain(format!("the journal cannot be opened: {error}"))),
    };
    let stamp = Stamp::of(&file)?;
    if stamp.len == 0 {
        return Ok(None);
    }
    if stamp.len > MAX_JOURNAL_BYTES {
        return Err(uncertain("the journal is too large to verify"));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(unreadable("the journal cannot be read"))?;
    if Stamp::of(&file)? != stamp || bytes.len() as u64 != stamp.len {
        return Err(Stop::Yield("the journal changed while it was read".into()));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| uncertain("the library needs repair: the journal is not text"))?;
    if !text.ends_with('\n') {
        return Err(uncertain(
            "the library needs repair: the journal ends in a torn line",
        ));
    }
    let replayed = journal::replay(&text);
    if replayed.version != Some(journal::VERSION) {
        return Err(uncertain(
            "the journal has no header of this version; nothing is deleted",
        ));
    }
    if replayed.damaged != 0 {
        return Err(uncertain(format!(
            "the library needs repair: {} damaged journal lines",
            replayed.damaged
        )));
    }
    if replayed.unknown != 0 {
        return Err(uncertain(
            "the journal holds records of a newer mdcap; nothing is deleted",
        ));
    }
    if replayed.duplicates != 0 {
        return Err(uncertain(
            "the library needs repair: the journal creates a capture id twice",
        ));
    }
    let deleted = text
        .lines()
        .filter_map(|line| match journal::decode_line(line) {
            Ok(Record::Deleted { id, .. }) => Some(id),
            _ => None,
        })
        .collect();
    Ok(Some(Journal {
        stamp,
        replayed,
        deleted,
    }))
}

/// How the journal append ended when it did not succeed.
enum Append {
    /// Nothing was written: the capture is still live and the intent is void.
    NotWritten(Stop),
    /// The record may be in the journal. The intent stays for the next pass to settle.
    Unknown(Stop),
}

/// Append the `deleted` record, if the journal is still exactly the one that was verified.
///
/// The shared journal lock is only tried, and held for one write; the flush happens after it
/// is released, and the caller unlinks nothing before this returns.
fn append_deleted(
    root: &Path,
    expected: Stamp,
    id: CaptureId,
    control: &Control<'_>,
) -> Result<Stamp, Append> {
    let not_written = |stop| Append::NotWritten(stop);
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(ALL)
        .custom_flags(NO_FOLLOW)
        .open(root.join("journal.lock"))
        .map_err(|error| not_written(uncertain(format!("the journal lock: {error}"))))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            return Err(not_written(Stop::Yield("the journal is in use".into())));
        }
        Err(fs::TryLockError::Error(error)) => {
            return Err(not_written(uncertain(format!("the journal lock: {error}"))));
        }
    }
    control.check().map_err(not_written)?;
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .share_mode(ALL)
        .custom_flags(NO_FOLLOW)
        .open(root.join("journal.txt"))
        .map_err(|error| not_written(uncertain(format!("the journal: {error}"))))?;
    if Stamp::of(&file).map_err(not_written)? != expected {
        return Err(not_written(Stop::Yield(
            "the journal changed since it was verified".into(),
        )));
    }
    let line = journal::encode(&Record::Deleted {
        id,
        extra: vec!["retention".into()],
    });
    file.write_all(line.as_bytes())
        .map_err(|error| Append::Unknown(uncertain(format!("the journal append: {error}"))))?;
    let stamp = Stamp::of(&file).map_err(Append::Unknown)?;
    drop(lock);
    file.sync_all()
        .map_err(|error| Append::Unknown(uncertain(format!("the journal flush: {error}"))))?;
    if stamp.identity != expected.identity
        || stamp.len != expected.len + line.len() as u64
        || stamp.created != expected.created
    {
        return Err(Append::Unknown(uncertain(
            "the journal is not what was appended to",
        )));
    }
    Ok(stamp)
}

// ---------------------------------------------------------------------------------------
// The library on disk.

#[derive(Clone, Debug, PartialEq, Eq)]
struct Member {
    name: String,
    stat: Stat,
}

/// One capture folder as it was read: where it is, which directories lead to it, and every
/// entry in it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Folder {
    /// `YYYY/MM/DD/HHMMSS-<id>`, relative to the library.
    rel: String,
    /// The identities of the year, month, day and capture directories.
    dirs: [Identity; 4],
    members: Vec<Member>,
    /// Entries whose names are not text.
    unnamed: usize,
}

fn rel_path(root: &Path, rel: &str) -> PathBuf {
    let mut path = root.to_owned();
    path.extend(rel.split('/'));
    path
}

/// Read one capture folder completely. Its entries are opened for attributes only.
fn read_folder(root: &Path, rel: &str, control: &Control<'_>) -> Result<Folder, Stop> {
    let unlistable = |error: io::Error| -> Stop {
        if not_found(&error) {
            Stop::Yield(format!("{rel} changed while it was listed"))
        } else {
            uncertain(format!("{rel} cannot be listed completely: {error}"))
        }
    };
    let mut dirs = [(0, 0); 4];
    let mut path = root.to_owned();
    for (slot, part) in dirs.iter_mut().zip(rel.split('/')) {
        path.push(part);
        let stat = open_attributes(&path)
            .and_then(|file| Stat::of(&file))
            .map_err(unlistable)?;
        if !stat.plain_directory() {
            return Err(uncertain(format!(
                "{rel} is not reached by plain directories"
            )));
        }
        *slot = stat.identity;
    }
    let mut members = Vec::new();
    let mut unnamed = 0;
    for entry in fs::read_dir(&path).map_err(unlistable)? {
        control.check()?;
        let entry = entry.map_err(unlistable)?;
        let Ok(name) = entry.file_name().into_string() else {
            unnamed += 1;
            continue;
        };
        let stat = open_attributes(&entry.path())
            .and_then(|file| Stat::of(&file))
            .map_err(unlistable)?;
        members.push(Member { name, stat });
    }
    members.sort_by(|a, b| a.name.cmp(&b.name));
    let leaf = open_attributes(&path)
        .and_then(|file| Stat::of(&file))
        .map_err(unlistable)?;
    if leaf.identity != dirs[3] {
        return Err(Stop::Yield(format!("{rel} changed while it was listed")));
    }
    Ok(Folder {
        rel: rel.to_owned(),
        dirs,
        members,
        unnamed,
    })
}

/// Every directory in the library that is named for a capture id.
#[derive(Default)]
struct Scan {
    /// Folders at `YYYY/MM/DD/HHMMSS-<id>` with the id written exactly as mdcap writes it.
    placed: BTreeMap<CaptureId, Vec<Folder>>,
    /// Any other directory whose name reads as a capture's.
    stray: BTreeMap<CaptureId, Vec<String>>,
}

impl Scan {
    /// The one folder of this capture, or why there is not exactly one.
    fn folder(&self, id: CaptureId) -> Result<&Folder, String> {
        if let Some(stray) = self.stray.get(&id) {
            return Err(format!(
                "another directory is named for this capture: {}",
                stray[0]
            ));
        }
        match self.placed.get(&id).map(Vec::as_slice) {
            Some([folder]) => Ok(folder),
            Some([_, second, ..]) => Err(format!(
                "a second folder is named for this capture: {}",
                second.rel
            )),
            _ => Err("the capture's folder was not found".into()),
        }
    }
}

/// List every directory under `rel`, to any depth. One that cannot be listed completely, or
/// a link standing where a directory would, ends the pass: it could hide a second folder of a
/// capture.
fn walk(
    scan: &mut Scan,
    root: &Path,
    rel: &str,
    dated: bool,
    depth: usize,
    control: &Control<'_>,
) -> Result<(), Stop> {
    let shown = if rel.is_empty() { "the library" } else { rel };
    let unlistable = |error: io::Error| -> Stop {
        if not_found(&error) {
            Stop::Yield(format!("{shown} changed while it was listed"))
        } else {
            uncertain(format!("{shown} cannot be listed completely: {error}"))
        }
    };
    if depth > MAX_DEPTH {
        return Err(uncertain(format!("{shown} is nested too deeply to list")));
    }
    let path = if rel.is_empty() {
        root.to_owned()
    } else {
        rel_path(root, rel)
    };
    let before = open_attributes(&path)
        .and_then(|file| Stat::of(&file))
        .map_err(unlistable)?;
    if !before.plain_directory() {
        return Err(uncertain(format!(
            "{shown} is a link, not a directory, and cannot be listed"
        )));
    }
    for entry in fs::read_dir(&path).map_err(unlistable)? {
        control.check()?;
        let entry = entry.map_err(unlistable)?;
        let attributes = {
            use std::os::windows::fs::MetadataExt;
            entry.metadata().map_err(unlistable)?.file_attributes()
        };
        if attributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            return Err(uncertain(format!(
                "a directory in {shown} has a name that is not text and cannot be checked"
            )));
        };
        let child = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        if attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(uncertain(format!(
                "{child} is a link, not a directory, and cannot be listed"
            )));
        }
        if let Some(id) = capture_dir_id(&name) {
            let exact = name
                .split_once('-')
                .is_some_and(|(_, text)| text == id.to_text());
            if dated && depth == 3 && exact {
                let folder = read_folder(root, &child, control)?;
                scan.placed.entry(id).or_default().push(folder);
            } else {
                scan.stray.entry(id).or_default().push(child.clone());
            }
        }
        let shaped = match depth {
            0 => digits(&name, 4),
            1 | 2 => digits(&name, 2),
            _ => false,
        };
        walk(scan, root, &child, dated && shaped, depth + 1, control)?;
    }
    let after = open_attributes(&path)
        .and_then(|file| Stat::of(&file))
        .map_err(unlistable)?;
    if after.identity != before.identity {
        return Err(Stop::Yield(format!("{shown} changed while it was listed")));
    }
    Ok(())
}

/// The captures that something in `tmp` is named for: a capture being written, a recording,
/// a recovery offer, an export or a discard in progress. Any name that starts with an id
/// counts, whatever follows it.
fn marked(root: &Path, control: &Control<'_>) -> Result<BTreeSet<CaptureId>, Stop> {
    let tmp = root.join("tmp");
    let unlistable = unreadable("tmp cannot be listed completely");
    match open_attributes(&tmp).and_then(|file| Stat::of(&file)) {
        Ok(stat) if stat.plain_directory() => {}
        Ok(_) => return Err(uncertain("tmp is not a plain directory")),
        Err(error) if not_found(&error) => return Ok(BTreeSet::new()),
        Err(error) => return Err(unlistable(error)),
    }
    let mut ids = BTreeSet::new();
    for entry in fs::read_dir(&tmp).map_err(&unlistable)? {
        control.check()?;
        let name = entry.map_err(&unlistable)?.file_name();
        if let Some(id) = name
            .to_str()
            .and_then(|name| name.split('.').next())
            .and_then(CaptureId::parse)
        {
            ids.insert(id);
        }
    }
    Ok(ids)
}

fn high_water(root: &Path) -> Result<Option<CaptureId>, Stop> {
    let mut file = match open_shared_read(&root.join("id-high-water")) {
        Ok(file) => file,
        Err(error) if not_found(&error) => return Ok(None),
        Err(error) => return Err(uncertain(format!("id-high-water: {error}"))),
    };
    let mut text = String::new();
    (&mut file)
        .take(128)
        .read_to_string(&mut text)
        .map_err(unreadable("id-high-water"))?;
    CaptureId::parse(text.trim())
        .map(Some)
        .ok_or_else(|| uncertain("id-high-water does not hold a capture id"))
}

// ---------------------------------------------------------------------------------------
// Ownership.

/// Exactly the names mdcap's writers give the files of a capture of this kind.
fn writer_names(kind: &CaptureKind) -> Option<&'static [&'static str]> {
    match kind {
        CaptureKind::Screenshot => Some(&[
            "original.png",
            "meta.txt",
            "pointer.png",
            "exact.png",
            "original.jxr",
            "objects.txt",
            "thumb.png",
        ]),
        CaptureKind::Recording => Some(&[
            crate::CLIP_FILE,
            "meta.txt",
            "cuts.txt",
            "cuts.txt.lock",
            "cuts.txt.corrupt",
            "strip.png",
            crate::THUMBNAIL,
            crate::THUMBNAIL_FAILURES,
            crate::LEGACY_THUMBNAIL_MARKER,
            crate::completion::THUMBNAIL_TIMEOUTS,
            crate::completion::THUMBNAIL_LOCK,
        ]),
        CaptureKind::Other(_) => None,
    }
}

/// The one value of `key` among `lines`; an error when the key is there twice.
fn single<'a>(
    lines: impl Iterator<Item = &'a str>,
    key: &str,
    place: &str,
) -> Result<Option<&'a str>, String> {
    let mut values = lines.filter_map(|line| line.strip_prefix(key)?.strip_prefix('='));
    let first = values.next();
    if values.next().is_some() {
        return Err(format!("{place} states {key} twice"));
    }
    Ok(first)
}

/// What the folder's own record says once it is verified.
struct Owned {
    /// The user closed the overlay themselves, and both the journal and `meta.txt` say so.
    user_cancelled: bool,
}

/// Whether this folder is the capture's, beyond doubt. See the module's "Ownership".
fn verify(root: &Path, capture: &Capture, folder: &Folder) -> Result<Owned, String> {
    let names = writer_names(&capture.kind).ok_or("the capture is of an unknown kind")?;
    if folder.unnamed != 0 {
        return Err("the folder holds an entry whose name is not text".into());
    }
    let mut identities = BTreeSet::new();
    for member in &folder.members {
        let name = &member.name;
        if !names.contains(&name.as_str()) {
            return Err(format!(
                "the folder holds {name:?}, which mdcap did not write"
            ));
        }
        if !member.stat.plain_file() {
            return Err(format!("{name} is not a plain file with a single name"));
        }
        if member.stat.readonly {
            return Err(format!("{name} is read-only"));
        }
        if member.stat.identity.0 != folder.dirs[3].0 || !identities.insert(member.stat.identity) {
            return Err(format!("{name} is not a file of this folder alone"));
        }
    }
    let meta = folder
        .members
        .iter()
        .find(|member| member.name == "meta.txt")
        .ok_or("the folder has no meta.txt")?;
    if meta.stat.size > MAX_STATE_BYTES {
        return Err("meta.txt is too large to be mdcap's".into());
    }
    let text = (|| {
        let mut file = open_shared_read(&rel_path(root, &folder.rel).join("meta.txt"))?;
        if Stat::of(&file)? != meta.stat {
            return Err(io::Error::other("it changed while it was read"));
        }
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        Ok(text)
    })()
    .map_err(|error: io::Error| format!("meta.txt cannot be verified: {error}"))?;
    let stated = |key| single(text.lines(), key, "meta.txt");
    if stated("id")? != Some(capture.id.to_text().as_str()) {
        return Err("meta.txt does not state this capture's id".into());
    }
    if stated("kind")? != Some(capture.kind.to_text()) {
        return Err("meta.txt does not state the journal's capture kind".into());
    }
    if stated("time_ms")? != Some(capture.time_ms.to_string().as_str()) {
        return Err("meta.txt does not state the journal's capture time".into());
    }
    let region = stated("region")?.ok_or("meta.txt states no region")?;
    match capture.kind {
        CaptureKind::Screenshot => {
            let committed = single(
                capture.extras.created.iter().map(String::as_str),
                "region",
                "the journal",
            )?
            .ok_or("the journal's record has no region: the capture predates verifiable records")?;
            if committed != region {
                return Err("meta.txt and the journal disagree about the region".into());
            }
        }
        _ => {
            let size: Vec<&str> = region.split(',').skip(2).collect();
            if size != [capture.width.to_string(), capture.height.to_string()] {
                return Err("meta.txt and the journal disagree about the region".into());
            }
        }
    }
    Ok(Owned {
        user_cancelled: capture.kind == CaptureKind::Screenshot
            && !capture.used
            && !capture.annotated
            && capture.copied_to.is_none()
            && capture.extras.used.iter().any(|field| field == USER_CANCEL)
            && text.lines().any(|line| line == USER_CANCEL),
    })
}

// ---------------------------------------------------------------------------------------
// The deletion intent.

/// What a member must still be for a deletion to unlink it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Expected {
    name: String,
    identity: Identity,
    size: u64,
    created: i64,
    written: i64,
    changed: i64,
}

impl Expected {
    fn matches(&self, stat: &Stat) -> bool {
        stat.plain_file()
            && stat.identity == self.identity
            && stat.size == self.size
            && stat.created == self.created
            && stat.written == self.written
            && stat.changed == self.changed
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Intent {
    id: CaptureId,
    kind: CaptureKind,
    root: Identity,
    rel: String,
    dirs: [Identity; 4],
    members: Vec<Expected>,
}

fn pair(identity: Identity) -> String {
    format!("{}:{}", identity.0, identity.1)
}

fn parse_pair(text: &str) -> Option<Identity> {
    let (volume, file) = text.split_once(':')?;
    let identity = (volume.parse().ok()?, file.parse().ok()?);
    (identity.1 != 0).then_some(identity)
}

impl Intent {
    fn new(id: CaptureId, kind: &CaptureKind, root: Identity, folder: &Folder) -> Intent {
        Intent {
            id,
            kind: kind.clone(),
            root,
            rel: folder.rel.clone(),
            dirs: folder.dirs,
            members: folder
                .members
                .iter()
                .map(|member| Expected {
                    name: member.name.clone(),
                    identity: member.stat.identity,
                    size: member.stat.size,
                    created: member.stat.created,
                    written: member.stat.written,
                    changed: member.stat.changed,
                })
                .collect(),
        }
    }

    fn encode(&self) -> String {
        use std::fmt::Write as _;
        let mut text = format!(
            "{INTENT_HEAD}\nid={}\nkind={}\nroot={}\npath={}\n",
            self.id,
            self.kind.to_text(),
            pair(self.root),
            self.rel
        );
        for dir in self.dirs {
            let _ = writeln!(text, "dir={}", pair(dir));
        }
        for member in &self.members {
            let _ = writeln!(
                text,
                "member={}\t{}\t{}\t{}\t{}\t{}",
                member.name,
                pair(member.identity),
                member.size,
                member.created,
                member.written,
                member.changed
            );
        }
        text
    }

    /// Read an intent. Only text that this version would write for it is accepted.
    fn parse(body: &str) -> Option<Intent> {
        let mut lines = body.lines();
        if lines.next()? != INTENT_HEAD {
            return None;
        }
        let mut field = |key: &str| lines.next()?.strip_prefix(key)?.strip_prefix('=');
        let id = CaptureId::parse(field("id")?)?;
        let kind = CaptureKind::parse(field("kind")?);
        let names = writer_names(&kind)?;
        let root = parse_pair(field("root")?)?;
        let rel = field("path")?.to_owned();
        reserved_path(&rel, id)?;
        let mut dirs = [(0, 0); 4];
        for slot in &mut dirs {
            *slot = parse_pair(field("dir")?)?;
        }
        let mut members = Vec::new();
        let mut seen = BTreeSet::new();
        let mut identities = BTreeSet::new();
        for line in lines {
            let parts: Vec<&str> = line.strip_prefix("member=")?.split('\t').collect();
            let [name, identity, size, created, written, changed] = parts.as_slice() else {
                return None;
            };
            let identity = parse_pair(identity)?;
            if !names.contains(name) || !seen.insert(*name) || !identities.insert(identity) {
                return None;
            }
            members.push(Expected {
                name: (*name).to_owned(),
                identity,
                size: size.parse().ok()?,
                created: created.parse().ok()?,
                written: written.parse().ok()?,
                changed: changed.parse().ok()?,
            });
        }
        let intent = Intent {
            id,
            kind,
            root,
            rel,
            dirs,
            members,
        };
        (intent.encode() == body).then_some(intent)
    }
}

fn read_intent(root: &Path) -> Result<Option<Intent>, Stop> {
    match read_state(root, INTENT_FILE)? {
        Some(body) => Intent::parse(&body).map(Some).ok_or_else(|| {
            uncertain("the pending deletion in retention-intent is not one this version wrote")
        }),
        None => Ok(None),
    }
}

/// Unlink what a committed intent names, and nothing else.
///
/// The folder is reached through directories with the identities the intent recorded. Every
/// member still present is opened, denying writers, and compared with the intent before the
/// first unlink; a missing member is tolerated, and a new or different one ends the pass with
/// nothing unlinked in this attempt.
fn execute(root: &Path, intent: &Intent, control: &Control<'_>) -> Result<(), Stop> {
    let pending = |what: String| {
        uncertain(format!(
            "the deletion of {} is pending and was stopped: {what}",
            intent.id
        ))
    };
    let mut path = root.to_owned();
    let mut day = None;
    for (index, part) in intent.rel.split('/').take(3).enumerate() {
        path.push(part);
        let access = if index == 2 { GENERIC_WRITE.0 } else { 0 };
        let directory = match open_directory(&path, access, ALL) {
            Ok(directory) => directory,
            // Without its parent the folder is not there either.
            Err(error) if not_found(&error) => return Ok(()),
            Err(error) => return Err(pending(format!("{part}: {error}"))),
        };
        let stat = Stat::of(&directory).map_err(|error| pending(error.to_string()))?;
        if !stat.plain_directory() || stat.identity != intent.dirs[index] {
            return Err(pending(format!("the directory {part} was replaced")));
        }
        day = Some(directory);
    }
    let day = day.ok_or_else(|| pending("the intent names no directory".into()))?;
    path.push(intent.rel.rsplit('/').next().unwrap_or_default());
    let leaf = match open_directory(&path, DELETE.0, FILE_SHARE_READ.0) {
        Ok(leaf) => Some(leaf),
        Err(error) if not_found(&error) => None,
        Err(error) => return Err(pending(format!("the folder cannot be opened: {error}"))),
    };
    if let Some(leaf) = leaf {
        let stat = Stat::of(&leaf).map_err(|error| pending(error.to_string()))?;
        if !stat.plain_directory() || stat.identity != intent.dirs[3] {
            return Err(pending("the folder was replaced".into()));
        }
        let listed = || -> Result<Vec<String>, Stop> {
            let mut names = Vec::new();
            for entry in fs::read_dir(&path).map_err(|error| pending(error.to_string()))? {
                let name = entry
                    .map_err(|error| pending(error.to_string()))?
                    .file_name()
                    .into_string()
                    .map_err(|_| pending("the folder holds a new entry".into()))?;
                if !intent.members.iter().any(|member| member.name == name) {
                    return Err(pending(format!("the folder holds a new entry {name:?}")));
                }
                names.push(name);
            }
            Ok(names)
        };
        let names = listed()?;
        let mut files = Vec::new();
        for member in &intent.members {
            if !names.contains(&member.name) {
                continue;
            }
            let file = OpenOptions::new()
                .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
                .share_mode(FILE_SHARE_READ.0)
                .custom_flags(NO_FOLLOW)
                .open(path.join(&member.name))
                .map_err(|error| pending(format!("{}: {error}", member.name)))?;
            let stat = Stat::of(&file).map_err(|error| pending(error.to_string()))?;
            if !member.matches(&stat) {
                return Err(pending(format!("{} was replaced or changed", member.name)));
            }
            files.push(file);
        }
        if listed()?.len() != files.len() {
            return Err(pending("the folder changed while it was checked".into()));
        }
        (control.step)(Step::Verified)?;
        for file in files {
            delete_on_close(&file).map_err(|error| pending(error.to_string()))?;
            drop(file);
            (control.step)(Step::File)?;
        }
        delete_on_close(&leaf)
            .map_err(|error| pending(format!("the folder cannot be removed: {error}")))?;
        drop(leaf);
        (control.step)(Step::Directory)?;
    }
    sync_directory_handle(&day).map_err(|error| pending(error.to_string()))?;
    (control.step)(Step::Flushed)
}

// ---------------------------------------------------------------------------------------
// The pass.

fn pass(
    root: &Path,
    limits: Limits,
    control: &Control<'_>,
    report: &mut Report,
) -> Result<(), Stop> {
    control.check()?;
    let root = std::path::absolute(root).map_err(unreadable("the library path"))?;
    let root = root.as_path();
    let pin = match open_directory(root, 0, ALL) {
        Ok(pin) => pin,
        Err(error) if not_found(&error) => return Ok(()),
        Err(error) => return Err(uncertain(format!("the library cannot be opened: {error}"))),
    };
    let root_stat = Stat::of(&pin).map_err(unreadable("the library"))?;
    if !root_stat.plain_directory() {
        return Err(uncertain("the library is a link, not a directory"));
    }
    if stable_file_identity(&pin) != Some(root_stat.identity) {
        return Err(uncertain(
            "the library's volume has no stable file identities; nothing is deleted",
        ));
    }
    let root_id = root_stat.identity;

    let Some(journal) = read_journal(root)? else {
        return match read_state(root, INTENT_FILE)? {
            Some(_) => Err(uncertain(
                "a deletion is pending but the library has no journal",
            )),
            None => Ok(()),
        };
    };

    // One cleaner at a time. Only cleaners ever open this file.
    let worker = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(ALL)
        .custom_flags(NO_FOLLOW)
        .open(root.join(WORKER_FILE))
        .map_err(unreadable("the cleaner's own lock"))?;
    if !Stat::of(&worker)
        .map_err(unreadable("the cleaner's own lock"))?
        .plain_file()
    {
        return Err(uncertain("the cleaner's own lock is not a plain file"));
    }
    match worker.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            return Err(Stop::Yield("another cleanup pass is running".into()));
        }
        Err(fs::TryLockError::Error(error)) => {
            return Err(uncertain(format!("the cleaner's own lock: {error}")));
        }
    }

    let intent = read_intent(root)?;
    let newest_ms = journal
        .replayed
        .highest_id
        .into_iter()
        .chain(high_water(root)?)
        .max()
        .map_or(0, CaptureId::time_ms);
    let now = trusted_now(root, control.env, newest_ms)?;
    let marked = marked(root, control)?;
    let mut scan = Scan::default();
    walk(&mut scan, root, "", true, 0, control)?;

    // Everything is verified. First settle the deletion an earlier pass left.
    if let Some(intent) = intent {
        if intent.root != root_id {
            return Err(uncertain(
                "the pending deletion belongs to another library directory",
            ));
        }
        if journal.replayed.get(intent.id).is_some() {
            // The journal never committed it, so nothing was unlinked.
            remove_state(root, INTENT_FILE).map_err(unreadable("retention-intent"))?;
        } else if journal.deleted.contains(&intent.id) {
            (control.step)(Step::Replay)?;
            execute(root, &intent, control)?;
            remove_state(root, INTENT_FILE).map_err(unreadable("retention-intent"))?;
            (control.step)(Step::Complete)?;
            report.deleted.push(intent.id);
        } else {
            return Err(uncertain(
                "the pending deletion names a capture the journal does not know",
            ));
        }
    }

    // Decide. Captures that are held back are never opened; the others are verified now and
    // again immediately before they are deleted.
    let captures = &journal.replayed.captures;
    let mut entries = Vec::with_capacity(captures.len());
    let mut counted = BTreeSet::new();
    for (index, capture) in captures.iter().enumerate() {
        control.check()?;
        let located = scan.folder(capture.id);
        let mut bytes = 0u64;
        for folder in scan.placed.get(&capture.id).into_iter().flatten() {
            for member in &folder.members {
                if counted.insert(member.stat.identity) {
                    bytes = bytes.saturating_add(member.stat.allocated);
                }
            }
        }
        let time_ms = capture.time_ms.max(capture.id.time_ms());
        let held = index < KEEP_NEWEST
            || marked.contains(&capture.id)
            || time_ms > now
            || (capture.kind == CaptureKind::Recording
                && (capture.finished.is_none()
                    || (capture.copied_to.is_none()
                        && capture
                            .extras
                            .finished
                            .iter()
                            .any(|field| field == crate::completion::EXPORT_OWED))));
        let owned = if held || capture.starred {
            None
        } else {
            match located.and_then(|folder| verify(root, capture, folder)) {
                Ok(owned) => Some(owned),
                Err(reason) => {
                    report.keep(capture.id, &reason);
                    None
                }
            }
        };
        entries.push(Entry::new(
            capture.id,
            time_ms,
            bytes,
            capture.starred,
            !owned.as_ref().is_some_and(|owned| owned.user_cancelled),
            owned.is_none(),
        ));
    }
    let planned = plan(&entries, limits, now);
    report.still_over = planned.still_over;

    let mut stamp = journal.stamp;
    let mut delete = |id: CaptureId, report: &mut Report| -> Result<(), Stop> {
        control.check()?;
        if report.deleted.len() >= control.max {
            return Err(Stop::Yield(
                "the pass reached its deletion count; the rest waits for the next".into(),
            ));
        }
        let (Some(capture), Ok(scanned)) = (journal.replayed.get(id), scan.folder(id)) else {
            return Ok(());
        };
        // Decide on what is on disk now, not on what the listing saw.
        let folder = read_folder(root, &scanned.rel, control)?;
        if folder != *scanned {
            report.keep(id, "the folder changed during the pass");
            return Ok(());
        }
        if let Err(reason) = verify(root, capture, &folder) {
            report.keep(id, &reason);
            return Ok(());
        }
        if self::marked(root, control)?.contains(&id) {
            report.keep(id, "the capture is in use");
            return Ok(());
        }
        let intent = Intent::new(id, &capture.kind, root_id, &folder);
        (control.step)(Step::BeforeIntent)?;
        write_state(root, INTENT_FILE, &intent.encode())
            .map_err(unreadable("the deletion intent cannot be written"))?;
        (control.step)(Step::Intent)?;
        match append_deleted(root, stamp, id, control) {
            Ok(after) => stamp = after,
            Err(Append::NotWritten(stop)) => {
                // The capture is still live. Without this the next pass drops the intent.
                let _ = remove_state(root, INTENT_FILE);
                return Err(stop);
            }
            Err(Append::Unknown(stop)) => return Err(stop),
        }
        (control.step)(Step::Journaled)?;
        execute(root, &intent, control)?;
        remove_state(root, INTENT_FILE).map_err(unreadable("retention-intent"))?;
        (control.step)(Step::Complete)?;
        report.deleted.push(id);
        Ok(())
    };
    for id in &planned.ids {
        delete(*id, report)?;
    }

    // Low disk: only with a size limit set, oldest first, and only while the volume is still
    // short when asked again before each deletion.
    if limits.max_bytes != 0 {
        let mut rest: Vec<&Entry> = entries
            .iter()
            .filter(|entry| {
                !entry.starred
                    && !entry.unfinished
                    && now.saturating_sub(entry.time_ms) >= limits.min_age_ms
                    && !planned.ids.contains(&entry.id)
            })
            .collect();
        rest.sort_by_key(|entry| (entry.time_ms, entry.id));
        let free = || {
            control
                .env
                .space
                .free_bytes(root)
                .map_err(unreadable("free space cannot be read"))
        };
        report.low_disk = free()? < START_FREE_BYTES;
        for entry in rest {
            control.check()?;
            if free()? >= START_FREE_BYTES {
                break;
            }
            delete(entry.id, report)?;
        }
    }
    drop(pin);
    Ok(())
}

#[cfg(test)]
#[path = "retention_tests.rs"]
mod tests;
