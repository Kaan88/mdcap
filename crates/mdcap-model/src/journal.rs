//! The library's journal: one line per event, replayed at start-up.
//!
//! The journal is the truth about the library. A capture is in it from the moment its first
//! pixels are written, and every later change (used or not, starred, annotated, copied to the
//! flat folder, a recording finished, deleted) is another line. At start-up the program replays
//! the file into the captures that exist now; the folders can be rebuilt from that state.
//!
//! The file is plain text, one record a line. It is not meant to be repaired by hand: a line
//! whose checksum does not match is skipped and counted as damaged, never guessed at.
//!
//! ```text
//! #mdcap-journal 1 <checksum>
//! created <id> <time> screenshot 812 460 firefox Pull requests dxgi <checksum>
//! starred <id> 1 <checksum>
//! ```
//!
//! The example writes the fields apart with spaces so it can be read here; in the file they are
//! separated by tabs. The first line names the format and its version. Every line ends with a tab
//! and a 64-bit checksum of everything before it, so a line torn in half by a crash is recognised
//! and skipped instead of being read as a different event. Tabs, newlines, carriage returns and
//! backslashes inside text fields (the program, the window title, a path) are escaped as `\t`,
//! `\n`, `\r` and `\\`, which keeps a record on one line.
//!
//! `decode_line` reads one line; `replay` folds a whole file into the current captures, newest
//! first, counting damaged lines. Records of a kind this version does not know are kept verbatim
//! and counted apart, as are the extra fields of a known record and an unknown capture kind, so a
//! newer version's data survives an older version replaying and compacting the file. Records
//! naming a capture that is not present are ignored, and a second `created` for an id is counted
//! as a duplicate and never resurrects or overwrites it. `compact` writes the shortest journal
//! that replays to the same state. `needs_newline_before_append` tells the writer whether a torn
//! last line needs a line feed before the next record.
//!
//! Deliberately not here: reading or writing the file, making a folder for a capture, deleting
//! the pixels, and deciding what "used" means for the user (the application does all of that and
//! passes the facts in). Times are milliseconds since the Unix epoch.

use std::collections::{HashMap, HashSet};
use std::fmt;

use crate::ids::CaptureId;
use crate::revision::Revision;

/// The journal format this version writes.
pub const VERSION: u32 = 1;

/// The first word of the first line, which identifies a journal.
const MAGIC: &str = "#mdcap-journal";

/// What a capture is: a still picture or a recording.
///
/// A kind this version does not know is kept as `Other` with the exact word from the journal, so
/// a capture written by a newer version still appears (and is written back unchanged) rather
/// than being lost or turned into a screenshot.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub enum CaptureKind {
    /// A screenshot.
    Screenshot,
    /// A screen recording.
    Recording,
    /// A kind from a newer version, kept as written.
    Other(String),
}

impl CaptureKind {
    /// The word used in the journal.
    pub fn to_text(&self) -> &str {
        match self {
            CaptureKind::Screenshot => "screenshot",
            CaptureKind::Recording => "recording",
            CaptureKind::Other(text) => text,
        }
    }

    /// Read a kind from the journal, keeping an unknown word as `Other`.
    ///
    /// The two known words are matched ignoring case; every other word, including an empty one,
    /// is kept exactly as it came.
    pub fn parse(text: &str) -> CaptureKind {
        if text.eq_ignore_ascii_case("screenshot") {
            CaptureKind::Screenshot
        } else if text.eq_ignore_ascii_case("recording") {
            CaptureKind::Recording
        } else {
            CaptureKind::Other(String::from(text))
        }
    }
}

/// How a finished recording ended up: how long it runs and how large its file is.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub struct Finished {
    /// The length of the recording in milliseconds.
    pub duration_ms: u64,
    /// The size of its file in bytes.
    pub bytes: u64,
}

impl Finished {
    /// Exactly this length and size.
    pub const fn new(duration_ms: u64, bytes: u64) -> Finished {
        Finished { duration_ms, bytes }
    }
}

/// Fields that a newer version added to a record, kept exactly as they were written.
///
/// Each list belongs to the record kind of the same name and holds the fields after the ones
/// this version knows. `compact` writes them back after the known fields, so an older version
/// saving the journal does not throw away a newer version's data.
#[derive(Clone, Debug, Default, Hash, PartialEq, Eq)]
pub struct Extras {
    /// Extra fields of the `created` record.
    pub created: Vec<String>,
    /// Extra fields of the `used` record.
    pub used: Vec<String>,
    /// Extra fields of the `starred` record.
    pub starred: Vec<String>,
    /// Extra fields of the `annotated` record.
    pub annotated: Vec<String>,
    /// Extra fields of the `exported` record.
    pub exported: Vec<String>,
    /// Extra fields of the `finished` record.
    pub finished: Vec<String>,
}

