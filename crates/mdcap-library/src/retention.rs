//! The library cleaner: the only code that deletes captures the user did not ask to delete.
//! [`delete`] and [`delete_all`] are the deletions the user did ask for; they go the same way
//! through the same checks, for the captures named and no others (see `retention/user.rs`).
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
//! 7. Decide, then delete oldest first. Each capture is read again from disk and verified
//!    immediately before its deletion.
//!
//! **Ownership.** A folder is deleted only when it is the single folder in the library named
//! for the capture's id, at `YYYY\MM\DD\HHMMSS-<id>`; its `meta.txt` states the same id, kind
//! and time as the journal's checksummed `created` record and the same rectangle; and every
//! entry in it is a plain, single-link file with exactly a name mdcap's writers use for that
//! kind of capture. Anything else keeps the capture and is reported. Such a capture is "not
//! managed": cleanup will never delete it, so its bytes are left out of the size the limit
//! applies to, and are reported instead.
//!
//! **What is deleted.** Age: every managed capture over its own age. Size and low disk: the
//! oldest managed captures, in order, and never past an older capture that had to be kept
//! for a cause. Low disk only when deleting everything reachable would lift the volume over
//! the recorder's guard, asking for the free space again before each deletion.
//!
//! **A deletion** is, in this order:
//!
//! 1. Open the folder and every member, denying writers, and compare each with what was just
//!    read: file identity, size and the three times. Anything that does not fit keeps the
//!    capture, with nothing written.
//! 2. Write the intent (those identities, sizes and times) and flush it.
//! 3. Append the journal's `deleted` record and flush it. This is the commit.
//! 4. Unlink through the handles of step 1, which were held all along; flush the parent.
//! 5. Remove the intent.
//!
//! Without a crash nothing can be refused after the commit except a new file created in the
//! folder in the meantime, which no handle prevents. A process killed between 2 and 3 leaves
//! an intent the journal never committed; the next pass drops it, and nothing was unlinked.
//! Killed after 3, the next pass opens and compares again, tolerating members that are
//! already gone, and finishes.
//!
//! **A committed deletion whose folder has changed is given up**, not retried for ever: the
//! intent is dropped, the remaining files are left exactly as they are, and the pass goes on.
//! The journal's `deleted` record stands. It cannot be taken back (a journal never brings a
//! deleted id back, and a second `created` is damage to every reader), and it need not be:
//! the record was true of the folder that was verified when it was written, and some of that
//! folder may already be unlinked. What is on disk now is someone's later change, which is
//! theirs to keep. Dropping the intent is a single unlink: killed before it, the next pass
//! compares again and arrives at the same place; after it, the folder is one of the
//! "folders of deleted captures still on disk" that every pass counts and never touches.
//! A member that merely cannot be opened now (it is open elsewhere) is not a change: the
//! deletion stays pending and is tried again.
//!
//! **Foreground work never waits for this.** No foreground role takes a lock, a lease or a file
//! operation on the cleaner's behalf. The cleaner opens everything it shares with them (the
//! library's directories, the journal) with full sharing, reads other captures by attributes
//! only, never opens the files of the five newest captures or of a capture with a marker, and
//! holds the shared journal lock only for one unflushed append, taken with a try-lock and
//! made at normal priority.
//!
//! **Whether to clean at all is not decided here.** The caller has the user's explicit decision
//! (`mdcap_settings::Cleanup::On`) with the limits; the pass asks before every deletion whether
//! it still stands. [`preview`] answers what would go before the user decides.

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
    System::{
        SystemInformation::GetTickCount64,
        Threading::{
            GetCurrentProcess, PROCESS_MODE_BACKGROUND_BEGIN, PROCESS_MODE_BACKGROUND_END,
            SetPriorityClass,
        },
    },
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
/// A step of the clock beyond this, across a restart, makes the new baseline hold longer.
const CLOCK_LONG_GAP_MS: u64 = 30 * DAY_MS;
/// How long a baseline must hold after such a step.
pub const CLOCK_LONG_HOLD_MS: u64 = 60 * 60 * 1000;

const MAX_JOURNAL_BYTES: u64 = 256 * 1024 * 1024;
const MAX_STATE_BYTES: u64 = 1024 * 1024;
const MAX_DEPTH: usize = 12;
const MAX_KEPT: usize = 8;

/// The pending deletion, in the library's root.
pub const INTENT_FILE: &str = "retention-intent";
/// The clock baseline, in the library's root.
pub const CLOCK_FILE: &str = "retention-clock";
/// What the last pass found, in the library's root. See [`read_status`].
pub const STATUS_FILE: &str = "retention-status";
const WORKER_FILE: &str = "retention-worker.lock";

const INTENT_HEAD: &str = "mdcap-retention-intent 1";
const CLOCK_HEAD: &str = "mdcap-retention-clock 2";
const STATUS_HEAD: &str = "mdcap-retention-status 3";
/// The first version, without the held captures, the clock mark or the deferrals. A library
/// keeps the last status it was given, so this one is still read.
const STATUS_HEAD_1: &str = "mdcap-retention-status 1";
/// The second version (0.3.0 and 0.4.0): the first, then the held captures. Still read.
const STATUS_HEAD_2: &str = "mdcap-retention-status 2";
/// The most held captures the status names one by one; it counts all of them.
const MAX_HELD_LISTED: usize = 1000;

/// Why a capture is held for an annotation file that a drawing save left: the editor's
/// staging slot is in use, or the overlay's objects wait for their selection record.
pub const INTERRUPTED_SAVE: &str = "interrupted drawing save";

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
    /// Whether the user's decision to clean, with these limits, still stands. Asked before
    /// every deletion and again before it is written: turning cleanup off or changing a limit ends a pass under way.
    pub decided: &'a dyn Fn() -> bool,
}

/// The system's elapsed time since it started, in milliseconds.
pub fn uptime_ms() -> u64 {
    // SAFETY: GetTickCount64 only reads the system's tick counter.
    unsafe { GetTickCount64() }
}

/// How a pass ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Outcome {
    /// It ran to its end.
    #[default]
    Done,
    /// It made way for foreground work, a busy journal or another cleaner. Nothing is wrong
    /// and nothing is worth telling the user.
    Foreground,
    /// It used up its time or its deletion count; the rest waits for the next pass.
    OutOfBudget,
    /// The clock baseline is new and not trusted yet: the expected state after a first pass,
    /// a restart or a confirmed clock. Nothing is wrong.
    Waiting,
    /// Something could not be verified. Nothing more was deleted.
    Uncertain,
}

/// A capture cleanup keeps for good until something settles it, and the file that keeps it.
///
/// Nothing expires it: cleanup never deletes a file it cannot prove mdcap wrote, and an
/// annotation file no record commits may be the only copy of a drawing. Settings lists these
/// so that the user can open the capture (which settles a committed save) or delete it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub id: CaptureId,
    /// The file in the capture's folder that holds it.
    pub file: String,
    /// Why, in words for the user: [`INTERRUPTED_SAVE`].
    pub reason: String,
}

