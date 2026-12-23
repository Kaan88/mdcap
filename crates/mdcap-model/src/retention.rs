//! The cleaning rule: which captures the library deletes when it is idle.
//!
//! The library keeps everything up to an age and a total size on disk, whichever is reached
//! first, and cleans oldest first. Starred captures are never deleted. Their bytes still count
//! toward the total, because the limit is a limit on the disk the library uses. A capture that is
//! younger than the minimum age is also never deleted, by age or by size: a capture taken a
//! moment ago must not disappear because the starred ones alone fill the disk. The answer then
//! says, with `still_over`, that the total is still above the limit after everything deletable is
//! gone, so the interface can tell the user. A capture that is not used (`Esc` closed the overlay
//! without copying or saving) has a shorter age of its own.
//!
//! `plan` is the whole rule as a pure function: it takes the captures, the limits and the time,
//! and answers the ids to delete, oldest first, and whether the library remains too large. It
//! never touches a file, and it is up to the caller to delete the records and the bytes.
//!
//! Deliberately not here: reading the sizes from disk, deciding when the program is idle, and
//! the "clean now" button (all the application's side).

use crate::ids::CaptureId;

/// The number of milliseconds in a day, for the age limits.
pub const DAY_MS: u64 = 86_400_000;

/// The limits from the Library page of Settings.
///
/// A zero means "no limit" for that rule, so the default of an empty `Limits` is a library that
/// is never cleaned. `unused_age_days` is a second, shorter age for captures that are not used;
/// it only makes the general age shorter, never longer, and a capture exactly at either limit
/// counts as over it, because the limit is reached. `min_age_ms` is a floor below which cleaning
/// does not touch a capture at all; the caller passes 24 hours of milliseconds.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub struct Limits {
    /// The age at which any capture is deleted, in days. Zero means no age limit.
    pub max_age_days: u32,
    /// The most bytes the library may hold. Zero means no size limit.
    pub max_bytes: u64,
    /// The shorter age for captures that are not used, in days. Zero means no extra age limit.
    pub unused_age_days: u32,
    /// Captures younger than this many milliseconds are exempt from every cleaning rule.
    /// Zero exempts nothing.
    pub min_age_ms: u64,
}

impl Limits {
    /// Exactly these four limits.
    pub const fn new(
        max_age_days: u32,
        max_bytes: u64,
        unused_age_days: u32,
        min_age_ms: u64,
    ) -> Limits {
        Limits {
            max_age_days,
            max_bytes,
            unused_age_days,
            min_age_ms,
        }
    }

    /// These limits with a minimum age of a day or more. The question asked before cleanup is
    /// turned on promises that captures less than a day old stay, so a smaller value in the
    /// settings file does not count.
    #[must_use]
    pub const fn at_least_a_day(self) -> Limits {
        Limits {
            min_age_ms: if self.min_age_ms < DAY_MS {
                DAY_MS
            } else {
                self.min_age_ms
            },
            ..self
        }
    }
}

/// One capture as the cleaning rule sees it.
///
/// The application builds these from the replayed journal and the files on disk. `bytes` is what
/// the capture occupies now (its folder): zero for a capture whose pixels could not be written.
/// `unfinished` marks a recording that was created but never finished or deleted; the start-up
/// recovery offers those, so cleaning never removes them.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct Entry {
    /// The capture's id.
    pub id: CaptureId,
    /// When it was taken, in milliseconds since the Unix epoch.
    pub time_ms: u64,
    /// The bytes it occupies on disk.
    pub bytes: u64,
    /// Whether the user starred it. A starred capture is never deleted.
    pub starred: bool,
    /// Whether the capture was used (copied, saved, annotated, pinned). An unused one ages out
    /// sooner when `Limits::unused_age_days` is set.
    pub used: bool,
    /// Whether this is a recording that has no end yet.
    pub unfinished: bool,
}

impl Entry {
    /// One capture with all its fields in order.
    pub const fn new(
        id: CaptureId,
        time_ms: u64,
        bytes: u64,
        starred: bool,
        used: bool,
        unfinished: bool,
    ) -> Entry {
        Entry {
            id,
            time_ms,
            bytes,
            starred,
            used,
            unfinished,
        }
    }
}

/// What the cleaning rule asks the application to do.
///
/// `ids` are the captures to delete, oldest first. `still_over` is true when the total is still
/// above `Limits::max_bytes` once every deletable capture is gone, because the starred, young and
/// unfinished captures alone are larger than the limit; `ids` may then be empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// The ids to delete, oldest first.
    pub ids: Vec<CaptureId>,
    /// Whether the library is still over its size limit after this deletion.
    pub still_over: bool,
}