/// One capture as the journal now describes it.
///
/// A capture begins used, the ordinary case; closing the overlay with `Esc` records it as not
/// used, which shortens its life under the cleaning rule. `copied_to` is the path of the flat
/// folder copy or the export, when one was made. `finished` is set for a recording that was
/// stopped; a recording without it is the unfinished one that start-up recovery offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capture {
    /// The id, which is also the name of its folder.
    pub id: CaptureId,
    /// When it was taken, in milliseconds since the Unix epoch.
    pub time_ms: u64,
    /// Whether it is a picture or a recording.
    pub kind: CaptureKind,
    /// The picture's width in pixels (for a recording, the region's width).
    pub width: u32,
    /// The picture's height in pixels (for a recording, the region's height).
    pub height: u32,
    /// The source program's name.
    pub app: String,
    /// The title of the window it came from.
    pub title: String,
    /// How the pixels were taken: `dxgi`, `gdi`, `wgc`, or another word a later version adds.
    pub taken: String,
    /// Whether the user used it (copied, saved, annotated, pinned).
    pub used: bool,
    /// Whether the user starred it; a starred capture is never cleaned.
    pub starred: bool,
    /// Whether it has annotations.
    pub annotated: bool,
    /// Where the flat folder copy or export was written, if one was.
    pub copied_to: Option<String>,
    /// How a recording ended, if it is a recording that was stopped.
    pub finished: Option<Finished>,
    /// Fields a newer version added to this capture's records, kept for writing back.
    pub extras: Extras,
}

/// Which annotation revision a capture's intact records commit.
///
/// The overlay's first objects are committed by the selection's own `used` record
/// (`initial_objects=<revision>`); every editor save is an `annotated` record with
/// `objects=<revision>` and `replaces=<revision or none>`, the content of the promoted file
/// the new revision supersedes. A [`Revision`] is a content digest and a length, so a reader
/// uses a file only when it holds exactly the committed bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnotationState {
    /// No record ever committed annotations.
    None,
    /// The selection record committed the overlay's objects and no editor save followed.
    Initial(Revision),
    /// The latest editor save.
    Edited {
        /// The content that is current.
        current: Revision,
        /// The content of the promoted file this save replaces; `None` when there was none.
        replaces: Option<Revision>,
    },
    /// The records say there are annotations but name no readable revision.
    Unreadable,
}

/// The revision an `annotated` record's extra fields commit, when they are exactly the two
/// fields this version writes.
pub fn edited_revision(extra: &[String]) -> Option<(Revision, Option<Revision>)> {
    let one = |key: &str| {
        let mut values = extra
            .iter()
            .filter_map(move |field| field.strip_prefix(key)?.strip_prefix('='));
        let value = values.next()?;
        values.next().is_none().then_some(value)
    };
    let current = Revision::parse(one("objects")?)?;
    let replaces = match one("replaces")? {
        "none" => None,
        text => Some(Revision::parse(text)?),
    };
    Some((current, replaces))
}

impl Capture {
    /// The annotation revision the intact records of this capture commit.
    pub fn annotation_state(&self) -> AnnotationState {
        if !self.extras.annotated.is_empty() {
            return match edited_revision(&self.extras.annotated) {
                Some((current, replaces)) => AnnotationState::Edited { current, replaces },
                None => AnnotationState::Unreadable,
            };
        }
        let mut initial = self
            .extras
            .used
            .iter()
            .filter_map(|field| field.strip_prefix("initial_objects="));
        match (initial.next(), initial.next()) {
            (Some(text), None) => {
                Revision::parse(text).map_or(AnnotationState::Unreadable, AnnotationState::Initial)
            }
            (Some(_), Some(_)) => AnnotationState::Unreadable,
            (None, _) if self.annotated => AnnotationState::Unreadable,
            (None, _) => AnnotationState::None,
        }
    }

    /// A new, used capture with no marks and no folder copy.
    ///
    /// The program sets `kind` and the other fields as it learns them; every later change is a
    /// record of its own rather than a rewrite of this one.
    pub const fn new(id: CaptureId, time_ms: u64, kind: CaptureKind) -> Capture {
        Capture {
            id,
            time_ms,
            kind,
            width: 0,
            height: 0,
            app: String::new(),
            title: String::new(),
            taken: String::new(),
            used: true,
            starred: false,
            annotated: false,
            copied_to: None,
            finished: None,
            extras: Extras {
                created: Vec::new(),
                used: Vec::new(),
                starred: Vec::new(),
                annotated: Vec::new(),
                exported: Vec::new(),
                finished: Vec::new(),
            },
        }
    }
}

/// One event in the journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record {
    /// A capture came into being with its id, time, kind, size, source and how it was taken.
    Created {
        /// The capture's id.
        id: CaptureId,
        /// When it was taken, in milliseconds since the Unix epoch.
        time_ms: u64,
        /// A picture or a recording.
        kind: CaptureKind,
        /// The pixel width.
        width: u32,
        /// The pixel height.
        height: u32,
        /// The source program's name.
        app: String,
        /// The source window's title.
        title: String,
        /// How the pixels were taken.
        taken: String,
        /// Fields a newer version added, kept exactly as they were.
        extra: Vec<String>,
    },
    /// The capture was used (true) or the overlay was closed without using it (false).
    Used {
        /// The capture's id.
        id: CaptureId,
        /// The new state.
        used: bool,
        /// Fields a newer version added, kept exactly as they were.
        extra: Vec<String>,
    },
    /// The capture was starred (true) or unstarred (false).
    Starred {
        /// The capture's id.
        id: CaptureId,
        /// The new state.
        starred: bool,
        /// Fields a newer version added, kept exactly as they were.
        extra: Vec<String>,
    },
    /// The capture gained (true) or lost (false) annotations.
    Annotated {
        /// The capture's id.
        id: CaptureId,
        /// The new state.
        annotated: bool,
        /// Fields a newer version added, kept exactly as they were.
        extra: Vec<String>,
    },
    /// Repair retained uncertainty about the object revision.
    AnnotationUncertain { id: CaptureId },
    /// A flat copy or an export was written to this path.
    Exported {
        /// The capture's id.
        id: CaptureId,
        /// The path of the file.
        path: String,
        /// Fields a newer version added, kept exactly as they were.
        extra: Vec<String>,
    },
    /// A recording was stopped, with its length and the size of its file.
    Finished {
        /// The capture's id.
        id: CaptureId,
        /// The length in milliseconds.
        duration_ms: u64,
        /// The size of the file in bytes.
        bytes: u64,
        /// Fields a newer version added, kept exactly as they were.
        extra: Vec<String>,
    },
    /// The capture was deleted from the library.
    Deleted {
        /// The capture's id.
        id: CaptureId,
        /// Fields a newer version added, kept exactly as they were.
        extra: Vec<String>,
    },
}