/// What one pass did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// The captures deleted, in order.
    pub deleted: Vec<CaptureId>,
    /// What the captures this pass chose and deleted occupied.
    pub deleted_bytes: u64,
    /// How many of them were over no limit and went because the disk was low.
    pub deleted_for_low_disk: usize,
    /// How the pass ended.
    pub outcome: Outcome,
    /// Why the pass ended before its end, if it did.
    pub stopped: Option<String>,
    /// Why single captures were kept, the first few.
    pub kept: Vec<String>,
    /// How many captures were kept for a reason in `kept`.
    pub skipped: usize,
    /// Every capture held by an interrupted drawing save.
    pub held: Vec<Held>,
    /// How many captures cleanup cannot manage because their folder is not provably theirs.
    /// Their bytes are not part of the size the limit applies to.
    pub unmanaged: usize,
    /// The bytes those captures occupy.
    pub unmanaged_bytes: u64,
    /// Folders still on disk that are named for a capture the journal says is deleted.
    /// They are counted and never touched.
    pub orphans: usize,
    /// A deletion an earlier, killed pass had committed and that was given up because the
    /// folder had changed since: the capture's id and what changed. Its files were left.
    pub abandoned: Option<String>,
    /// Whether free space was below the recorder's start guard.
    pub low_disk: bool,
    /// Whether free space was low but everything deletable together could not lift it over
    /// the guard, so nothing was deleted for it.
    pub low_disk_unreachable: bool,
    /// Whether the library stays over its size limit after everything deletable is gone.
    pub still_over: bool,
    /// Whether the directory held a library with a journal at all.
    pub examined: bool,
}

impl Report {
    /// Whether the pass ended because something was uncertain.
    pub fn uncertain(&self) -> bool {
        self.outcome == Outcome::Uncertain
    }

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
    /// The clock baseline is new and has not held yet.
    Waiting(String),
    /// Foreground work, a busy or changed journal, another cleaner.
    Foreground(String),
    /// The pass's time or deletion count is used up.
    Budget(String),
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
    Opened,
    Intent,
    Locked,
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
    /// Decide only: nothing is written, locked or deleted. See [`preview`].
    preview: bool,
}

impl Control<'_> {
    fn check(&self) -> Result<(), Stop> {
        if (self.env.foreground)() {
            return Err(Stop::Foreground("a foreground mdcap role is active".into()));
        }
        if Instant::now() >= self.deadline {
            return Err(Stop::Budget("the pass ran out of time".into()));
        }
        Ok(())
    }
}

fn wall_ms() -> Option<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|now| u64::try_from(now.as_millis()).ok())
}

/// One pass with the real clock and the real foreground signal. The caller has the user's
/// decision to clean with exactly these limits; `decided` says whether it still stands.
pub fn clean(
    root: &Path,
    limits: Limits,
    space: &dyn FreeSpace,
    decided: &dyn Fn() -> bool,
) -> Report {
    let Some(now_ms) = wall_ms() else {
        return Report {
            stopped: Some("the system clock cannot be read".into()),
            outcome: Outcome::Uncertain,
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
            decided,
        },
    )
}

/// What the first passes with these limits would delete. See [`preview`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Preview {
    pub captures: usize,
    /// What they occupy on disk.
    pub bytes: u64,
    /// How many of them would go only because the disk is low, and not for a limit.
    pub low_disk: usize,
    /// Whether the library would still be over its size limit without them.
    pub still_over: bool,
}

/// How long [`preview`] may work before it gives up.
const PREVIEW_BUDGET: Duration = Duration::from_secs(20);

/// Answers what cleanup would delete now, for the user to see before turning it on.
///
/// It is the pass itself, up to and including its choice, so the two cannot disagree; every
/// deletion is only counted. It writes nothing at all: no clock baseline, no status, no lock
/// and no intent, and a deletion an earlier pass left pending is not finished. It takes the
/// clock as it is, so a wrong clock gives a wrong count but never a deletion. All that is over
/// the limits is counted, also what several passes would share, and so is what would go for
/// low disk space, as if each counted capture had freed its bytes.
pub fn preview(root: &Path, limits: Limits) -> io::Result<Preview> {
    let now_ms = wall_ms().ok_or_else(|| io::Error::other("the system clock cannot be read"))?;
    preview_at(root, limits, now_ms, &crate::SystemFreeSpace)
}

fn preview_at(
    root: &Path,
    limits: Limits,
    now_ms: u64,
    space: &dyn FreeSpace,
) -> io::Result<Preview> {
    let mut report = Report::default();
    let control = Control {
        env: &Env {
            now_ms,
            uptime_ms: uptime_ms(),
            space,
            foreground: &|| false,
            decided: &|| false,
        },
        deadline: Instant::now() + PREVIEW_BUDGET,
        max: usize::MAX,
        step: &|_| Ok(()),
        preview: true,
    };
    match pass(root, limits, &control, &mut report) {
        Ok(()) => Ok(Preview {
            captures: report.deleted.len(),
            bytes: report.deleted_bytes,
            low_disk: report.deleted_for_low_disk,
            still_over: report.still_over,
        }),
        Err(
            Stop::Uncertain(why) | Stop::Waiting(why) | Stop::Foreground(why) | Stop::Budget(why),
        ) => Err(io::Error::other(why)),
    }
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
            preview: false,
        },
    )
}

fn run(root: &Path, limits: Limits, control: &Control<'_>) -> Report {
    let mut report = Report::default();
    let (outcome, why) = match pass(root, limits, control, &mut report) {
        Ok(()) => (Outcome::Done, None),
        Err(Stop::Uncertain(why)) => (Outcome::Uncertain, Some(why)),
        Err(Stop::Waiting(why)) => (Outcome::Waiting, Some(why)),
        Err(Stop::Foreground(why)) => (Outcome::Foreground, Some(why)),
        Err(Stop::Budget(why)) => (Outcome::OutOfBudget, Some(why)),
    };
    report.outcome = outcome;
    report.stopped = why;
    // What the pass found is kept for the user interface. A pass that made way for
    // foreground work does nothing more, and leaves the last status as it is.
    if report.examined && outcome != Outcome::Foreground {
        let status = Status::of(&report, control.env.now_ms);
        let root = std::path::absolute(root).unwrap_or_else(|_| root.to_owned());
        if let Err(error) = write_state(&root, STATUS_FILE, &status.encode())
            && outcome != Outcome::Uncertain
        {
            report.outcome = Outcome::Uncertain;
            report.stopped = Some(format!("the cleanup status cannot be written: {error}"));
        }
    } else if outcome == Outcome::Foreground {
        // A pass that made way for foreground work found nothing out, so what the last
        // pass found stays. Only the holding off itself is counted, in a status this
        // library already has: cleanup that always has to hold off must not read "ok".
        let root = std::path::absolute(root).unwrap_or_else(|_| root.to_owned());
        if let Ok(Some(last)) = read_status(&root) {
            let status = Status {
                deferred: last.deferred.saturating_add(1),
                deferred_since_ms: if last.deferred == 0 {
                    control.env.now_ms
                } else {
                    last.deferred_since_ms
                },
                ..last
            };
            // Best effort: nothing foreground waits for this, and nothing depends on it.
            let _ = write_state(&root, STATUS_FILE, &status.encode());
        }
    }
    report
}

/// Run the journal-locked section at normal priority.
///
/// The role runs in background mode, where the system may starve it of processor and disk
/// time for long stretches. Holding the shared journal lock in that state would make a
/// foreground writer wait on a starved process, so background mode is left before the lock
/// is tried and entered again once it is released.
struct NormalPriority(bool);

impl NormalPriority {
    fn enter() -> Self {
        // SAFETY: the mode is changed on the current process's pseudo-handle. The call fails,
        // harmlessly, when the process is not in background mode.
        Self(unsafe { SetPriorityClass(GetCurrentProcess(), PROCESS_MODE_BACKGROUND_END) }.is_ok())
    }
}