/// The ids to delete, oldest first, for these captures, limits and time.
///
/// Everything over its age goes first, then the oldest unstarred, finished captures until the
/// total fits. Starred captures, unfinished recordings and captures younger than
/// `Limits::min_age_ms` are never returned, but their bytes stay in the total; when those alone
/// are over the limit the plan is empty and `still_over` says so. Deleting a zero-byte capture
/// frees nothing, but it is still returned when it is over its age. A capture with a time in the
/// future has an age of zero and is not deleted. The result has no repeats and is ordered by time
/// and then by id, which is creation order.
pub fn plan(entries: &[Entry], limits: Limits, now_ms: u64) -> Plan {
    let mut candidates: Vec<&Entry> = entries
        .iter()
        .filter(|entry| {
            !entry.starred
                && !entry.unfinished
                && now_ms.saturating_sub(entry.time_ms) >= limits.min_age_ms
        })
        .collect();
    candidates.sort_by_key(|entry| (entry.time_ms, entry.id));

    let mut remove = vec![false; candidates.len()];
    let mut total = entries
        .iter()
        .fold(0_u64, |sum, entry| sum.saturating_add(entry.bytes));

    for (index, entry) in candidates.iter().enumerate() {
        if over_age(entry, limits, now_ms) {
            remove[index] = true;
            total = total.saturating_sub(entry.bytes);
        }
    }

    if limits.max_bytes > 0 {
        for (index, entry) in candidates.iter().enumerate() {
            if total <= limits.max_bytes {
                break;
            }
            if remove[index] {
                continue;
            }
            remove[index] = true;
            total = total.saturating_sub(entry.bytes);
        }
    }

    Plan {
        ids: candidates
            .iter()
            .zip(remove)
            .filter_map(|(entry, remove)| remove.then_some(entry.id))
            .collect(),
        still_over: limits.max_bytes > 0 && total > limits.max_bytes,
    }
}

/// Whether a capture is past one of its two ages.
fn over_age(entry: &Entry, limits: Limits, now_ms: u64) -> bool {
    let age = now_ms.saturating_sub(entry.time_ms);
    let general = age_limit(limits.max_age_days);
    let unused = if entry.used {
        None
    } else {
        age_limit(limits.unused_age_days)
    };
    let limit = match (general, unused) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    limit.is_some_and(|limit| age >= limit)
}

/// A day count as milliseconds, or `None` for "no limit".
fn age_limit(days: u32) -> Option<u64> {
    (days > 0).then(|| u64::from(days) * DAY_MS)
}

#[cfg(test)]
mod tests {
    use super::{DAY_MS, Entry, Limits, plan};
    use crate::ids::CaptureId;

    const NOW: u64 = 1_000 * DAY_MS;

    fn entry(id: u64, age_days: u64, bytes: u64) -> Entry {
        Entry::new(
            CaptureId::new(NOW - age_days * DAY_MS, id),
            NOW - age_days * DAY_MS,
            bytes,
            false,
            true,
            false,
        )
    }

    fn limits(max_age_days: u32, max_bytes: u64, unused_age_days: u32) -> Limits {
        Limits::new(max_age_days, max_bytes, unused_age_days, 0)
    }

    fn planned(entries: &[Entry], limits: Limits, now_ms: u64) -> Vec<CaptureId> {
        plan(entries, limits, now_ms).ids
    }

    #[test]
    fn the_minimum_age_is_a_day_or_more() {
        for (stated, used) in [(0, DAY_MS), (9, DAY_MS), (DAY_MS, DAY_MS)] {
            let limits = Limits::new(5, 6, 7, stated).at_least_a_day();
            assert_eq!(limits, Limits::new(5, 6, 7, used));
        }
        let longer = Limits::new(5, 6, 7, 3 * DAY_MS);
        assert_eq!(longer.at_least_a_day(), longer);
    }

    #[test]
    fn an_empty_library_deletes_nothing() {
        assert_eq!(planned(&[], limits(90, 20 << 30, 1), NOW), Vec::new());
    }

    #[test]
    fn zero_limits_mean_no_limit() {
        let entries: Vec<Entry> = (0..5).map(|n| entry(n, 500, 1_000_000_000)).collect();
        assert_eq!(planned(&entries, Limits::default(), NOW), Vec::new());
    }

    #[test]
    fn everything_over_the_age_goes_oldest_first() {
        let entries = [entry(1, 100, 10), entry(2, 200, 10), entry(3, 300, 10)];
        assert_eq!(
            planned(&entries, limits(90, 0, 0), NOW),
            vec![entries[2].id, entries[1].id, entries[0].id]
        );
    }