/// Everything a journal says about the library now.
///
/// `captures` is newest first, in creation order (the id's order), and includes only captures
/// that have not been deleted. `unfinished` holds the recordings that were created but never
/// finished nor deleted, newest first; start-up offers them for recovery. `damaged` counts lines
/// whose checksum or fields did not read; `unknown` counts records of a kind this version does
/// not know, which are skipped without counting as damage and kept in `unknown_lines` for
/// `compact` to write back. `highest_id` is the greatest id in any record, including the captures
/// that were deleted, so `Ids::resume` can continue after it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Replayed {
    /// The captures that exist now, newest first.
    pub captures: Vec<Capture>,
    /// Recordings with no end, newest first.
    pub unfinished: Vec<CaptureId>,
    /// The version of the journal's header, or `None` when no readable header was found.
    pub version: Option<u32>,
    /// Whether the header names a version newer than this build writes.
    pub newer_than_known: bool,
    /// How many `created` records were for an id that already existed or had been deleted.
    pub duplicates: usize,
    /// How many lines could not be read.
    pub damaged: usize,
    /// How many records were of an unknown kind.
    pub unknown: usize,
    /// The greatest id in any record, including deleted captures.
    pub highest_id: Option<CaptureId>,
    /// Lines of an unknown record kind, kept verbatim and in their original order.
    pub unknown_lines: Vec<String>,
    /// The live captures whose present state a damaged line may have changed.
    ///
    /// A capture is listed only when a damaged line still shows, beyond doubt, that it was a
    /// `used` or `deleted` record of that capture (the record word and the complete id are
    /// readable) and no intact `created` or `used` record of the capture follows it. Those
    /// are the only records that say which pixels a capture is or whether it exists.
    ///
    /// Selection uncertainty is independent of annotation uncertainty. A damaged `starred`, `annotated`, `exported` or
    /// `finished` record cannot change pixels, and a line with no readable id is not held
    /// against every capture before it. A reader that outputs pixels does not rely on this
    /// set alone for that case; it also requires the capture's own metadata to agree with
    /// the journal's selection record, which a lost `used` record cannot satisfy.
    pub uncertain: HashSet<CaptureId>,
    /// Captures with an unresolved damaged annotation record.
    pub annotation_uncertain: HashSet<CaptureId>,
    /// How many damaged lines may have been an annotation or selection record of a capture
    /// they do not reliably name.
    ///
    /// A line whose checksum fails proves nothing about its own id field, and a line torn
    /// inside the id names no capture at all. Only a damaged line whose whole record word is
    /// one that cannot commit annotations (`created`, `starred`, `exported`, `finished`,
    /// `deleted`) is left out. While this is not zero, a staged annotation file that no
    /// intact record explains cannot be told from a committed revision whose record was
    /// lost, so a reader treats that capture as view-only.
    pub stray_damage: usize,
    /// The live captures whose star a damaged line may have set.
    ///
    /// A damaged line that readably was a `starred` record of a capture, with no intact
    /// `starred` record of it after, leaves it unknown whether the capture is starred. A
    /// star is what protects a capture from being cleaned, so the doubt is resolved towards
    /// keeping: such a capture is replayed with `starred` set, and listed here so a reader
    /// can say that the star is assumed.
    pub star_assumed: HashSet<CaptureId>,
}

impl Replayed {
    /// The capture with this id, if the journal has it.
    pub fn get(&self, id: CaptureId) -> Option<&Capture> {
        self.captures.iter().find(|capture| capture.id == id)
    }
}

/// Why one line of the journal could not become a record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineError {
    /// The line has no tab before a checksum, so it was torn or is not a record.
    NoChecksum,
    /// The checksum is not hexadecimal, or does not match the line: it was torn or changed.
    BadChecksum,
    /// The line is the journal's version line, which is not a record.
    NotARecord,
    /// The record's kind is not one this version knows, probably from a newer version.
    UnknownKind(String),
    /// A field of a known record is missing or not of the expected form.
    Field(String),
    /// A backslash escape in a text field is not one this version writes.
    Escape(String),
}

impl fmt::Display for LineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LineError::NoChecksum => f.write_str("the line has no checksum at its end"),
            LineError::BadChecksum => {
                f.write_str("the line's checksum does not match: it was torn or changed")
            }
            LineError::NotARecord => {
                f.write_str("this is the journal's version line, not a record")
            }
            LineError::UnknownKind(kind) => {
                write!(f, "the record kind \"{kind}\" is not known to this version")
            }
            LineError::Field(reason) => f.write_str(reason),
            LineError::Escape(text) => write!(f, "the escape \"{text}\" is not valid in a field"),
        }
    }
}

impl std::error::Error for LineError {}

/// The first line of a journal, naming the format and its version.
///
/// The line ends with a newline, like `encode`, so the lines can be written one after another.
/// `replay` recognises this line and skips it; `decode_line` reports it as `NotARecord`.
pub fn header() -> String {
    with_checksum(&format!("{MAGIC} {VERSION}"))
}