impl Drop for NormalPriority {
    fn drop(&mut self) {
        if self.0 {
            let _ = enter_background();
        }
    }
}

/// Put the process in background mode: low processor, disk and memory priority.
pub fn enter_background() -> io::Result<()> {
    // SAFETY: the mode is changed on the current process's pseudo-handle.
    unsafe { SetPriorityClass(GetCurrentProcess(), PROCESS_MODE_BACKGROUND_BEGIN) }
        .map_err(io::Error::from)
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
    /// How long this baseline must hold before it is trusted.
    hold: u64,
    /// The time of the newest capture when a person confirmed the clock: captures up to it
    /// may lie in the clock's future without the clock being called wrong.
    acknowledged: u64,
}

impl Clock {
    fn encode(&self) -> String {
        format!(
            "{CLOCK_HEAD}\nwall={}\nuptime={}\nverified={}\ntrusted={}\nhold={}\nacknowledged={}\n",
            self.wall,
            self.uptime,
            u8::from(self.verified),
            self.trusted,
            self.hold,
            self.acknowledged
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
            hold: number("hold")?,
            acknowledged: number("acknowledged")?,
        };
        (clock.encode() == body).then_some(clock)
    }
}

const CONFIRM_HINT: &str = "if the clock is right, confirm it (mdcap-app clean --confirm-clock)";

/// The time the rule may use, or the reason the clock is not trusted yet.
///
/// A wall clock is trusted only while it agrees with a baseline that an earlier pass wrote
/// plus the system's elapsed time since, and that baseline has held for its hold time within
/// one run of the system. A first pass, a restart and a stepped clock each record a new
/// baseline and wait: the expected states, not errors. How long the computer was off does not
/// matter by itself; a step of more than thirty days only lengthens the hold from ten minutes
/// to an hour, so that the system's own time synchronisation can correct a wrong clock first.
///
/// What is refused as wrong, without replacing the baseline, so that repeating the pass
/// cannot ratify it: a clock behind the last trusted time, and a clock behind the newest
/// capture. A person confirms the clock to leave that state ([`confirm_clock`]).
///
/// Not detectable from this computer alone: a clock that is wrong forwards and stays so for
/// the whole hold. It reads exactly like a computer that was switched off.
fn trusted_now(root: &Path, env: &Env<'_>, newest_ms: u64) -> Result<u64, Stop> {
    let now = env.now_ms;
    let stored = match read_state(root, CLOCK_FILE)? {
        Some(body) => Some(Clock::parse(&body).ok_or_else(|| {
            uncertain(format!(
                "{CLOCK_FILE} is not a baseline this version wrote; {CONFIRM_HINT}"
            ))
        })?),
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
            hold: CLOCK_HOLD_MS,
            acknowledged: 0,
        })?;
        return Err(Stop::Waiting(format!(
            "first pass: the clock baseline was recorded; cleanup starts once it has held {} \
             minutes",
            CLOCK_HOLD_MS / 60_000
        )));
    };
    if newest_ms > now && newest_ms > stored.acknowledged {
        return Err(uncertain(format!(
            "the system clock is behind the newest capture; {CONFIRM_HINT}"
        )));
    }
    let behind = || {
        uncertain(format!(
            "the system clock is behind the last verified cleanup; {CONFIRM_HINT}"
        ))
    };
    let predicted = env
        .uptime_ms
        .checked_sub(stored.uptime)
        .map(|elapsed| (elapsed, stored.wall.saturating_add(elapsed)));
    if let Some((elapsed, predicted)) = predicted
        && now.abs_diff(predicted) <= CLOCK_DRIFT_MS + elapsed / 10_000
    {
        if !stored.verified && elapsed < stored.hold {
            return Err(Stop::Waiting(format!(
                "the clock baseline is {} minutes old; cleanup starts once it has held {} minutes",
                elapsed / 60_000,
                stored.hold / 60_000
            )));
        }
        // Never move the trusted time on by more than the system's own elapsed time.
        let policy = now.min(predicted);
        if policy < stored.trusted {
            return Err(behind());
        }
        record(Clock {
            wall: policy,
            uptime: env.uptime_ms,
            verified: true,
            trusted: policy,
            hold: CLOCK_HOLD_MS,
            acknowledged: stored.acknowledged,
        })?;
        return Ok(policy);
    }
    if now < stored.trusted {
        return Err(behind());
    }
    let moved = if stored.trusted == 0 {
        0
    } else {
        now - stored.trusted
    };
    let hold = if moved > CLOCK_LONG_GAP_MS {
        CLOCK_LONG_HOLD_MS
    } else {
        CLOCK_HOLD_MS
    };
    record(Clock {
        wall: now,
        uptime: env.uptime_ms,
        verified: false,
        trusted: stored.trusted,
        hold,
        acknowledged: stored.acknowledged,
    })?;
    Err(Stop::Waiting(format!(
        "restart or clock change ({} days since the last cleanup): a new clock baseline was \
         recorded; cleanup starts once it has held {} minutes",
        moved / DAY_MS,
        hold / 60_000
    )))
}

/// Record that a person has confirmed the system clock: a fresh baseline replaces the stored
/// one, whatever state it was in. Nothing is trusted at once; the baseline still has to hold
/// ten minutes like any other, so the next passes wait and then clean.
///
/// Captures dated after the confirmed time (taken while the clock was wrong) no longer make
/// the clock count as wrong; each of them is simply kept until its own time has passed.
pub fn confirm_clock(root: &Path) -> io::Result<String> {
    let now = wall_ms().ok_or_else(|| io::Error::other("the system clock cannot be read"))?;
    confirm_clock_at(root, now, uptime_ms())
}

fn confirm_clock_at(root: &Path, now_ms: u64, uptime_ms: u64) -> io::Result<String> {
    let said = |stop: Stop| match stop {
        Stop::Uncertain(why) | Stop::Waiting(why) | Stop::Foreground(why) | Stop::Budget(why) => {
            io::Error::other(why)
        }
    };
    let root = std::path::absolute(root)?;
    if !Stat::of(&open_directory(&root, 0, ALL)?)?.plain_directory() {
        return Err(io::Error::other("the library is a link, not a directory"));
    }
    // Only a library gets a clock baseline: a directory with a journal of this version, as
    // one plain file. Damaged lines further down do not stand in the way of confirming the
    // clock; a directory that is something else is left without any file of ours.
    let not_library =
        || io::Error::other("this directory is not an mdcap library; nothing was written");
    let journal_file = match open_shared_read(&root.join("journal.txt")) {
        Ok(file) => file,
        Err(error) if not_found(&error) => return Err(not_library()),
        Err(error) => return Err(error),
    };
    if !Stat::of(&journal_file)?.plain_file() {
        return Err(not_library());
    }
    let mut bytes = Vec::new();
    (&journal_file)
        .take(MAX_JOURNAL_BYTES + 1)
        .read_to_end(&mut bytes)?;
    drop(journal_file);
    let replayed = journal::replay(&String::from_utf8_lossy(&bytes));
    if replayed.version != Some(journal::VERSION) {
        return Err(not_library());
    }
    let _worker = lock_worker(&root).map_err(said)?;
    let journal = replayed.highest_id;
    let newest = journal
        .into_iter()
        .chain(high_water(&root).ok().flatten())
        .max()
        .map_or(0, CaptureId::time_ms);
    let clock = Clock {
        wall: now_ms,
        uptime: uptime_ms,
        verified: false,
        trusted: 0,
        hold: CLOCK_HOLD_MS,
        acknowledged: if newest > now_ms { newest } else { 0 },
    };
    write_state(&root, CLOCK_FILE, &clock.encode())?;
    let said = format!(
        "the clock was confirmed; cleanup starts once it has held {} minutes",
        CLOCK_HOLD_MS / 60_000
    );
    // The interface stops showing a clock refusal at once; the counts of the last pass
    // stay. A pass that stopped for any other reason is not the clock's to clear: that
    // status is left exactly as it is, and the next pass speaks for itself.
    if let Ok(Some(last)) = read_status(&root)
        && (last.outcome != Outcome::Uncertain || last.clock)
    {
        let status = Status {
            time_ms: now_ms,
            outcome: Outcome::Waiting,
            reason: said.clone(),
            clock: false,
            ..last
        };
        write_state(&root, STATUS_FILE, &status.encode())?;
    }
    Ok(said)
}