    #[test]
    fn a_capture_exactly_at_the_age_limit_goes_and_one_millisecond_younger_stays() {
        let at = entry(1, 90, 10);
        let younger = Entry {
            time_ms: at.time_ms + 1,
            ..entry(2, 90, 10)
        };
        assert_eq!(planned(&[at, younger], limits(90, 0, 0), NOW), vec![at.id]);
    }

    #[test]
    fn a_capture_younger_than_the_age_limit_stays() {
        let entries = [entry(1, 89, 10), entry(2, 0, 10)];
        assert_eq!(planned(&entries, limits(90, 0, 0), NOW), Vec::new());
    }

    #[test]
    fn a_time_in_the_future_has_no_age() {
        let future = Entry {
            time_ms: NOW + DAY_MS,
            ..entry(1, 0, 10)
        };
        assert_eq!(planned(&[future], limits(1, 0, 1), NOW), Vec::new());
    }

    #[test]
    fn an_unused_capture_uses_the_shorter_age() {
        let used = entry(1, 2, 10);
        let unused = Entry {
            used: false,
            ..entry(2, 2, 10)
        };
        assert_eq!(
            planned(&[used, unused], limits(90, 0, 1), NOW),
            vec![unused.id]
        );
    }

    #[test]
    fn an_unused_capture_does_not_use_a_longer_unused_age() {
        let unused = Entry {
            used: false,
            ..entry(1, 50, 10)
        };
        assert!(planned(&[unused], limits(90, 0, 100), NOW).is_empty());
        let old = Entry {
            used: false,
            ..entry(2, 90, 10)
        };
        assert_eq!(planned(&[old], limits(90, 0, 100), NOW), vec![old.id]);
    }

    #[test]
    fn a_zero_unused_age_falls_back_to_the_general_age() {
        let unused = Entry {
            used: false,
            ..entry(1, 2, 10)
        };
        assert!(planned(&[unused], limits(90, 0, 0), NOW).is_empty());
        assert_eq!(planned(&[unused], limits(1, 0, 0), NOW), vec![unused.id]);
    }

    #[test]
    fn a_used_capture_ignores_the_unused_age() {
        let used = entry(1, 2, 10);
        assert!(planned(&[used], limits(90, 0, 1), NOW).is_empty());
    }

    #[test]
    fn starred_captures_are_never_deleted_even_when_old() {
        let starred = Entry {
            starred: true,
            ..entry(1, 1000, 10)
        };
        assert!(planned(&[starred], limits(1, 0, 1), NOW).is_empty());
    }

    #[test]
    fn starred_bytes_count_toward_the_total_so_all_starred_and_over_deletes_nothing() {
        let entries: Vec<Entry> = (0..3)
            .map(|n| Entry {
                starred: true,
                ..entry(n, 10, 100)
            })
            .collect();
        assert_eq!(planned(&entries, limits(0, 50, 0), NOW), Vec::new());
    }

    #[test]
    fn starred_bytes_leave_less_room_for_the_others() {
        let starred = Entry {
            starred: true,
            ..entry(1, 10, 100)
        };
        let oldest = entry(2, 9, 100);
        let newest = entry(3, 8, 100);
        let result = planned(&[newest, oldest, starred], limits(0, 250, 0), NOW);
        assert_eq!(result, vec![oldest.id]);

        let result = planned(&[newest, oldest, starred], limits(0, 200, 0), NOW);
        assert_eq!(result, vec![oldest.id]);
    }

    #[test]
    fn the_oldest_unstarred_go_until_the_total_fits() {
        let entries = [
            entry(1, 40, 10),
            entry(2, 30, 10),
            entry(3, 20, 10),
            entry(4, 10, 10),
        ];
        assert_eq!(
            planned(&entries, limits(0, 25, 0), NOW),
            vec![entries[0].id, entries[1].id]
        );
        assert_eq!(
            planned(&entries, limits(0, 20, 0), NOW),
            vec![entries[0].id, entries[1].id]
        );
    }

    #[test]
    fn a_total_exactly_at_the_limit_keeps_everything() {
        let entries = [entry(1, 10, 10), entry(2, 9, 10)];
        assert!(planned(&entries, limits(0, 20, 0), NOW).is_empty());
    }

    #[test]
    fn the_oldest_are_deleted_first_even_when_the_input_is_not_in_order() {
        let entries = [entry(3, 10, 10), entry(1, 30, 10), entry(2, 20, 10)];
        assert_eq!(
            planned(&entries, limits(0, 10, 0), NOW),
            vec![entries[1].id, entries[2].id]
        );
    }