/// One record as a line, ending with a newline.
///
/// The fields are separated by tabs and the text fields are escaped, so a title with a tab or a
/// newline cannot make two records out of one. The line ends with a checksum of everything
/// before it and a newline; `decode_line` reads it back to an equal record.
pub fn encode(record: &Record) -> String {
    let payload = match record {
        Record::Created {
            id,
            time_ms,
            kind,
            width,
            height,
            app,
            title,
            taken,
            extra,
        } => with_extra(
            format!(
                "created\t{}\t{time_ms}\t{}\t{width}\t{height}\t{}\t{}\t{}",
                id.to_text(),
                kind.to_text(),
                escape(app),
                escape(title),
                escape(taken)
            ),
            extra,
        ),
        Record::Used { id, used, extra } => {
            with_extra(format!("used\t{}\t{}", id.to_text(), flag(*used)), extra)
        }
        Record::Starred { id, starred, extra } => with_extra(
            format!("starred\t{}\t{}", id.to_text(), flag(*starred)),
            extra,
        ),
        Record::Annotated {
            id,
            annotated,
            extra,
        } => with_extra(
            format!("annotated\t{}\t{}", id.to_text(), flag(*annotated)),
            extra,
        ),
        Record::AnnotationUncertain { id } => format!("annotation-uncertain\t{}\t1", id.to_text()),
        Record::Exported { id, path, extra } => with_extra(
            format!("exported\t{}\t{}", id.to_text(), escape(path)),
            extra,
        ),
        Record::Finished {
            id,
            duration_ms,
            bytes,
            extra,
        } => with_extra(
            format!("finished\t{}\t{duration_ms}\t{bytes}", id.to_text()),
            extra,
        ),
        Record::Deleted { id, extra } => with_extra(format!("deleted\t{}", id.to_text()), extra),
    };
    with_checksum(&payload)
}

/// Add a record's extra fields after its known ones, exactly as they came.
fn with_extra(mut payload: String, extra: &[String]) -> String {
    for field in extra {
        payload.push('\t');
        payload.push_str(field);
    }
    payload
}

/// Read one record from one line, with or without its line ending.
///
/// The checksum is checked first, so a torn line is reported as `BadChecksum` rather than being
/// misread. A record kind this version does not know gives `UnknownKind`, which `replay` counts
/// apart from damage; a malformed field gives `Field` with a plain reason. The version line is
/// not a record and gives `NotARecord`.
pub fn decode_line(line: &str) -> Result<Record, LineError> {
    let line = line.trim_end_matches(['\r', '\n']);
    let (payload, check) = line.rsplit_once('\t').ok_or(LineError::NoChecksum)?;
    let check = u64::from_str_radix(check, 16).map_err(|_| LineError::BadChecksum)?;
    if check != checksum(payload.as_bytes()) {
        return Err(LineError::BadChecksum);
    }
    if payload.starts_with(MAGIC) {
        return Err(LineError::NotARecord);
    }
    let fields: Vec<&str> = payload.split('\t').collect();
    match fields[0] {
        "created" => {
            let extra = extras_from(&fields, 9)?;
            Ok(Record::Created {
                id: parse_id(fields[1])?,
                time_ms: parse_u64(fields[2], "the time")?,
                kind: CaptureKind::parse(fields[3]),
                width: parse_u32(fields[4], "the width")?,
                height: parse_u32(fields[5], "the height")?,
                app: unescape(fields[6])?,
                title: unescape(fields[7])?,
                taken: unescape(fields[8])?,
                extra,
            })
        }
        "used" => {
            let extra = extras_from(&fields, 3)?;
            Ok(Record::Used {
                id: parse_id(fields[1])?,
                used: parse_flag(fields[2], "the used flag")?,
                extra,
            })
        }
        "starred" => {
            let extra = extras_from(&fields, 3)?;
            Ok(Record::Starred {
                id: parse_id(fields[1])?,
                starred: parse_flag(fields[2], "the starred flag")?,
                extra,
            })
        }
        "annotated" => {
            let extra = extras_from(&fields, 3)?;
            Ok(Record::Annotated {
                id: parse_id(fields[1])?,
                annotated: parse_flag(fields[2], "the annotated flag")?,
                extra,
            })
        }
        "annotation-uncertain" => {
            extras_from(&fields, 3)?;
            if fields[2] != "1" {
                return Err(LineError::Field(
                    "invalid annotation uncertainty marker".into(),
                ));
            }
            Ok(Record::AnnotationUncertain {
                id: parse_id(fields[1])?,
            })
        }
        "exported" => {
            let extra = extras_from(&fields, 3)?;
            Ok(Record::Exported {
                id: parse_id(fields[1])?,
                path: unescape(fields[2])?,
                extra,
            })
        }
        "finished" => {
            let extra = extras_from(&fields, 4)?;
            Ok(Record::Finished {
                id: parse_id(fields[1])?,
                duration_ms: parse_u64(fields[2], "the duration")?,
                bytes: parse_u64(fields[3], "the size")?,
                extra,
            })
        }
        "deleted" => {
            let extra = extras_from(&fields, 2)?;
            Ok(Record::Deleted {
                id: parse_id(fields[1])?,
                extra,
            })
        }
        other => Err(LineError::UnknownKind(String::from(other))),
    }
}