// ---------------------------------------------------------------------------------------
// The status a pass leaves for the user interface.

/// What the last pass that had something to say found. See [`read_status`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    /// When the pass ran, in milliseconds since the Unix epoch.
    pub time_ms: u64,
    /// How it ended. Never [`Outcome::Foreground`]: such a pass leaves the status alone.
    pub outcome: Outcome,
    /// Why it ended early; empty when it ran to its end.
    pub reason: String,
    /// How many captures it deleted.
    pub deleted: u64,
    /// How many captures it kept for a cause of their own.
    pub kept: u64,
    /// How many captures cleanup cannot manage, and the bytes they occupy.
    pub unmanaged: u64,
    /// See `unmanaged`.
    pub unmanaged_bytes: u64,
    /// Folders left on disk of captures the journal says are deleted.
    pub orphans: u64,
    /// Whether the library stays over its size limit.
    pub still_over: bool,
    /// Whether free space was below the recorder's start guard.
    pub low_disk: bool,
    /// Whether the pass stopped because the clock is not trusted and a person can confirm
    /// it ([`confirm_clock`]). Any other stop needs something else.
    pub clock: bool,
    /// How many passes since this one have made way for foreground work without getting
    /// to look at anything. The rest of the status is still the last pass that did.
    pub deferred: u64,
    /// When the first of those was, in milliseconds since the Unix epoch; zero for none.
    pub deferred_since_ms: u64,
    /// How many captures an interrupted drawing save holds.
    pub held: u64,
    /// Those captures, the first [`MAX_HELD_LISTED`] of them, with the file that holds each.
    pub held_captures: Vec<Held>,
}

impl Status {
    fn of(report: &Report, time_ms: u64) -> Status {
        let mut reason = report.stopped.clone().unwrap_or_default();
        if let Some(abandoned) = &report.abandoned
            && reason.is_empty()
        {
            reason = format!("a deletion was given up and its files were left: {abandoned}");
        }
        Status {
            time_ms,
            outcome: report.outcome,
            reason: reason.replace(['\r', '\n'], " "),
            deleted: report.deleted.len() as u64,
            kept: report.skipped as u64,
            unmanaged: report.unmanaged as u64,
            unmanaged_bytes: report.unmanaged_bytes,
            orphans: report.orphans as u64,
            still_over: report.still_over,
            low_disk: report.low_disk,
            clock: report.outcome == Outcome::Uncertain && reason.contains(CONFIRM_HINT),
            deferred: 0,
            deferred_since_ms: 0,
            held: report.held.len() as u64,
            held_captures: report.held.iter().take(MAX_HELD_LISTED).cloned().collect(),
        }
    }

    fn encode(&self) -> String {
        let mut text = self.encode_as(STATUS_HEAD);
        text.push_str(&format!(
            "clock={}\ndeferred={}\ndeferred_since={}\n",
            u8::from(self.clock),
            self.deferred,
            self.deferred_since_ms
        ));
        self.encode_held(text)
    }

    /// The second version's lines after the first version's: the held captures.
    fn encode_held(&self, mut text: String) -> String {
        text.push_str(&format!("held={}\n", self.held));
        for held in &self.held_captures {
            text.push_str(&format!(
                "held_capture={} {} {}\n",
                held.id, held.file, held.reason
            ));
        }
        text
    }

    fn encode_as(&self, head: &str) -> String {
        let outcome = match self.outcome {
            Outcome::Done | Outcome::Foreground => "ok",
            Outcome::OutOfBudget => "deferred",
            Outcome::Waiting => "waiting",
            Outcome::Uncertain => "stopped",
        };
        format!(
            "{head}\ntime={}\noutcome={outcome}\nreason={}\ndeleted={}\nkept={}\n\
             unmanaged={}\nunmanaged_bytes={}\norphans={}\nstill_over={}\nlow_disk={}\n",
            self.time_ms,
            self.reason,
            self.deleted,
            self.kept,
            self.unmanaged,
            self.unmanaged_bytes,
            self.orphans,
            u8::from(self.still_over),
            u8::from(self.low_disk)
        )
    }

    fn parse(body: &str) -> Option<Status> {
        let mut lines = body.lines();
        let head = lines.next()?;
        if head != STATUS_HEAD && head != STATUS_HEAD_1 && head != STATUS_HEAD_2 {
            return None;
        }
        let mut field = |key: &str| lines.next()?.strip_prefix(key)?.strip_prefix('=');
        let time_ms = field("time")?.parse().ok()?;
        let outcome = match field("outcome")? {
            "ok" => Outcome::Done,
            "deferred" => Outcome::OutOfBudget,
            "waiting" => Outcome::Waiting,
            "stopped" => Outcome::Uncertain,
            _ => return None,
        };
        let reason = field("reason")?.to_owned();
        let mut number = |key: &str| -> Option<u64> { field(key)?.parse().ok() };
        let mut status = Status {
            time_ms,
            outcome,
            reason,
            deleted: number("deleted")?,
            kept: number("kept")?,
            unmanaged: number("unmanaged")?,
            unmanaged_bytes: number("unmanaged_bytes")?,
            orphans: number("orphans")?,
            still_over: number("still_over")? == 1,
            low_disk: number("low_disk")? == 1,
            clock: false,
            deferred: 0,
            deferred_since_ms: 0,
            held: 0,
            held_captures: Vec::new(),
        };
        // The older versions had no clock mark: it is read from the reason, as a pass of
        // this version would have set it.
        let clock_of = |status: &Status| {
            status.outcome == Outcome::Uncertain && status.reason.contains(CONFIRM_HINT)
        };
        if head == STATUS_HEAD_1 {
            status.clock = clock_of(&status);
            return (status.encode_as(STATUS_HEAD_1) == body).then_some(status);
        }
        if head == STATUS_HEAD {
            let mut number = |key: &str| -> Option<u64> {
                lines
                    .next()?
                    .strip_prefix(key)?
                    .strip_prefix('=')?
                    .parse()
                    .ok()
            };
            status.clock = match number("clock")? {
                0 => false,
                1 => true,
                _ => return None,
            };
            status.deferred = number("deferred")?;
            status.deferred_since_ms = number("deferred_since")?;
        } else {
            status.clock = clock_of(&status);
        }
        status.held = lines.next()?.strip_prefix("held=")?.parse().ok()?;
        for line in lines {
            let mut words = line.strip_prefix("held_capture=")?.splitn(3, ' ');
            status.held_captures.push(Held {
                id: CaptureId::parse(words.next()?)?,
                file: words.next()?.to_owned(),
                reason: words.next()?.to_owned(),
            });
        }
        let again = if head == STATUS_HEAD {
            status.encode()
        } else {
            status.encode_held(status.encode_as(STATUS_HEAD_2))
        };
        (again == body).then_some(status)
    }
}