    #[test]
    fn captures_of_the_same_time_are_ordered_by_id() {
        let a = Entry {
            time_ms: NOW - 10,
            ..entry(1, 10, 10)
        };
        let b = Entry {
            time_ms: NOW - 10,
            ..entry(2, 10, 10)
        };
        assert_eq!(planned(&[b, a], limits(0, 10, 0), NOW), vec![a.id]);
    }

    #[test]
    fn an_unfinished_recording_is_never_deleted_and_its_bytes_count() {
        let unfinished = Entry {
            unfinished: true,
            ..entry(1, 1000, 100)
        };
        let other = entry(2, 10, 100);
        let result = planned(&[unfinished, other], limits(1, 150, 1), NOW);
        assert_eq!(result, vec![other.id]);
        assert!(!result.contains(&unfinished.id));
    }

    #[test]
    fn an_unfinished_recording_alone_is_kept_even_when_every_limit_is_passed() {
        let unfinished = Entry {
            unfinished: true,
            ..entry(1, 500, 1_000_000)
        };
        assert!(planned(&[unfinished], limits(1, 1, 1), NOW).is_empty());
    }

    #[test]
    fn age_and_size_deletions_come_back_in_one_oldest_first_list() {
        let entries = [
            entry(1, 300, 10),
            entry(2, 200, 10),
            entry(3, 20, 10),
            entry(4, 10, 10),
        ];
        // 1 and 2 are over the age; the total is then 20 and still above 15, so 3 goes too.
        let result = planned(&entries, limits(90, 15, 0), NOW);
        assert_eq!(result, vec![entries[0].id, entries[1].id, entries[2].id]);
    }

    #[test]
    fn zero_byte_captures_are_deleted_for_age_but_free_no_room_for_size() {
        let entries = [entry(1, 10, 0), entry(2, 0, 0)];
        assert!(planned(&entries, limits(0, 1, 0), NOW).is_empty());
        assert_eq!(planned(&entries, limits(1, 0, 0), NOW), vec![entries[0].id]);
    }

    #[test]
    fn a_library_of_one_capture_over_the_total_loses_it() {
        let only = entry(1, 10, 11);
        assert_eq!(planned(&[only], limits(0, 10, 0), NOW), vec![only.id]);
    }

    #[test]
    fn limits_of_a_huge_age_and_bytes_do_not_overflow() {
        let entries = [entry(1, 500, u64::MAX), entry(2, 0, u64::MAX)];
        let result = planned(&entries, limits(u32::MAX, u64::MAX - 1, u32::MAX), NOW);
        assert_eq!(result, vec![entries[0].id]);
    }

    #[test]
    fn a_recent_capture_is_not_deleted_because_starred_captures_fill_the_disk() {
        let starred = Entry {
            starred: true,
            ..entry(1, 10, 100)
        };
        let recent = entry(2, 0, 100);
        let result = plan(&[starred, recent], Limits::new(0, 50, 0, DAY_MS), NOW);
        assert!(result.ids.is_empty());
        assert!(result.still_over);
    }

    #[test]
    fn a_capture_younger_than_the_minimum_age_is_exempt_from_the_age_rule_too() {
        let young = entry(1, 2, 10);
        let result = plan(&[young], Limits::new(1, 0, 0, 3 * DAY_MS), NOW);
        assert!(result.ids.is_empty());
        assert!(!result.still_over);
    }

    #[test]
    fn a_capture_exactly_at_the_minimum_age_is_eligible() {
        let at = entry(1, 1, 10);
        let result = plan(&[at], Limits::new(0, 5, 0, DAY_MS), NOW);
        assert_eq!(result.ids, vec![at.id]);
        assert!(!result.still_over);
    }

    #[test]
    fn still_over_is_false_when_the_deletion_brought_the_total_down() {
        let entries = [entry(1, 10, 10), entry(2, 9, 10)];
        let result = plan(&entries, limits(0, 10, 0), NOW);
        assert_eq!(result.ids, vec![entries[0].id]);
        assert!(!result.still_over);
    }

    #[test]
    fn still_over_is_false_without_a_size_limit() {
        let entries = [entry(1, 10, u64::MAX)];
        let result = plan(&entries, limits(0, 0, 0), NOW);
        assert!(result.ids.is_empty());
        assert!(!result.still_over);
    }

    #[test]
    fn still_over_is_true_when_only_starred_and_unfinished_captures_remain() {
        let starred = Entry {
            starred: true,
            ..entry(1, 10, 100)
        };
        let unfinished = Entry {
            unfinished: true,
            ..entry(2, 9, 100)
        };
        let result = plan(&[starred, unfinished], limits(0, 50, 0), NOW);
        assert!(result.ids.is_empty());
        assert!(result.still_over);
    }
}