/// The fields of a known record after the ones this version knows, kept verbatim.
///
/// A record with more fields is from a newer version and is accepted; the extra fields are not
/// interpreted here but are written back by `encode`. Fewer fields than the known ones is a
/// damaged record.
fn extras_from(fields: &[&str], known: usize) -> Result<Vec<String>, LineError> {
    if fields.len() < known {
        return Err(LineError::Field(format!(
            "a \"{}\" record has {} fields, not at least {known}",
            fields[0],
            fields.len()
        )));
    }
    Ok(fields[known..]
        .iter()
        .map(|field| String::from(*field))
        .collect())
}

/// Fold a journal into the captures that exist now.
///
/// The first non-empty line is taken as the version line when it has the right shape and
/// checksum; a missing or damaged version line does not stop the records after it from being
/// read (a torn header is counted as damage). Blank lines are skipped without counting. A line
/// of an unknown kind raises `unknown` and is kept verbatim in `unknown_lines`; any other
/// unreadable line raises `damaged` and is skipped, including a torn last line. Records for an
/// id that is not in the journal are ignored, and so are records after that id's delete. A
/// `created` record for an id that was seen before, live or deleted, is ignored and counted in
/// `duplicates`; it neither overwrites nor resurrects. The fold uses a map from id to its place,
/// so a journal of any length replays in one pass. The result is newest capture first, with the
/// unfinished recordings called out and the highest id seen kept for `Ids::resume`.
pub fn replay(text: &str) -> Replayed {
    let mut replayed = Replayed::default();
    let mut fold = Fold::default();
    let mut first_line = true;
    // Where each capture's use was last settled by an intact record, and where damage fell.
    let mut settled: HashMap<CaptureId, usize> = HashMap::new();
    let mut damage_for: HashMap<CaptureId, usize> = HashMap::new();
    let mut annotation_uncertain = HashSet::new();
    // The same for the star: the last intact `starred` record, and a damaged one.
    let mut star_settled: HashMap<CaptureId, usize> = HashMap::new();
    let mut star_damage: HashMap<CaptureId, usize> = HashMap::new();
    for (line_number, raw) in text.lines().enumerate() {
        if raw.trim().is_empty() {
            continue;
        }
        if first_line {
            first_line = false;
            if let Some(version) = header_version(raw) {
                replayed.version = Some(version);
                replayed.newer_than_known = version > VERSION;
                continue;
            }
        }
        match decode_line(raw) {
            Ok(record) => {
                let id = record_id(&record);
                replayed.highest_id = Some(match replayed.highest_id {
                    Some(highest) => highest.max(id),
                    None => id,
                });
                match &record {
                    Record::Created { .. } => {
                        settled.entry(id).or_insert(line_number);
                    }
                    Record::Used { .. } => {
                        settled.insert(id, line_number);
                    }
                    Record::Annotated { extra, .. } if edited_revision(extra).is_some() => {
                        annotation_uncertain.remove(&id);
                    }
                    Record::AnnotationUncertain { .. } => {
                        annotation_uncertain.insert(id);
                    }
                    Record::Starred { .. } => {
                        star_settled.insert(id, line_number);
                    }
                    _ => {}
                }
                fold.apply(record);
            }
            Err(LineError::UnknownKind(_)) => {
                replayed.unknown += 1;
                if let Some(id) = unknown_line_id(raw) {
                    replayed.highest_id = Some(match replayed.highest_id {
                        Some(highest) => highest.max(id),
                        None => id,
                    });
                }
                replayed
                    .unknown_lines
                    .push(String::from(raw.trim_end_matches('\r')));
            }
            Err(_) => {
                replayed.damaged += 1;
                if let Some(id) = damaged_pixel_record(raw) {
                    damage_for.insert(id, line_number);
                }
                if let Some(id) = damaged_record(raw, "annotated")
                    .or_else(|| damaged_record(raw, "annotation-uncertain"))
                {
                    annotation_uncertain.insert(id);
                }
                if stray_annotation_damage(raw) {
                    replayed.stray_damage += 1;
                }
                if let Some(id) = damaged_star(raw) {
                    star_damage.insert(id, line_number);
                }
            }
        }
    }
    replayed.duplicates = fold.duplicates;
    let mut captures = fold.finish();
    replayed.annotation_uncertain = captures
        .iter()
        .map(|c| c.id)
        .filter(|id| annotation_uncertain.contains(id))
        .collect();
    replayed.uncertain = captures
        .iter()
        .map(|capture| capture.id)
        .filter(|id| {
            let settled = settled.get(id).copied();
            damage_for
                .get(id)
                .is_some_and(|&damage| settled.is_none_or(|settled| damage > settled))
        })
        .collect();
    for capture in &mut captures {
        let settled = star_settled.get(&capture.id).copied();
        if star_damage
            .get(&capture.id)
            .is_some_and(|&damage| settled.is_none_or(|settled| damage > settled))
        {
            capture.starred = true;
            replayed.star_assumed.insert(capture.id);
        }
    }
    captures.sort_by_key(|capture| std::cmp::Reverse(capture.id));
    replayed.unfinished = captures
        .iter()
        .filter(|capture| capture.kind == CaptureKind::Recording && capture.finished.is_none())
        .map(|capture| capture.id)
        .collect();
    replayed.captures = captures;
    replayed
}

/// The captures a journal says were deleted: by a whole record, or by a damaged one that
/// readably was one. For a reader of a damaged journal, where a capture that is not there may
/// also be one whose `created` record was lost.
pub fn deleted(text: &str) -> HashSet<CaptureId> {
    let lines = text.lines().filter(|line| line.starts_with("deleted\t"));
    lines
        .filter_map(|line| match decode_line(line) {
            Ok(record) => Some(record_id(&record)),
            Err(_) => damaged_deletion(line),
        })
        .collect()
}