/// The status the last pass left in the library, for the Settings page and the main window.
///
/// `Ok(None)` when no pass has written one. A status whose `outcome` is
/// [`Outcome::Uncertain`] is what the interface shows as "Cleanup paused: <reason>";
/// [`Outcome::Waiting`] is the expected wait after a first pass, a restart or a confirmed
/// clock. Reading takes no lock and shares the file fully.
pub fn read_status(root: &Path) -> io::Result<Option<Status>> {
    let invalid = |why: String| io::Error::new(io::ErrorKind::InvalidData, why);
    let body = match read_state(root, STATUS_FILE) {
        Ok(body) => body,
        Err(
            Stop::Uncertain(why) | Stop::Waiting(why) | Stop::Foreground(why) | Stop::Budget(why),
        ) => {
            return Err(invalid(why));
        }
    };
    body.map(|body| {
        Status::parse(&body).ok_or_else(|| invalid(format!("{STATUS_FILE} is not a status")))
    })
    .transpose()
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
        return Err(Stop::Foreground(
            "the journal changed while it was read".into(),
        ));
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
/// is released, and the caller unlinks nothing before this returns. The process leaves
/// background mode for exactly the time it holds the lock. `why` says in the record who asked
/// for the deletion, and `last` is asked once more, under the lock, whether it may happen.
fn append_deleted(
    root: &Path,
    expected: Stamp,
    id: CaptureId,
    why: &str,
    last: &dyn Fn() -> Result<(), Stop>,
    control: &Control<'_>,
) -> Result<Stamp, Append> {
    let not_written = |stop| Append::NotWritten(stop);
    // Declared before the lock, so the lock is released first on every way out.
    let normal = NormalPriority::enter();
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
            return Err(not_written(Stop::Foreground(
                "the journal is in use".into(),
            )));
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
        return Err(not_written(Stop::Foreground(
            "the journal changed since it was verified".into(),
        )));
    }
    (control.step)(Step::Locked).map_err(not_written)?;
    last().map_err(not_written)?;
    let line = journal::encode(&Record::Deleted {
        id,
        extra: vec![why.into()],
    });
    file.write_all(line.as_bytes())
        .map_err(|error| Append::Unknown(uncertain(format!("the journal append: {error}"))))?;
    let stamp = Stamp::of(&file).map_err(Append::Unknown)?;
    drop(lock);
    drop(normal);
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
            Stop::Foreground(format!("{rel} changed while it was listed"))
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
        return Err(Stop::Foreground(format!(
            "{rel} changed while it was listed"
        )));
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
            Stop::Foreground(format!("{shown} changed while it was listed"))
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
        return Err(Stop::Foreground(format!(
            "{shown} changed while it was listed"
        )));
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

/// Whether mdcap's writers give a file of a capture of this kind this name: the fixed names
/// are [`crate::owned`]'s, and a screenshot's annotation files come from the one list the
/// annotation store keeps.
fn writer_name(kind: &CaptureKind, names: &[&str], name: &str) -> bool {
    names.contains(&name)
        || crate::owned::is_write_temp(name)
        || (*kind == CaptureKind::Recording && crate::owned::is_cuts_temp(name))
        || (*kind == CaptureKind::Screenshot && crate::annotations::SIDECARS.contains(&name))
}

/// The folder's annotation files as the annotation store's rule sees them. A file that
/// cannot be read exactly as it was listed is an error: nothing is decided from it.
fn sidecars(root: &Path, folder: &Folder) -> Result<crate::annotations::Sidecars, String> {
    use crate::annotations::{MAX_BYTES, Seen};
    let seen = |name: &str| -> Result<Option<Seen>, String> {
        let Some(member) = folder.members.iter().find(|member| member.name == name) else {
            return Ok(None);
        };
        if !member.stat.plain_file() || member.stat.size > MAX_BYTES {
            return Ok(Some(Seen::Unverifiable));
        }
        let bytes = read_member(root, folder, member, MAX_BYTES)
            .map_err(|error| format!("{name} cannot be verified: {error}"))?;
        Ok(Some(Seen::Is(mdcap_model::revision::Revision::of(&bytes))))
    };
    let [objects, pending, initial] = crate::annotations::SIDECARS else {
        unreachable!("the annotation store names three files");
    };
    Ok(crate::annotations::Sidecars {
        initial: seen(initial)?,
        objects: seen(objects)?,
        pending: seen(pending)?,
    })
}

/// Why a screenshot is held back for its annotations, if it is.
///
/// Its staging slot is in use: either a committed revision awaits promotion (the next open
/// or start promotes it) or an edit was never committed, and then the file is the only copy
/// of that edit. Or the overlay's objects are staged and no selection record commits them
/// yet. A held capture is not a candidate at all, so it does not stop the size rule for the
/// captures after it the way a folder with a foreign file does.
fn annotation_held(capture: &Capture, folder: &Folder) -> Option<(&'static str, String)> {
    use crate::annotations::{INITIAL, PENDING};
    if capture.kind != CaptureKind::Screenshot {
        return None;
    }
    let has = |name: &str| folder.members.iter().any(|member| member.name == name);
    if has(PENDING) {
        return Some((
            PENDING,
            format!("{PENDING} holds annotations that are not promoted"),
        ));
    }
    let committed = capture
        .extras
        .used
        .iter()
        .any(|field| field.starts_with("initial_objects="));
    (has(INITIAL) && !committed).then(|| {
        (
            INITIAL,
            format!("{INITIAL} awaits the selection record that commits it"),
        )
    })
}

fn read_member(root: &Path, folder: &Folder, member: &Member, limit: u64) -> io::Result<Vec<u8>> {
    if member.stat.size > limit {
        return Err(io::Error::other("the file is too large"));
    }
    let mut file = open_shared_read(&rel_path(root, &folder.rel).join(&member.name))?;
    if Stat::of(&file)? != member.stat {
        return Err(io::Error::other("it changed before it could be read"));
    }
    let mut bytes = Vec::new();
    (&mut file).take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != member.stat.size || Stat::of(&file)? != member.stat {
        return Err(io::Error::other("it changed while it was read"));
    }
    Ok(bytes)
}

/// Every annotation file in the folder must hold exactly the bytes a committed record of
/// this capture names. The same rule decides what the reader uses, so cleanup never deletes
/// a file the reader would call foreign, and never calls foreign a file the reader uses.
fn verify_annotations(root: &Path, capture: &Capture, folder: &Folder) -> Result<(), String> {
    let files = sidecars(root, folder)?;
    let verdict = crate::annotations::classify(capture, false, false, &files);
    if let Some(name) = verdict.strays.first() {
        return Err(format!(
            "the folder holds {name}, which no committed annotation revision explains"
        ));
    }
    if verdict.pending != crate::annotations::Pending::Absent {
        return Err(format!(
            "{} holds annotations that are not promoted",
            crate::annotations::PENDING
        ));
    }
    Ok(())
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

/// Why a recording whose folder still holds `export.pending` is kept.
const OWED_COPY: &str = "a folder copy of the recording is still owed";

/// Whether a recording's folder still holds the legacy marker of an owed folder copy.
fn owes_folder_copy(folder: &Folder) -> bool {
    folder
        .members
        .iter()
        .any(|member| member.name == crate::completion::PENDING)
}

/// Whether this folder is the capture's, beyond doubt. See the module's "Ownership".
fn verify(root: &Path, capture: &Capture, folder: &Folder) -> Result<Owned, String> {
    verify_for(root, capture, folder, false)
}

/// [`verify`]. `asked` is a deletion of this very capture that the user asked for: it accepts a
/// screenshot by an mdcap that did not yet write the region into the journal, on the id, the
/// kind and the time alone.
fn verify_for(
    root: &Path,
    capture: &Capture,
    folder: &Folder,
    asked: bool,
) -> Result<Owned, String> {
    let names = crate::owned::names(&capture.kind).ok_or("the capture is of an unknown kind")?;
    if folder.unnamed != 0 {
        return Err("the folder holds an entry whose name is not text".into());
    }
    let mut identities = BTreeSet::new();
    for member in &folder.members {
        let name = &member.name;
        if !writer_name(&capture.kind, names, name) {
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
    if capture.kind == CaptureKind::Screenshot {
        verify_annotations(root, capture, folder)?;
    }
    if capture.kind == CaptureKind::Recording && owes_folder_copy(folder) {
        return Err(OWED_COPY.into());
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
        let mut file = open_shared_read(&rel_path(root, &folder.rel).join(crate::owned::META))?;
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
            )?;
            if committed.is_none() && !asked {
                return Err(
                    "the journal's record has no region: the capture predates verifiable records"
                        .into(),
                );
            }
            if committed.is_some_and(|committed| committed != region) {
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
        let names = crate::owned::names(&kind)?;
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
            if !writer_name(&kind, names, name)
                || !seen.insert(*name)
                || !identities.insert(identity)
            {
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

/// Why a folder cannot be opened for the deletion an intent describes.
enum Unfit {
    /// It is provably not what the intent recorded: a new entry, a replaced or rewritten
    /// member, a replaced directory.
    Changed(String),
    /// It could not be examined now (it is open elsewhere, or an error). It may be later.
    Unreadable(String),
}

/// A capture folder held open for its deletion: nothing in it can be written, replaced or
/// removed by anyone else while these handles are open.
struct Opened {
    path: PathBuf,
    day: File,
    leaf: Option<File>,
    files: Vec<File>,
    expected: Vec<String>,
}

fn entry_names(path: &Path, intent: &Intent) -> Result<Vec<String>, Unfit> {
    let unreadable = |error: io::Error| Unfit::Unreadable(format!("the folder: {error}"));
    let mut names = Vec::new();
    for entry in fs::read_dir(path).map_err(unreadable)? {
        let name = entry
            .map_err(unreadable)?
            .file_name()
            .into_string()
            .map_err(|_| Unfit::Changed("the folder holds a new entry".into()))?;
        if !intent.members.iter().any(|member| member.name == name) {
            return Err(Unfit::Changed(format!(
                "the folder holds a new entry {name:?}"
            )));
        }
        names.push(name);
    }
    Ok(names)
}

/// Open what an intent names and compare all of it with the intent, before anything is
/// committed or unlinked.
///
/// The folder is reached through directories with the identities the intent recorded. It
/// and every member are opened denying writers and compared: identity, size and the three
/// times. For a new deletion every member must be there. When an earlier pass was killed
/// after committing (`replay`), members and the folder itself may already be gone: `None`
/// says that nothing is left at all.
fn open_for_unlink(root: &Path, intent: &Intent, replay: bool) -> Result<Option<Opened>, Unfit> {
    let unreadable = |what: &str, error: io::Error| Unfit::Unreadable(format!("{what}: {error}"));
    let mut path = root.to_owned();
    let mut day = None;
    for (index, part) in intent.rel.split('/').take(3).enumerate() {
        path.push(part);
        let access = if index == 2 { GENERIC_WRITE.0 } else { 0 };
        let directory = match open_directory(&path, access, ALL) {
            Ok(directory) => directory,
            // Without its parent the folder is not there either.
            Err(error) if not_found(&error) && replay => return Ok(None),
            Err(error) if not_found(&error) => {
                return Err(Unfit::Changed(format!("the directory {part} is gone")));
            }
            Err(error) => return Err(unreadable(part, error)),
        };
        let stat = Stat::of(&directory).map_err(|error| unreadable(part, error))?;
        if !stat.plain_directory() || stat.identity != intent.dirs[index] {
            return Err(Unfit::Changed(format!("the directory {part} was replaced")));
        }
        day = Some(directory);
    }
    let day = day.ok_or_else(|| Unfit::Changed("the intent names no directory".into()))?;
    path.push(intent.rel.rsplit('/').next().unwrap_or_default());
    let leaf = match open_directory(&path, DELETE.0, FILE_SHARE_READ.0) {
        Ok(leaf) => leaf,
        Err(error) if not_found(&error) && replay => {
            return Ok(Some(Opened {
                path,
                day,
                leaf: None,
                files: Vec::new(),
                expected: Vec::new(),
            }));
        }
        Err(error) if not_found(&error) => {
            return Err(Unfit::Changed("the folder is gone".into()));
        }
        Err(error) => return Err(unreadable("the folder", error)),
    };
    let stat = Stat::of(&leaf).map_err(|error| unreadable("the folder", error))?;
    if !stat.plain_directory() || stat.identity != intent.dirs[3] {
        return Err(Unfit::Changed("the folder was replaced".into()));
    }
    let names = entry_names(&path, intent)?;
    let mut files = Vec::new();
    let mut expected = Vec::new();
    for member in &intent.members {
        let gone = || Unfit::Changed(format!("{} is gone", member.name));
        if !names.contains(&member.name) {
            if replay {
                continue;
            }
            return Err(gone());
        }
        let file = match OpenOptions::new()
            .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(NO_FOLLOW)
            .open(path.join(&member.name))
        {
            Ok(file) => file,
            Err(error) if not_found(&error) && !replay => return Err(gone()),
            Err(error) => return Err(unreadable(&member.name, error)),
        };
        let stat = Stat::of(&file).map_err(|error| unreadable(&member.name, error))?;
        if !member.matches(&stat) {
            return Err(Unfit::Changed(format!(
                "{} was replaced or changed",
                member.name
            )));
        }
        files.push(file);
        expected.push(member.name.clone());
    }
    if entry_names(&path, intent)?.len() != files.len() {
        return Err(Unfit::Changed(
            "the folder changed while it was checked".into(),
        ));
    }
    Ok(Some(Opened {
        path,
        day,
        leaf: Some(leaf),
        files,
        expected,
    }))
}

/// Unlink a folder that was opened and compared, through the handles that were compared.
///
/// Called only once the journal's `deleted` record is on disk. A failure here leaves the
/// intent, and the next pass settles it.
fn unlink(id: CaptureId, opened: Opened, control: &Control<'_>) -> Result<(), Stop> {
    let pending = |what: String| {
        uncertain(format!(
            "the deletion of {id} is pending and was stopped: {what}"
        ))
    };
    if let Some(leaf) = opened.leaf {
        // The handles keep every member as it was compared. Only a new entry can still
        // appear, and with one the folder is left whole for the next pass to give up on.
        let mut names: Vec<String> = fs::read_dir(&opened.path)
            .and_then(|entries| {
                entries
                    .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
                    .collect()
            })
            .map_err(|error: io::Error| pending(error.to_string()))?;
        names.sort();
        let mut expected = opened.expected.clone();
        expected.sort();
        if names != expected {
            return Err(pending("the folder holds a new entry".into()));
        }
        (control.step)(Step::Verified)?;
        for file in opened.files {
            delete_on_close(&file).map_err(|error| pending(error.to_string()))?;
            drop(file);
            (control.step)(Step::File)?;
        }
        delete_on_close(&leaf)
            .map_err(|error| pending(format!("the folder cannot be removed: {error}")))?;
        drop(leaf);
        (control.step)(Step::Directory)?;
    }
    sync_directory_handle(&opened.day).map_err(|error| pending(error.to_string()))?;
    (control.step)(Step::Flushed)
}

/// One cleaner at a time. Only cleaners ever open this file.
fn lock_worker(root: &Path) -> Result<File, Stop> {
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
        Ok(()) => Ok(worker),
        Err(fs::TryLockError::WouldBlock) => {
            Err(Stop::Foreground("another cleanup pass is running".into()))
        }
        Err(fs::TryLockError::Error(error)) => {
            Err(uncertain(format!("the cleaner's own lock: {error}")))
        }
    }
}

/// The library's directory held open, and its identity; `None` when there is none.
fn pin_library(root: &Path) -> Result<Option<(File, Identity)>, Stop> {
    let pin = match open_directory(root, 0, ALL) {
        Ok(pin) => pin,
        Err(error) if not_found(&error) => return Ok(None),
        Err(error) => return Err(uncertain(format!("the library cannot be opened: {error}"))),
    };
    let stat = Stat::of(&pin).map_err(unreadable("the library"))?;
    if !stat.plain_directory() {
        return Err(uncertain("the library is a link, not a directory"));
    }
    if stable_file_identity(&pin) != Some(stat.identity) {
        return Err(uncertain(
            "the library's volume has no stable file identities; nothing is deleted",
        ));
    }
    Ok(Some((pin, stat.identity)))
}

/// Settles the deletion an earlier pass left. Returns the capture whose deletion was finished
/// by this call.
fn settle(
    root: &Path,
    root_id: Identity,
    intent: &Intent,
    journal: &Journal,
    control: &Control<'_>,
    report: &mut Report,
) -> Result<Option<CaptureId>, Stop> {
    let mut settled = None;
    if intent.root != root_id {
        return Err(uncertain(
            "the pending deletion belongs to another library directory",
        ));
    }
    let drop_intent = || remove_state(root, INTENT_FILE).map_err(unreadable("retention-intent"));
    if journal.replayed.get(intent.id).is_some() {
        // The journal never committed it, so nothing was unlinked.
        drop_intent()?;
    } else if journal.deleted.contains(&intent.id) {
        (control.step)(Step::Replay)?;
        settled = Some(intent.id);
        match open_for_unlink(root, intent, true) {
            Ok(opened) => {
                if let Some(opened) = opened {
                    unlink(intent.id, opened, control)?;
                }
                drop_intent()?;
                (control.step)(Step::Complete)?;
                report.deleted.push(intent.id);
            }
            Err(Unfit::Unreadable(what)) => {
                return Err(uncertain(format!(
                    "the deletion of {} is pending and was stopped: {what}",
                    intent.id
                )));
            }
            Err(Unfit::Changed(what)) => {
                // The folder is no longer what was committed for deletion, so nothing
                // more of it is unlinked, now or later. Dropping the intent is one
                // unlink: killed before it, the next pass compares again and comes
                // here again; after it, the folder is counted with the orphans below.
                drop_intent()?;
                settled = None;
                report.abandoned = Some(format!("{}: {what}", intent.id));
            }
        }
    } else {
        return Err(uncertain(
            "the pending deletion names a capture the journal does not know",
        ));
    }
    Ok(settled)
}

/// A last look at an opened folder, under the journal lock, before the deletion is committed.
type LastLook<'a> = &'a dyn Fn(&Intent, &Path) -> Result<(), Stop>;

/// What became of one deletion that was not stopped.
enum Deletion {
    /// Committed and carried out; the journal now has this stamp.
    Done(Stamp),
    /// The folder is not what was verified, or it is in use: nothing was written.
    Kept(String),
}

/// Deletes one capture whose folder was just read and verified: see "A deletion" at the top.
fn remove_capture(
    root: &Path,
    root_id: Identity,
    capture: &Capture,
    folder: &Folder,
    stamp: Stamp,
    (why, last): (&str, LastLook<'_>),
    control: &Control<'_>,
) -> Result<Deletion, Stop> {
    let id = capture.id;
    let intent = Intent::new(id, &capture.kind, root_id, folder);
    (control.step)(Step::BeforeIntent)?;
    // Hold the folder and every member, denying writers, and compare them before
    // anything is committed. Whatever does not fit is found here, with nothing written.
    let opened = match open_for_unlink(root, &intent, false) {
        Ok(Some(opened)) => opened,
        Ok(None) => return Ok(Deletion::Kept("the folder is gone".into())),
        Err(Unfit::Changed(what) | Unfit::Unreadable(what)) => return Ok(Deletion::Kept(what)),
    };
    (control.step)(Step::Opened)?;
    control.check()?;
    write_state(root, INTENT_FILE, &intent.encode())
        .map_err(unreadable("the deletion intent cannot be written"))?;
    (control.step)(Step::Intent)?;
    let last = || last(&intent, &opened.path);
    let after = match append_deleted(root, stamp, id, why, &last, control) {
        Ok(after) => after,
        Err(Append::NotWritten(stop)) => {
            // The capture is still live. Without this the next pass drops the intent.
            drop(opened);
            let _ = remove_state(root, INTENT_FILE);
            return Err(stop);
        }
        Err(Append::Unknown(stop)) => return Err(stop),
    };
    (control.step)(Step::Journaled)?;
    unlink(id, opened, control)?;
    remove_state(root, INTENT_FILE).map_err(unreadable("retention-intent"))?;
    (control.step)(Step::Complete)?;
    Ok(Deletion::Done(after))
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
    let Some((pin, root_id)) = pin_library(root)? else {
        return Ok(());
    };
    // From here on what the pass finds is worth keeping for the user interface.
    report.examined = open_attributes(&root.join("journal.txt")).is_ok();

    let Some(journal) = read_journal(root)? else {
        return match read_state(root, INTENT_FILE)? {
            Some(_) => Err(uncertain(
                "a deletion is pending but the library has no journal",
            )),
            None => Ok(()),
        };
    };

    let _worker = if control.preview {
        None
    } else {
        Some(lock_worker(root)?)
    };

    let intent = read_intent(root)?;
    if control.preview && intent.is_some() {
        return Err(uncertain("an earlier deletion is still pending"));
    }
    let newest_ms = journal
        .replayed
        .highest_id
        .into_iter()
        .chain(high_water(root)?)
        .max()
        .map_or(0, CaptureId::time_ms);
    let now = if control.preview {
        control.env.now_ms
    } else {
        trusted_now(root, control.env, newest_ms)?
    };
    let marked = marked(root, control)?;
    let mut scan = Scan::default();
    walk(&mut scan, root, "", true, 0, control)?;

    // Everything is verified. First settle the deletion an earlier pass left.
    let settled = match &intent {
        Some(intent) => settle(root, root_id, intent, &journal, control, report)?,
        None => None,
    };
    report.orphans = scan
        .placed
        .iter()
        .map(|(id, folders)| (id, folders.len()))
        .chain(scan.stray.iter().map(|(id, paths)| (id, paths.len())))
        .filter(|(id, _)| journal.deleted.contains(id) && settled != Some(**id))
        .map(|(_, count)| count)
        .sum();

    // Decide. Captures that are held back are never opened; the others are verified now and
    // again immediately before they are deleted.
    struct Candidate {
        id: CaptureId,
        time_ms: u64,
        bytes: u64,
        managed: bool,
    }
    let captures = &journal.replayed.captures;
    let mut entries = Vec::with_capacity(captures.len());
    let mut queue = Vec::new();
    let mut sizes = BTreeMap::new();
    let mut counted = BTreeSet::new();
    // The bytes the size limit applies to: every capture cleanup can manage or protects.
    let mut total = 0u64;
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
        let pending = located
            .as_ref()
            .ok()
            .and_then(|folder| annotation_held(capture, folder));
        if let Some((file, reason)) = &pending {
            report.keep(capture.id, reason);
            report.held.push(Held {
                id: capture.id,
                file: (*file).into(),
                reason: INTERRUPTED_SAVE.into(),
            });
        }
        let owes_copy = capture.kind == CaptureKind::Recording
            && located
                .as_ref()
                .is_ok_and(|folder| owes_folder_copy(folder));
        if owes_copy {
            report.keep(capture.id, OWED_COPY);
        }
        let held = index < KEEP_NEWEST
            || owes_copy
            || marked.contains(&capture.id)
            || journal.replayed.annotation_uncertain.contains(&capture.id)
            || pending.is_some()
            || time_ms > now
            || (capture.kind == CaptureKind::Recording
                && (capture.finished.is_none()
                    || (capture.copied_to.is_none()
                        && capture
                            .extras
                            .finished
                            .iter()
                            .any(|field| field == crate::completion::EXPORT_OWED))));
        let mut managed = true;
        let owned = if held || capture.starred {
            None
        } else {
            match located.and_then(|folder| verify(root, capture, folder)) {
                Ok(owned) => Some(owned),
                Err(reason) => {
                    // Not provably the capture's folder: cleanup will never delete it, so
                    // its bytes are not held against the captures it can delete.
                    managed = false;
                    report.keep(capture.id, &reason);
                    report.unmanaged += 1;
                    report.unmanaged_bytes = report.unmanaged_bytes.saturating_add(bytes);
                    None
                }
            }
        };
        if managed {
            total = total.saturating_add(bytes);
        }
        sizes.insert(capture.id, bytes);
        entries.push(Entry::new(
            capture.id,
            time_ms,
            bytes,
            capture.starred,
            !owned.as_ref().is_some_and(|owned| owned.user_cancelled),
            owned.is_none(),
        ));
        if !held && !capture.starred && now.saturating_sub(time_ms) >= limits.min_age_ms {
            queue.push(Candidate {
                id: capture.id,
                time_ms,
                bytes,
                managed,
            });
        }
    }
    queue.sort_by_key(|candidate| (candidate.time_ms, candidate.id));

    let mut stamp = journal.stamp;
    // Whether the capture was deleted; `false` when it was kept for a cause of its own.
    let mut delete = |id: CaptureId, report: &mut Report| -> Result<bool, Stop> {
        control.check()?;
        if control.preview {
            // Counted, and nothing below is reached.
            report.deleted.push(id);
            report.deleted_bytes = report
                .deleted_bytes
                .saturating_add(sizes.get(&id).copied().unwrap_or(0));
            return Ok(true);
        }
        let decided = || {
            if (control.env.decided)() {
                Ok(())
            } else {
                Err(Stop::Foreground(
                    "cleanup was turned off or its limits were changed".into(),
                ))
            }
        };
        decided()?;
        if report.deleted.len() >= control.max {
            return Err(Stop::Budget(
                "the pass reached its deletion count; the rest waits for the next".into(),
            ));
        }
        let (Some(capture), Ok(scanned)) = (journal.replayed.get(id), scan.folder(id)) else {
            return Ok(false);
        };
        // Decide on what is on disk now, not on what the listing saw.
        let folder = read_folder(root, &scanned.rel, control)?;
        if folder != *scanned {
            report.keep(id, "the folder changed during the pass");
            return Ok(false);
        }
        if let Err(reason) = verify(root, capture, &folder) {
            report.keep(id, &reason);
            return Ok(false);
        }
        if self::marked(root, control)?.contains(&id) {
            report.keep(id, "the capture is in use");
            return Ok(false);
        }
        // Reading the capture took its time: asked once more, under the journal lock.
        let last = |_: &Intent, _: &Path| decided();
        match remove_capture(
            root,
            root_id,
            capture,
            &folder,
            stamp,
            ("retention", &last),
            control,
        )? {
            Deletion::Done(after) => stamp = after,
            Deletion::Kept(what) => {
                report.keep(id, &what);
                return Ok(false);
            }
        }
        report.deleted.push(id);
        report.deleted_bytes = report
            .deleted_bytes
            .saturating_add(sizes.get(&id).copied().unwrap_or(0));
        Ok(true)
    };

    // Age: every capture over its own age, whatever the others are.
    let aged = plan(
        &entries,
        Limits {
            max_bytes: 0,
            ..limits
        },
        now,
    )
    .ids;
    let mut gone = BTreeSet::new();
    let mut kept_for_cause = BTreeSet::new();
    for id in aged {
        if delete(id, report)? {
            total = total.saturating_sub(sizes.get(&id).copied().unwrap_or(0));
            gone.insert(id);
        } else {
            kept_for_cause.insert(id);
        }
    }

    // Size and low disk: oldest first, and never past a capture that had to be kept for a
    // cause. Deleting newer captures while an older one stays would turn "oldest first"
    // into "whatever can be verified first".
    let size_limited = limits.max_bytes != 0;
    let reachable: Vec<&Candidate> = queue
        .iter()
        .filter(|candidate| !gone.contains(&candidate.id))
        .take_while(|candidate| candidate.managed && !kept_for_cause.contains(&candidate.id))
        .collect();
    let free = |report: &Report| {
        let free = control
            .env
            .space
            .free_bytes(root)
            .map_err(unreadable("free space cannot be read"))?;
        // A preview unlinks nothing, so what it counted is added as if it were free.
        Ok(if control.preview {
            free.saturating_add(report.deleted_bytes)
        } else {
            free
        })
    };
    // Low disk counts only with a size limit set, and only when deleting everything
    // reachable would lift the volume over the guard. Otherwise captures would be lost
    // and the recorder still could not start.
    let mut low = false;
    if size_limited {
        let free_now = free(report)?;
        report.low_disk = free_now < START_FREE_BYTES;
        if report.low_disk {
            let reclaimable = reachable
                .iter()
                .fold(0u64, |sum, candidate| sum.saturating_add(candidate.bytes));
            low = free_now.saturating_add(reclaimable) >= START_FREE_BYTES;
            report.low_disk_unreachable = !low;
        }
    }
    for candidate in reachable {
        control.check()?;
        let over = size_limited && total > limits.max_bytes;
        // The free space is asked for again before each deletion made for it.
        if !over && !(low && free(report)? < START_FREE_BYTES) {
            break;
        }
        if !delete(candidate.id, report)? {
            break;
        }
        report.deleted_for_low_disk += usize::from(!over);
        total = total.saturating_sub(candidate.bytes);
    }
    report.still_over = size_limited && total > limits.max_bytes;
    drop(pin);
    Ok(())
}

mod user;
pub use user::{Kept, Removal, delete, delete_all};

#[cfg(test)]
#[path = "retention_tests.rs"]
mod tests;
