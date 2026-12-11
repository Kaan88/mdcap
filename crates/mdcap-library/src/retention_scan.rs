//! Checkpointed journal verification and capture inventory. Only an unchanged
//! journal generation may resume a checkpoint. Cached paths never authorize unlink.

use std::{
    collections::{BTreeMap, hash_map::DefaultHasher},
    fs::{self, File, OpenOptions},
    hash::{Hash, Hasher},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use mdcap_model::{
    ids::CaptureId,
    journal::{self, CaptureKind},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::{
    Folder, Identity, NO_FOLLOW, SHARE, Step, capture_dir_id, digits, identity, independent,
    ordinary, pin_directory, read_members, repair, reserved_path, same_identity,
};
use crate::disk::file_basic;

const CACHE: &str = "retention-scan";
const CACHE_VERSION: u32 = 1;
const LINE_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Stamp {
    identity: Identity,
    pub len: u64,
    created: i64,
    written: i64,
    changed: i64,
}

impl Stamp {
    pub fn journal(file: &File) -> io::Result<Self> {
        ordinary(file, false)
            .and_then(|_| independent(file))
            .map_err(|error| repair(format!("journal ownership: {error}")))?;
        let basic = file_basic(file)?;
        Ok(Self {
            identity: identity(file)?,
            len: file.metadata()?.len(),
            created: basic.CreationTime,
            written: basic.LastWriteTime,
            changed: basic.ChangeTime,
        })
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Checkpoint {
    version: u32,
    root: Identity,
    stamp: Stamp,
    offset: u64,
    pub replay: journal::Replay,
    pub inventory: Option<Inventory>,
    #[serde(skip)]
    pub resumed_inventory: bool,
    #[serde(skip)]
    had_cache: bool,
}

impl Checkpoint {
    pub fn load(root: &Path, id: Identity, stamp: Stamp) -> io::Result<Self> {
        let previous = read_state::<Self>(&root.join(CACHE))?;
        if let Some(mut previous) = previous
            && previous.version == CACHE_VERSION
            && previous.root == id
            && previous.stamp == stamp
        {
            if previous.offset > stamp.len
                || previous.inventory.is_some() && previous.offset != stamp.len
            {
                return Err(io::Error::other("invalid retention checkpoint cursor"));
            }
            previous.resumed_inventory = previous.inventory.is_some();
            previous.had_cache = true;
            return Ok(previous);
        }
        Ok(Self::empty(id, stamp, root.join(CACHE).try_exists()?))
    }

    fn empty(root: Identity, stamp: Stamp, had_cache: bool) -> Self {
        Self {
            version: CACHE_VERSION,
            root,
            stamp,
            offset: 0,
            replay: journal::Replay::new(),
            inventory: None,
            resumed_inventory: false,
            had_cache,
        }
    }

    pub fn has_work(&self) -> bool {
        self.offset != 0
    }

    pub fn save(&self, root: &Path) -> io::Result<()> {
        write_state(&root.join(CACHE), self)
    }

    pub fn reset(&self, root: &Path) -> io::Result<()> {
        if self.had_cache {
            Self::empty(self.root, self.stamp, false).save(root)?;
        }
        Ok(())
    }

    pub fn read_journal(
        &mut self,
        mut file: &File,
        check: &impl Fn() -> io::Result<()>,
        checkpoint: &dyn Fn(Step) -> io::Result<()>,
    ) -> io::Result<()> {
        file.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::new(file.take(self.stamp.len - self.offset));
        let mut bytes = Vec::new();
        while self.offset < self.stamp.len {
            check()?;
            bytes.clear();
            let count = reader
                .by_ref()
                .take(LINE_BYTES)
                .read_until(b'\n', &mut bytes)?;
            if count == 0 || bytes.last() != Some(&b'\n') {
                return Err(repair("incomplete or oversized journal line"));
            }
            let line = std::str::from_utf8(&bytes).map_err(|_| repair("journal is not UTF-8"))?;
            self.replay
                .line(line.strip_suffix('\n').expect("complete line"));
            let state = self.replay.status();
            if state.version != Some(journal::VERSION) || state.damaged > 0 || state.unknown > 0 {
                return Err(repair(
                    "damaged line, unsupported header, or unrecognized record",
                ));
            }
            self.offset += count as u64;
            checkpoint(Step::ScanLine)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Visit {
    pub path: PathBuf,
    pub ancestry: Vec<Identity>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Inventory {
    remaining: Vec<Visit>,
    kinds: BTreeMap<CaptureId, CaptureKind>,
    pub found: BTreeMap<CaptureId, Result<Folder, String>>,
    pub issues: Vec<String>,
}

impl Inventory {
    pub fn new(replay: &journal::Replayed) -> Self {
        Self {
            remaining: vec![Visit {
                path: PathBuf::new(),
                ancestry: Vec::new(),
            }],
            kinds: replay
                .captures
                .iter()
                .map(|capture| (capture.id, capture.kind.clone()))
                .collect(),
            found: BTreeMap::new(),
            issues: Vec::new(),
        }
    }

    pub fn advance(
        &mut self,
        root: &Path,
        check: &impl Fn() -> io::Result<()>,
        checkpoint: &dyn Fn(Step) -> io::Result<()>,
    ) -> io::Result<()> {
        while let Some(task) = self.remaining.last() {
            check()?;
            let task = task.clone();
            if task.path.components().count() == 4 {
                let id = task
                    .path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(capture_dir_id)
                    .ok_or_else(|| io::Error::other("invalid inventory capture ID"))?;
                let kind = self
                    .kinds
                    .get(&id)
                    .ok_or_else(|| io::Error::other("unknown inventory capture ID"))?;
                let result = if self.found.contains_key(&id) {
                    Err("multiple directories match this capture ID".into())
                } else {
                    match inventory_folder(root, task, id, kind, check) {
                        Ok(folder) => Ok(folder),
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                            return Err(error);
                        }
                        Err(error) => Err(error.to_string()),
                    }
                };
                self.found.insert(id, result);
                self.remaining.pop();
                checkpoint(Step::ScanFolder)?;
            } else {
                let children = match self.children(root, &task, check) {
                    Ok(children) => children,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
                    Err(error) => {
                        if self.issues.len() < 8 {
                            self.issues
                                .push(format!("{}: {error}", task.path.display()));
                        }
                        Vec::new()
                    }
                };
                self.remaining.pop();
                self.remaining.extend(children);
            }
        }
        Ok(())
    }

    fn children(
        &mut self,
        root: &Path,
        task: &Visit,
        check: &impl Fn() -> io::Result<()>,
    ) -> io::Result<Vec<Visit>> {
        let _pins = pin_visit(root, task, false, check)?;
        let depth = task.ancestry.len();
        let mut children = Vec::new();
        for entry in fs::read_dir(root.join(&task.path))? {
            check()?;
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let path = task.path.join(name);
            let mut ancestry = task.ancestry.clone();
            if depth == 3 {
                if capture_dir_id(name).is_some_and(|id| self.kinds.contains_key(&id)) {
                    children.push(Visit { path, ancestry });
                }
            } else if digits(name, if depth == 0 { 4 } else { 2 }) {
                match pin_directory(&root.join(&path), 0, SHARE).and_then(|file| identity(&file)) {
                    Ok(id) => {
                        ancestry.push(id);
                        children.push(Visit { path, ancestry });
                    }
                    Err(error) if self.issues.len() < 8 => {
                        self.issues.push(format!("{}: {error}", path.display()))
                    }
                    Err(_) => {}
                }
            }
        }
        Ok(children)
    }
}

// At a work boundary carry name plus ancestry. Every resumed descent reopens
// one component at a time and compares its ID before traversing any descendants.
fn pin_visit(
    root: &Path,
    task: &Visit,
    capture: bool,
    check: &impl Fn() -> io::Result<()>,
) -> io::Result<Vec<File>> {
    let mut path = root.to_owned();
    let mut parts = task.path.iter();
    let mut pins = Vec::new();
    for (depth, &expected) in task.ancestry.iter().enumerate() {
        check()?;
        let part = parts
            .next()
            .and_then(|part| part.to_str())
            .filter(|part| digits(part, if depth == 0 { 4 } else { 2 }))
            .ok_or_else(|| io::Error::other("invalid inventory ancestor"))?;
        path.push(part);
        let file = pin_directory(&path, 0, SHARE)?;
        same_identity(&file, expected)?;
        pins.push(file);
    }
    if parts.count() != usize::from(capture) {
        return Err(io::Error::other("invalid inventory path length"));
    }
    Ok(pins)
}

fn inventory_folder(
    root: &Path,
    mut task: Visit,
    id: CaptureId,
    kind: &CaptureKind,
    check: &impl Fn() -> io::Result<()>,
) -> io::Result<Folder> {
    let _parents = pin_visit(root, &task, true, check)?;
    if task
        .path
        .to_str()
        .and_then(|text| reserved_path(text, id))
        .is_none()
    {
        return Err(io::Error::other("capture folder does not match its ID"));
    }
    let path = root.join(&task.path);
    let leaf = pin_directory(&path, 0, SHARE)?;
    task.ancestry.push(identity(&leaf)?);
    let members = read_members(&path, kind, false, check)?
        .into_iter()
        .map(|(member, _)| member)
        .collect();
    let primary = if kind == &CaptureKind::Recording {
        crate::CLIP_FILE
    } else {
        "original.png"
    };
    let members: Vec<super::Member> = members;
    if !members
        .iter()
        .any(|file| file.name.eq_ignore_ascii_case(primary))
    {
        return Err(io::Error::other("capture is missing its primary media"));
    }
    Ok(Folder {
        visit: task,
        kind: kind.clone(),
        members,
    })
}

fn checksum(bytes: &[u8]) -> u64 {
    let mut hash = DefaultHasher::new();
    bytes.hash(&mut hash);
    hash.finish()
}

pub(super) fn read_state<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    let mut file = match OpenOptions::new()
        .read(true)
        .share_mode(SHARE)
        .custom_flags(NO_FOLLOW)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    ordinary(&file, false)?;
    independent(&file)?;
    let mut header = [0; 8];
    file.read_exact(&mut header)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    if u64::from_le_bytes(header) != checksum(&bytes) {
        return Err(io::Error::other(format!(
            "invalid checksum in {}",
            path.display()
        )));
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(io::Error::other)
}

pub(super) fn write_state<T: Serialize>(path: &Path, state: &T) -> io::Result<()> {
    let mut bytes = vec![0; 8];
    serde_json::to_writer(&mut bytes, state).map_err(io::Error::other)?;
    let header = checksum(&bytes[8..]).to_le_bytes();
    bytes[..8].copy_from_slice(&header);
    crate::replace_small(path, &bytes)
}