/// The captures as they are folded, with a map from id to place for a one-pass replay.
///
/// A deleted capture keeps its place and is marked dead instead of being removed, so deleting
/// does not shift the other indices and the whole replay stays linear.
#[derive(Default)]
struct Fold {
    captures: Vec<Capture>,
    live: Vec<bool>,
    index: HashMap<CaptureId, usize>,
    seen: HashSet<CaptureId>,
    duplicates: usize,
}

impl Fold {
    /// Apply one good record.
    fn apply(&mut self, record: Record) {
        match record {
            Record::Created {
                id,
                time_ms,
                kind,
                width,
                height,
                app,
                title,
                taken,
                extra,
            } => {
                if !self.seen.insert(id) {
                    self.duplicates += 1;
                    return;
                }
                let mut capture = Capture::new(id, time_ms, kind);
                capture.width = width;
                capture.height = height;
                capture.app = app;
                capture.title = title;
                capture.taken = taken;
                capture.extras.created = extra;
                self.index.insert(id, self.captures.len());
                self.captures.push(capture);
                self.live.push(true);
            }
            Record::Used { id, used, extra } => {
                self.change(id, |capture| {
                    capture.used = used;
                    if capture.extras.annotated.is_empty()
                        && extra
                            .iter()
                            .any(|field| field.starts_with("initial_objects="))
                    {
                        capture.annotated = true;
                    }
                    capture.extras.used = extra;
                });
            }
            Record::Starred { id, starred, extra } => {
                self.change(id, |capture| {
                    capture.starred = starred;
                    capture.extras.starred = extra;
                });
            }
            Record::Annotated {
                id,
                annotated,
                extra,
            } => {
                self.change(id, |capture| {
                    capture.annotated = annotated;
                    capture.extras.annotated = extra;
                });
            }
            Record::AnnotationUncertain { .. } => {}
            Record::Exported { id, path, extra } => {
                self.change(id, |capture| {
                    capture.copied_to = Some(path);
                    capture.extras.exported = extra;
                });
            }
            Record::Finished {
                id,
                duration_ms,
                bytes,
                extra,
            } => {
                self.change(id, |capture| {
                    capture.finished = Some(Finished::new(duration_ms, bytes));
                    capture.extras.finished = extra;
                });
            }
            Record::Deleted { id, extra: _ } => {
                if let Some(&place) = self.index.get(&id) {
                    self.live[place] = false;
                }
            }
        }
    }

    /// Change a live capture by id, ignoring unknown and deleted ids.
    fn change(&mut self, id: CaptureId, change: impl FnOnce(&mut Capture)) {
        if let Some(&place) = self.index.get(&id)
            && self.live[place]
        {
            change(&mut self.captures[place]);
        }
    }

    /// The captures that were not deleted, in the order they were created.
    fn finish(self) -> Vec<Capture> {
        self.captures
            .into_iter()
            .zip(self.live)
            .filter_map(|(capture, live)| live.then_some(capture))
            .collect()
    }
}

/// The id a record names.
fn record_id(record: &Record) -> CaptureId {
    match record {
        Record::Created { id, .. }
        | Record::Used { id, .. }
        | Record::Starred { id, .. }
        | Record::Annotated { id, .. }
        | Record::AnnotationUncertain { id }
        | Record::Exported { id, .. }
        | Record::Finished { id, .. }
        | Record::Deleted { id, .. } => *id,
    }
}

/// The id in the second field of a line of an unknown kind, when it looks like one.
///
/// Every record this format writes puts the id there, so a newer kind still helps a restart
/// avoid reusing an id even though the rest of the line is not understood.
fn unknown_line_id(line: &str) -> Option<CaptureId> {
    let line = line.trim_end_matches(['\r', '\n']);
    let (payload, _) = line.rsplit_once('\t')?;
    let mut fields = payload.split('\t');
    fields.next()?;
    CaptureId::parse(fields.next()?)
}

/// The capture whose pixels or existence a damaged line was about, if that is beyond doubt.
///
/// A line torn by a crash is a prefix of a good record. When that prefix holds the word of a
/// record that decides pixels (`used`) or existence (`deleted`) and a complete id field (the
/// tab after the id is there), the record was about that capture and no other. A damaged
/// record of any other kind cannot have changed what a capture's pixels are.
fn damaged_pixel_record(line: &str) -> Option<CaptureId> {
    let mut fields = line.trim_end_matches(['\r', '\n']).split('\t');
    let known = matches!(fields.next()?, "used" | "deleted");
    let id = fields.next()?;
    // A third field proves the id was written whole.
    fields.next()?;
    CaptureId::parse(id).filter(|parsed| known && parsed.to_text() == id)
}

/// A damaged line that readably was a `starred` record of one capture: the word and a
/// complete id field are there. Whether it set or cleared the star cannot be trusted.
fn damaged_star(line: &str) -> Option<CaptureId> {
    damaged_record(line, "starred")
}

fn damaged_record(line: &str, kind: &str) -> Option<CaptureId> {
    let mut fields = line.trim_end_matches(['\r', '\n']).split('\t');
    let known = fields.next()? == kind;
    let id = fields.next()?;
    fields.next()?;
    CaptureId::parse(id).filter(|parsed| known && parsed.to_text() == id)
}

/// Whether a damaged line may have been an annotation or selection record of some capture.
///
/// A torn line is a prefix of a good record, so a whole record word (the tab after it is
/// there) is the word that was written. The words of records that cannot commit annotations
/// rule the line out; every other damaged line counts, whatever its id field reads as,
/// because a failed checksum vouches for no field.
fn stray_annotation_damage(line: &str) -> bool {
    let line = line.trim_end_matches(['\r', '\n']);
    // The version line, whole or torn: no record starts with this character.
    if line.starts_with('#') {
        return false;
    }
    let (kind, whole) = match line.split_once('\t') {
        Some((kind, _)) => (kind, true),
        None => (line, false),
    };
    !(whole
        && matches!(
            kind,
            "created" | "starred" | "exported" | "finished" | "deleted"
        ))
}

/// A damaged line that readably was the `deleted` record of one capture.
fn damaged_deletion(line: &str) -> Option<CaptureId> {
    damaged_pixel_record(line).filter(|_| line.starts_with("deleted\t"))
}

/// A journal with its unreadable lines taken out. See [`repair`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repaired {
    /// The repaired journal text.
    pub text: String,
    /// How many unreadable lines were left out.
    pub dropped: usize,
    /// Captures whose `deleted` record was unreadable and was written again, oldest first.
    /// They stay deleted.
    pub deleted: Vec<CaptureId>,
    /// Captures whose star was in doubt because a `starred` record was unreadable. A whole
    /// `starred` record is written for each: they are kept starred.
    pub starred: Vec<CaptureId>,
}

/// The repair for a damaged journal.
///
/// Every readable record and every line of an unknown kind is kept byte for byte and in
/// order, deleted captures included, so ids are never reused and a newer version's data
/// survives. Lines [`replay`] counts as damaged are left out, with one exception: a damaged
/// line that readably was the `deleted` record of a capture is replaced by a whole `deleted`
/// record for it. The user asked for that capture to be deleted; leaving the line out would
/// bring the capture back, so it stays deleted and the caller says so. A missing or damaged
/// version line is replaced by this version's.
///
/// A repair never turns doubt into a definite "not starred" either. A capture whose star is
/// assumed because a `starred` record is unreadable ([`Replayed::star_assumed`]) gets a
/// whole `starred` record at the end, so the cleaned journal says what the damaged one was
/// read as, and the caller reports it.
///
/// Replaying the result gives the same captures as replaying `text`, minus the captures in
/// `deleted`, with no damage.
///
/// It is deliberately not [`compact`]: compaction rewrites every record and forgets deleted
/// ids, which is more than a repair needs to risk.
pub fn repair(text: &str) -> Repaired {
    repair_marking(text, &[])
}

/// [`repair`], which also writes an `annotation-uncertain` marker for each capture in
/// `doubtful` that is still live.
///
/// The caller names the captures whose annotation files on disk no intact record explains
/// while the journal holds [`Replayed::stray_damage`]. Dropping the damaged lines would
/// otherwise turn "a record of this revision may have been lost" into "this file was never
/// committed", and a reader would then use the older revision without saying so.
pub fn repair_marking(text: &str, doubtful: &[CaptureId]) -> Repaired {
    let before = replay(text);
    let alive: HashSet<CaptureId> = before.captures.iter().map(|capture| capture.id).collect();
    let mut repaired = Repaired {
        text: String::with_capacity(text.len()),
        dropped: 0,
        deleted: Vec::new(),
        starred: Vec::new(),
    };
    let mut first_line = true;
    for raw in text.lines() {
        if raw.trim().is_empty() {
            continue;
        }
        let line = raw.trim_end_matches('\r');
        if std::mem::take(&mut first_line) {
            if header_version(raw).is_some() {
                repaired.text.push_str(line);
                repaired.text.push('\n');
                continue;
            }
            repaired.text.push_str(&header());
        }
        match decode_line(raw) {
            Ok(_) | Err(LineError::UnknownKind(_)) => {
                repaired.text.push_str(line);
                repaired.text.push('\n');
            }
            Err(_) => {
                repaired.dropped += 1;
                if let Some(id) = damaged_deletion(raw)
                    && alive.contains(&id)
                    && !repaired.deleted.contains(&id)
                {
                    repaired
                        .text
                        .push_str(&encode(&Record::Deleted { id, extra: vec![] }));
                    repaired.deleted.push(id);
                }
            }
        }
    }
    let mut starred: Vec<CaptureId> = before
        .star_assumed
        .iter()
        .copied()
        .filter(|id| !repaired.deleted.contains(id))
        .collect();
    starred.sort();
    for id in &starred {
        repaired.text.push_str(&encode(&Record::Starred {
            id: *id,
            starred: true,
            extra: vec![],
        }));
    }
    repaired.starred = starred;
    let mut uncertain: Vec<_> = before
        .annotation_uncertain
        .into_iter()
        .chain(doubtful.iter().copied().filter(|id| alive.contains(id)))
        .filter(|id| !repaired.deleted.contains(id))
        .collect();
    uncertain.sort();
    uncertain.dedup();
    for id in uncertain {
        repaired
            .text
            .push_str(&encode(&Record::AnnotationUncertain { id }));
    }
    repaired
}

/// The text of [`repair`].
pub fn without_damage(text: &str) -> String {
    repair(text).text
}

/// The shortest journal that replays to the same captures, version line included.
///
/// Captures are written oldest first, each with only the state records that differ from a new
/// capture: a used capture, unstarred, unannotated, with no copy and no recording end needs just
/// its `created` line. Extra fields from a newer version are written after the known ones, and a
/// record is kept when it carries extras even if its known state is the default. A deleted
/// capture needs no line at all. Lines of an unknown kind are written after the known records in
/// their original order, so an older version never destroys a newer version's data. Feeding the
/// result to `replay` gives the same captures; the damage counts are not part of the state and
/// start at zero.
pub fn compact(replayed: &Replayed) -> String {
    let mut text = header();
    let mut captures: Vec<&Capture> = replayed.captures.iter().collect();
    captures.sort_by_key(|capture| capture.id);
    for capture in captures {
        text.push_str(&encode(&Record::Created {
            id: capture.id,
            time_ms: capture.time_ms,
            kind: capture.kind.clone(),
            width: capture.width,
            height: capture.height,
            app: capture.app.clone(),
            title: capture.title.clone(),
            taken: capture.taken.clone(),
            extra: capture.extras.created.clone(),
        }));
        if !capture.used || !capture.extras.used.is_empty() {
            text.push_str(&encode(&Record::Used {
                id: capture.id,
                used: capture.used,
                extra: capture.extras.used.clone(),
            }));
        }
        if capture.starred || !capture.extras.starred.is_empty() {
            text.push_str(&encode(&Record::Starred {
                id: capture.id,
                starred: capture.starred,
                extra: capture.extras.starred.clone(),
            }));
        }
        if capture.annotated || !capture.extras.annotated.is_empty() {
            text.push_str(&encode(&Record::Annotated {
                id: capture.id,
                annotated: capture.annotated,
                extra: capture.extras.annotated.clone(),
            }));
        }
        if replayed.annotation_uncertain.contains(&capture.id) {
            text.push_str(&encode(&Record::AnnotationUncertain { id: capture.id }));
        }
        if capture.copied_to.is_some() || !capture.extras.exported.is_empty() {
            text.push_str(&encode(&Record::Exported {
                id: capture.id,
                path: capture.copied_to.clone().unwrap_or_default(),
                extra: capture.extras.exported.clone(),
            }));
        }
        if capture.finished.is_some() || !capture.extras.finished.is_empty() {
            let finished = capture.finished.unwrap_or_default();
            text.push_str(&encode(&Record::Finished {
                id: capture.id,
                duration_ms: finished.duration_ms,
                bytes: finished.bytes,
                extra: capture.extras.finished.clone(),
            }));
        }
    }
    for line in &replayed.unknown_lines {
        text.push_str(line);
        text.push('\n');
    }
    text
}

/// The version of a journal's version line, when the line has the magic word and a good checksum.
///
/// A newer version is still a version line: its records are read, and the kinds this version
/// does not know are counted separately.
fn header_version(line: &str) -> Option<u32> {
    let line = line.trim_end_matches(['\r', '\n']);
    let (payload, check) = line.rsplit_once('\t')?;
    let check = u64::from_str_radix(check, 16).ok()?;
    if check != checksum(payload.as_bytes()) {
        return None;
    }
    let version = payload.strip_prefix(MAGIC)?.strip_prefix(' ')?;
    if version.is_empty() || !version.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    version.parse().ok()
}

/// Whether a writer must add a newline before appending a record.
///
/// True when the file ends in a torn line: a non-empty tail without a final line feed. The
/// writer must call this with the end of the journal it is about to append to, and write `\n`
/// first when it answers true, so the next record is not merged into the torn line. An empty
/// file has nothing to merge with and answers false; a file already ending in `\n` answers false.
pub fn needs_newline_before_append(tail: &[u8]) -> bool {
    !tail.is_empty() && !tail.ends_with(b"\n")
}

/// The line with its checksum and newline.
fn with_checksum(payload: &str) -> String {
    format!("{payload}\t{:016x}\n", checksum(payload.as_bytes()))
}

/// A 64-bit FNV-1a checksum of a line's bytes, without its checksum field.
///
/// This is not a security hash: it exists to spot a line that a crash tore or that an editor
/// changed, and any small change to the line makes it differ with near certainty.
fn checksum(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Text as it is written inside a field.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

/// A text field read back, with its escapes resolved.
pub fn unescape(text: &str) -> Result<String, LineError> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(other) => return Err(LineError::Escape(format!("\\{other}"))),
            None => return Err(LineError::Escape(String::from("a trailing backslash"))),
        }
    }
    Ok(out)
}

/// A boolean as one character.
fn flag(value: bool) -> char {
    if value { '1' } else { '0' }
}

/// An id field.
fn parse_id(text: &str) -> Result<CaptureId, LineError> {
    CaptureId::parse(text)
        .ok_or_else(|| LineError::Field(format!("the capture id \"{text}\" is not valid")))
}

/// A decimal whole number.
fn parse_u64(text: &str, what: &str) -> Result<u64, LineError> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(LineError::Field(format!(
            "{what} \"{text}\" is not a whole number"
        )));
    }
    text.parse()
        .map_err(|_| LineError::Field(format!("{what} \"{text}\" is too large")))
}

/// A decimal whole number that is a pixel size.
fn parse_u32(text: &str, what: &str) -> Result<u32, LineError> {
    let value = parse_u64(text, what)?;
    u32::try_from(value).map_err(|_| LineError::Field(format!("{what} \"{text}\" is too large")))
}

/// A boolean written as `1` or `0`.
fn parse_flag(text: &str, what: &str) -> Result<bool, LineError> {
    match text {
        "1" => Ok(true),
        "0" => Ok(false),
        _ => Err(LineError::Field(format!("{what} \"{text}\" is not 0 or 1"))),
    }
}

#[cfg(test)]
#[path = "journal_tests.rs"]
mod tests;
