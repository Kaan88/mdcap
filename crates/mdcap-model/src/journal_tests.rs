use super::{
    AnnotationState, CaptureKind, Finished, LineError, Record, VERSION, compact, decode_line,
    deleted, encode, header, header_version, needs_newline_before_append, repair, repair_marking,
    replay, with_checksum, without_damage,
};
use crate::ids::CaptureId;
use std::collections::HashSet;

fn id(n: u64) -> CaptureId {
    CaptureId::new(1_733_311_333_000 + n, 0)
}

fn created(index: u64, kind: CaptureKind) -> Record {
    Record::Created {
        id: id(index),
        time_ms: 1_733_311_333_000 + index,
        kind,
        width: 812,
        height: 460,
        app: String::from("firefox"),
        title: String::from("Pull requests"),
        taken: String::from("dxgi"),
        extra: Vec::new(),
    }
}

fn journal(records: &[Record]) -> String {
    let mut text = header();
    for record in records {
        text.push_str(&encode(record));
    }
    text
}

#[test]
fn the_header_names_the_format_and_version() {
    let line = header();
    assert!(line.starts_with("#mdcap-journal "));
    assert!(line.contains(&VERSION.to_string()));
    assert!(line.ends_with('\n'));
    assert!(header_version(&line).is_some());
    assert_eq!(decode_line(&line), Err(LineError::NotARecord));
}

#[test]
fn a_created_screenshot_round_trips() {
    let record = created(0, CaptureKind::Screenshot);
    assert_eq!(decode_line(&encode(&record)), Ok(record));
}

#[test]
fn a_created_recording_round_trips() {
    let record = created(1, CaptureKind::Recording);
    assert_eq!(decode_line(&encode(&record)), Ok(record));
}

#[test]
fn every_record_kind_round_trips() {
    let records = [
        created(0, CaptureKind::Screenshot),
        Record::Used {
            id: id(0),
            used: false,
            extra: Vec::new(),
        },
        Record::Starred {
            id: id(0),
            starred: true,
            extra: Vec::new(),
        },
        Record::Annotated {
            id: id(0),
            annotated: true,
            extra: Vec::new(),
        },
        Record::Exported {
            id: id(0),
            path: String::from(r"C:\Users\a\Pictures\shot.png"),
            extra: Vec::new(),
        },
        Record::Finished {
            id: id(1),
            duration_ms: 12_345,
            bytes: 4_567_890,
            extra: Vec::new(),
        },
        Record::Deleted {
            id: id(2),
            extra: Vec::new(),
        },
    ];
    for record in records {
        assert_eq!(decode_line(&encode(&record)), Ok(record.clone()));
    }
}

#[test]
fn text_fields_escape_tabs_newlines_carriage_returns_and_backslashes() {
    let record = Record::Created {
        id: id(0),
        time_ms: 5,
        kind: CaptureKind::Screenshot,
        width: 1,
        height: 2,
        app: String::from("tab\there"),
        title: String::from("line\none\r\nline\\two\\"),
        taken: String::from("g\\d\\i"),
        extra: Vec::new(),
    };
    let line = encode(&record);
    assert_eq!(line.matches('\n').count(), 1, "{line:?}");
    assert_eq!(line.trim_end_matches('\n').matches('\t').count(), 9);
    assert_eq!(decode_line(&line), Ok(record));
}

#[test]
fn an_empty_text_field_round_trips() {
    let record = Record::Created {
        id: id(0),
        time_ms: 0,
        kind: CaptureKind::Screenshot,
        width: 0,
        height: 0,
        app: String::new(),
        title: String::new(),
        taken: String::new(),
        extra: Vec::new(),
    };
    assert_eq!(decode_line(&encode(&record)), Ok(record));
}

#[test]
fn a_changed_character_fails_the_checksum() {
    let line = encode(&created(0, CaptureKind::Screenshot));
    let changed = line.replace("firefox", "firefoy");
    assert_eq!(decode_line(&changed), Err(LineError::BadChecksum));
}

#[test]
fn a_line_without_its_checksum_is_torn() {
    assert_eq!(decode_line("deleted"), Err(LineError::NoChecksum));
    assert_eq!(decode_line(""), Err(LineError::NoChecksum));
    let wrong = with_checksum("created\tnot-an-id");
    assert!(matches!(decode_line(&wrong), Err(LineError::Field(_))));
}

#[test]
fn a_checksum_that_is_not_hexadecimal_is_damaged() {
    let line = encode(&created(0, CaptureKind::Screenshot));
    let (payload, _) = line.trim_end_matches('\n').rsplit_once('\t').unwrap();
    assert_eq!(
        decode_line(&format!("{payload}\tzzzz")),
        Err(LineError::BadChecksum)
    );
}

#[test]
fn a_record_with_the_wrong_number_of_fields_is_damaged() {
    let line = with_checksum("deleted");
    assert!(matches!(decode_line(&line), Err(LineError::Field(_))));
    let line = with_checksum("deleted\t1\t2");
    assert!(matches!(decode_line(&line), Err(LineError::Field(_))));
}

#[test]
fn a_malformed_field_is_reported() {
    let cases = [
        "created\t1\t2\tscreenshot\t3\t4\ta\tb\tc",
        "created\t1733311333000-0\tnot-a-number\tscreenshot\t3\t4\ta\tb\tc",
        "used\t1733311333000-0\t2",
        "finished\t1733311333000-0\t1",
        "exported\t1733311333000-0\tbad\\qescape",
    ];
    for payload in cases {
        assert!(
            matches!(
                decode_line(&with_checksum(payload)),
                Err(LineError::Field(_)) | Err(LineError::Escape(_))
            ),
            "{payload}"
        );
    }
}

#[test]
fn an_unknown_capture_kind_is_kept_as_other() {
    let payload = "created\t1733311333000-0\t1\tspherical\t3\t4\ta\tb\tc";
    let record = decode_line(&with_checksum(payload)).expect("a record");
    let Record::Created { kind, extra, .. } = &record else {
        panic!("a created record");
    };
    assert_eq!(kind, &CaptureKind::Other(String::from("spherical")));
    assert!(extra.is_empty());
    assert_eq!(decode_line(&encode(&record)), Ok(record));
}

#[test]
fn an_unknown_record_kind_is_kept_apart_from_damage() {
    let text = format!(
        "{}{}",
        journal(&[created(0, CaptureKind::Screenshot)]),
        with_checksum("favourited\t1733311333000-0\t1")
    );
    let replayed = replay(&text);
    assert_eq!(replayed.unknown, 1);
    assert_eq!(replayed.damaged, 0);
    assert_eq!(replayed.captures.len(), 1);
}

#[test]
fn an_unknown_kind_with_a_bad_checksum_is_damage() {
    let line = with_checksum("favourited\t1733311333000-0\t1");
    let text = format!(
        "{}{}",
        journal(&[]),
        line.replace("favourited", "favouritex")
    );
    let replayed = replay(&text);
    assert_eq!(replayed.unknown, 0);
    assert_eq!(replayed.damaged, 1);
}

#[test]
fn an_empty_journal_replays_to_nothing() {
    let replayed = replay("");
    assert_eq!(replayed, super::Replayed::default());
}

#[test]
fn a_header_alone_replays_to_nothing() {
    let replayed = replay(&header());
    assert!(replayed.captures.is_empty());
    assert_eq!(replayed.damaged, 0);
}

#[test]
fn a_torn_last_line_is_skipped_and_counted() {
    let text = journal(&[
        created(0, CaptureKind::Screenshot),
        created(1, CaptureKind::Screenshot),
    ]);
    let cut = text.len() - 10;
    let replayed = replay(&text[..cut]);
    assert_eq!(replayed.captures.len(), 1);
    assert_eq!(replayed.damaged, 1);
    assert_eq!(replayed.captures[0].id, id(0));
}

#[test]
fn a_damaged_line_in_the_middle_is_counted_and_the_rest_read() {
    let mut records = vec![created(0, CaptureKind::Screenshot)];
    let mut text = journal(&records);
    text.push_str("not a record at all\n");
    records.push(created(1, CaptureKind::Screenshot));
    text.push_str(&encode(&records[1]));
    let replayed = replay(&text);
    assert_eq!(replayed.damaged, 1);
    assert_eq!(replayed.captures.len(), 2);
}

#[test]
fn blank_lines_are_skipped_without_being_damage() {
    let text = format!(
        "{}\n\n{}\n",
        header(),
        encode(&created(0, CaptureKind::Screenshot))
    );
    let replayed = replay(&text);
    assert_eq!(replayed.damaged, 0);
    assert_eq!(replayed.captures.len(), 1);
}

#[test]
fn a_missing_header_still_allows_the_records_after_it_to_be_read() {
    let text = encode(&created(0, CaptureKind::Screenshot));
    let replayed = replay(&text);
    assert_eq!(replayed.damaged, 0);
    assert_eq!(replayed.captures.len(), 1);
}

#[test]
fn a_damaged_header_is_counted_and_the_records_still_read() {
    let text = format!(
        "{}\n{}",
        header().replace("1\t", "2\t"),
        encode(&created(0, CaptureKind::Screenshot))
    );
    let replayed = replay(&text);
    assert_eq!(replayed.damaged, 1);
    assert_eq!(replayed.captures.len(), 1);
}

#[test]
fn a_newer_version_line_is_skipped_and_its_known_records_read() {
    let text = format!(
        "{}{}",
        with_checksum("#mdcap-journal 99"),
        encode(&created(0, CaptureKind::Screenshot))
    );
    let replayed = replay(&text);
    assert_eq!(replayed.damaged, 0);
    assert_eq!(replayed.captures.len(), 1);
}

#[test]
fn records_for_an_unknown_id_are_ignored_silently() {
    let records = [
        Record::Used {
            id: id(9),
            used: false,
            extra: Vec::new(),
        },
        Record::Starred {
            id: id(9),
            starred: true,
            extra: Vec::new(),
        },
        Record::Annotated {
            id: id(9),
            annotated: true,
            extra: Vec::new(),
        },
        Record::Exported {
            id: id(9),
            path: String::from("x"),
            extra: Vec::new(),
        },
        Record::Finished {
            id: id(9),
            duration_ms: 1,
            bytes: 2,
            extra: Vec::new(),
        },
        Record::Deleted {
            id: id(9),
            extra: Vec::new(),
        },
    ];
    let replayed = replay(&journal(&records));
    assert_eq!(replayed.damaged, 0);
    assert_eq!(replayed.unknown, 0);
    assert!(replayed.captures.is_empty());
    assert!(replayed.unfinished.is_empty());
}

#[test]
fn state_changes_are_folded_into_the_capture() {
    let records = [
        created(0, CaptureKind::Screenshot),
        Record::Used {
            id: id(0),
            used: false,
            extra: Vec::new(),
        },
        Record::Starred {
            id: id(0),
            starred: true,
            extra: Vec::new(),
        },
        Record::Annotated {
            id: id(0),
            annotated: true,
            extra: Vec::new(),
        },
        Record::Exported {
            id: id(0),
            path: String::from("C:\\shots\\one.png"),
            extra: Vec::new(),
        },
    ];
    let capture = replay(&journal(&records)).captures.remove(0);
    assert!(!capture.used);
    assert!(capture.starred);
    assert!(capture.annotated);
    assert_eq!(capture.copied_to.as_deref(), Some("C:\\shots\\one.png"));
    assert_eq!(capture.finished, None);
}

#[test]
fn a_deleted_capture_disappears_and_later_records_are_ignored() {
    let records = [
        created(0, CaptureKind::Screenshot),
        Record::Deleted {
            id: id(0),
            extra: Vec::new(),
        },
        Record::Starred {
            id: id(0),
            starred: true,
            extra: Vec::new(),
        },
    ];
    let replayed = replay(&journal(&records));
    assert!(replayed.captures.is_empty());
    assert_eq!(replayed.damaged, 0);
}

#[test]
fn a_capture_created_again_after_its_delete_is_not_resurrected() {
    let records = [
        created(0, CaptureKind::Screenshot),
        Record::Deleted {
            id: id(0),
            extra: Vec::new(),
        },
        created(0, CaptureKind::Screenshot),
    ];
    let replayed = replay(&journal(&records));
    assert!(replayed.captures.is_empty());
    assert_eq!(replayed.duplicates, 1);
}

#[test]
fn a_second_created_line_is_ignored_and_counted() {
    let mut second = created(0, CaptureKind::Screenshot);
    if let Record::Created { title, .. } = &mut second {
        *title = String::from("second title");
    }
    let replayed = replay(&journal(&[created(0, CaptureKind::Screenshot), second]));
    assert_eq!(replayed.captures.len(), 1);
    assert_eq!(replayed.captures[0].title, "Pull requests");
    assert_eq!(replayed.duplicates, 1);
}

#[test]
fn captures_come_back_newest_first() {
    let records = [
        created(1, CaptureKind::Screenshot),
        created(3, CaptureKind::Screenshot),
        created(2, CaptureKind::Screenshot),
    ];
    let replayed = replay(&journal(&records));
    let ids: Vec<CaptureId> = replayed.captures.iter().map(|capture| capture.id).collect();
    assert_eq!(ids, vec![id(3), id(2), id(1)]);
}

#[test]
fn a_deletion_is_known_beside_damage() {
    let deleted_line = |n| {
        encode(&Record::Deleted {
            id: id(n),
            extra: vec![],
        })
    };
    let torn = format!("{}\t", deleted_line(2).rsplit_once('\t').unwrap().0);
    let text = format!(
        "{}\nnonsense\n{}\n{torn}\ndeleted\tnobody\tx\n",
        encode(&Record::AnnotationUncertain { id: id(3) }),
        deleted_line(1),
    );
    assert_ne!(replay(&text).damaged, 0);
    assert_eq!(deleted(&text), HashSet::from([id(1), id(2)]));
}

#[test]
fn unfinished_recordings_are_reported_and_finished_or_deleted_ones_are_not() {
    let records = [
        created(0, CaptureKind::Screenshot),
        created(1, CaptureKind::Recording),
        created(2, CaptureKind::Recording),
        Record::Finished {
            id: id(2),
            duration_ms: 5_000,
            bytes: 1_000,
            extra: Vec::new(),
        },
        created(3, CaptureKind::Recording),
        Record::Deleted {
            id: id(3),
            extra: Vec::new(),
        },
        created(4, CaptureKind::Recording),
    ];
    let replayed = replay(&journal(&records));
    assert_eq!(replayed.unfinished, vec![id(4), id(1)]);
    assert_eq!(
        replayed.get(id(2)).and_then(|capture| capture.finished),
        Some(Finished::new(5_000, 1_000))
    );
}

#[test]
fn a_finished_record_before_the_created_record_is_ignored() {
    let records = [
        Record::Finished {
            id: id(0),
            duration_ms: 5,
            bytes: 6,
            extra: Vec::new(),
        },
        created(0, CaptureKind::Recording),
    ];
    let replayed = replay(&journal(&records));
    assert_eq!(replayed.unfinished, vec![id(0)]);
}

#[test]
fn compact_round_trips_the_whole_state() {
    let records = [
        created(0, CaptureKind::Screenshot),
        created(1, CaptureKind::Recording),
        created(2, CaptureKind::Screenshot),
        Record::Used {
            id: id(0),
            used: false,
            extra: Vec::new(),
        },
        Record::Starred {
            id: id(1),
            starred: true,
            extra: Vec::new(),
        },
        Record::Annotated {
            id: id(2),
            annotated: true,
            extra: Vec::new(),
        },
        Record::Exported {
            id: id(2),
            path: String::from("C:\\shots\\two.png"),
            extra: Vec::new(),
        },
        Record::Finished {
            id: id(1),
            duration_ms: 9_000,
            bytes: 8_000,
            extra: Vec::new(),
        },
        Record::Deleted {
            id: id(0),
            extra: Vec::new(),
        },
    ];
    let first = replay(&journal(&records));
    let text = compact(&first);
    let second = replay(&text);
    assert_eq!(second.captures, first.captures);
    assert_eq!(second.unfinished, first.unfinished);
    assert_eq!(second.damaged, 0);
    assert_eq!(second.unknown, 0);
}

#[test]
fn compact_writes_one_line_for_a_plain_capture() {
    let text = compact(&replay(&journal(&[created(0, CaptureKind::Screenshot)])));
    assert_eq!(text.lines().count(), 2);
    assert!(text.starts_with(&format!("#mdcap-journal {VERSION}")));
}

#[test]
fn compact_is_idempotent() {
    let records = [
        created(0, CaptureKind::Screenshot),
        created(1, CaptureKind::Recording),
        Record::Used {
            id: id(0),
            used: false,
            extra: Vec::new(),
        },
        Record::Finished {
            id: id(1),
            duration_ms: 2,
            bytes: 3,
            extra: Vec::new(),
        },
    ];
    let once = compact(&replay(&journal(&records)));
    let twice = compact(&replay(&once));
    assert_eq!(once, twice);
}

#[test]
fn compact_writes_the_oldest_capture_first() {
    let text = compact(&replay(&journal(&[
        created(2, CaptureKind::Screenshot),
        created(0, CaptureKind::Screenshot),
        created(1, CaptureKind::Screenshot),
    ])));
    let order: Vec<&str> = text
        .lines()
        .skip(1)
        .map(|line| line.split('\t').nth(1).unwrap())
        .collect();
    assert_eq!(
        order,
        vec![id(0).to_text(), id(1).to_text(), id(2).to_text()]
    );
}

#[test]
fn a_crlf_line_ending_is_accepted() {
    let line = encode(&created(0, CaptureKind::Screenshot));
    let line = line.trim_end_matches('\n');
    assert_eq!(decode_line(&format!("{line}\r\n")), decode_line(line));
}

#[test]
fn an_unknown_escape_is_an_error_but_ordinary_backslashes_are_text() {
    let line = with_checksum("exported\t1733311333000-0\tC:\\shots\\one.png");
    assert!(matches!(decode_line(&line), Err(LineError::Escape(_))));

    let record = Record::Exported {
        id: id(0),
        path: String::from("C:\\shots\\one.png"),
        extra: Vec::new(),
    };
    assert_eq!(decode_line(&encode(&record)), Ok(record));
}

#[test]
fn extra_fields_of_a_known_record_are_kept_verbatim() {
    let payload =
        "created\t1733311333000-0\t1\tscreenshot\t3\t4\tfirefox\ttitle\tdxgi\ttag one\ttag two";
    let record = decode_line(&with_checksum(payload)).expect("a record");
    let Record::Created { extra, .. } = &record else {
        panic!("a created record");
    };
    assert_eq!(extra, &["tag one", "tag two"]);

    let line = encode(&record);
    assert!(line.contains("\ttag one\ttag two\t"), "{line:?}");
    assert_eq!(decode_line(&line), Ok(record));
}

#[test]
fn extra_fields_survive_compact() {
    let payload = "created\t1733311333000-0\t1\tscreenshot\t3\t4\tfirefox\ttitle\tdxgi\tfuture";
    let text = format!("{}{}", header(), with_checksum(payload));
    let first = replay(&text);
    let compacted = compact(&first);
    assert!(compacted.contains("\tfuture\t"), "{compacted:?}");
    assert_eq!(replay(&compacted).captures, first.captures);
}

#[test]
fn an_unknown_capture_kind_survives_replay_and_compact() {
    let payload = "created\t1733311333000-0\t1\thorogram\t3\t4\ta\tb\tc";
    let text = format!("{}{}", header(), with_checksum(payload));
    let first = replay(&text);
    assert_eq!(
        first.captures[0].kind,
        CaptureKind::Other(String::from("horogram"))
    );
    let compacted = compact(&first);
    assert!(compacted.contains("\thorogram\t"), "{compacted:?}");
    assert_eq!(replay(&compacted).captures, first.captures);
}

#[test]
fn unknown_record_kinds_are_kept_and_written_back_in_order() {
    let first = with_checksum("favourited\t1733311333000-0\t1");
    let second = with_checksum("moved\t1733311333000-0\t2");
    let text = format!(
        "{}{}{}{}",
        header(),
        encode(&created(0, CaptureKind::Screenshot)),
        first,
        second
    );
    let replayed = replay(&text);
    assert_eq!(replayed.unknown, 2);
    assert_eq!(
        replayed.unknown_lines,
        [first.trim_end_matches('\n'), second.trim_end_matches('\n')]
    );

    let compacted = compact(&replayed);
    let first_at = compacted.find("favourited").expect("the first line");
    let second_at = compacted.find("moved").expect("the second line");
    assert!(first_at < second_at);
    assert_eq!(replay(&compacted).unknown_lines, replayed.unknown_lines);
}

#[test]
fn the_headers_version_is_read() {
    let known = replay(&journal(&[]));
    assert_eq!(known.version, Some(VERSION));
    assert!(!known.newer_than_known);

    let newer = replay(&format!(
        "{}{}",
        with_checksum("#mdcap-journal 99"),
        encode(&created(0, CaptureKind::Screenshot))
    ));
    assert_eq!(newer.version, Some(99));
    assert!(newer.newer_than_known);
    assert_eq!(newer.captures.len(), 1);

    let none = replay(&encode(&created(0, CaptureKind::Screenshot)));
    assert_eq!(none.version, None);
    assert!(!none.newer_than_known);
}

#[test]
fn the_highest_id_seen_includes_deleted_captures() {
    let records = [
        created(1, CaptureKind::Screenshot),
        created(5, CaptureKind::Screenshot),
        Record::Deleted {
            id: id(5),
            extra: Vec::new(),
        },
        Record::Used {
            id: id(9),
            used: false,
            extra: Vec::new(),
        },
    ];
    let mut text = journal(&records);
    text.push_str(&with_checksum("favourited\t1733311333012-0\t1"));
    let replayed = replay(&text);
    assert_eq!(replayed.highest_id, Some(id(12)));

    let deleted_only = replay(&journal(&[
        created(5, CaptureKind::Screenshot),
        Record::Deleted {
            id: id(5),
            extra: Vec::new(),
        },
    ]));
    assert_eq!(deleted_only.highest_id, Some(id(5)));
}

#[test]
fn a_torn_last_line_only_needs_a_line_feed_before_the_next_record() {
    assert!(needs_newline_before_append(b"torn"));
    assert!(!needs_newline_before_append(b"whole\n"));
    assert!(!needs_newline_before_append(b""));

    let torn = "created\tbroken without a checksum";
    let good = encode(&created(0, CaptureKind::Screenshot));
    let next = encode(&created(1, CaptureKind::Screenshot));
    let mut file = format!("{}{}{torn}", header(), good);
    assert!(needs_newline_before_append(file.as_bytes()));
    file.push('\n');
    file.push_str(&next);
    let replayed = replay(&file);
    assert_eq!(replayed.captures.len(), 2);
    assert_eq!(replayed.damaged, 1);

    let fused = format!("{}{}{torn}{next}", header(), good);
    assert_eq!(replay(&fused).captures.len(), 1);
}

#[test]
fn fifty_thousand_records_replay_in_one_pass() {
    let mut text = header();
    for n in 0..50_000 {
        text.push_str(&encode(&created(n, CaptureKind::Screenshot)));
    }
    let replayed = replay(&text);
    assert_eq!(replayed.captures.len(), 50_000);
    assert_eq!(replayed.damaged, 0);
    assert_eq!(replayed.duplicates, 0);
}

#[test]
fn resuming_from_the_replayed_highest_id_stays_above_it() {
    let replayed = replay(&journal(&[
        created(5, CaptureKind::Screenshot),
        Record::Deleted {
            id: id(5),
            extra: Vec::new(),
        },
    ]));
    let highest = replayed.highest_id.expect("an id");
    let mut ids = crate::ids::Ids::resume(highest);
    assert!(ids.next(0) > highest);
}

fn used(n: u64, extra: &[&str]) -> Record {
    Record::Used {
        id: id(n),
        used: true,
        extra: extra.iter().map(ToString::to_string).collect(),
    }
}

#[test]
fn repair_drops_only_the_unreadable_lines_and_keeps_deleted_ids() {
    let deleted = encode(&Record::Deleted {
        id: id(2),
        extra: vec![],
    });
    let text = format!(
        "{}{}garbage\n{}{}{}{}{}",
        header(),
        encode(&created(1, CaptureKind::Screenshot)),
        encode(&used(1, &["selection=0,0,1,1"])),
        encode(&created(2, CaptureKind::Screenshot)),
        deleted,
        // A record of a kind a newer mdcap writes: intact, so it is kept, not damage.
        with_checksum("future-kind\t9\tx"),
        &encode(&created(3, CaptureKind::Screenshot))[..9],
    );
    assert_eq!(replay(&text).unknown_lines.len(), 1);
    let before = replay(&text);
    assert_eq!(before.damaged, 2);
    let repaired = without_damage(&text);
    let after = replay(&repaired);
    assert_eq!(after.damaged, 0);
    assert_eq!(after.captures, before.captures);
    assert_eq!(after.highest_id, before.highest_id);
    assert_eq!(after.unknown_lines, before.unknown_lines);
    // The deleted capture's records are still there, so its id cannot be handed out again.
    assert!(repaired.contains(deleted.as_str()));
    assert_eq!(after.highest_id, Some(id(2)));
    // Every kept line is one of the original's, in order.
    let mut original = text.lines();
    assert!(
        repaired
            .lines()
            .all(|kept| original.any(|line| line == kept))
    );
    // A journal with no damage is returned as it was; one without a header gets one.
    assert_eq!(without_damage(&repaired), repaired);
    let headless = without_damage(&encode(&created(1, CaptureKind::Screenshot)));
    assert_eq!(replay(&headless).version, Some(VERSION));
    assert_eq!(replay(&headless).captures.len(), 1);
}

#[test]
fn a_damaged_deletion_never_brings_the_capture_back() {
    let deleted = encode(&Record::Deleted {
        id: id(1),
        extra: vec![],
    });
    // Torn after the id's tab: readably the deletion of capture 1.
    let torn = after_id(&deleted);
    let text = format!(
        "{}{}{}{torn}\n{}",
        header(),
        encode(&created(1, CaptureKind::Screenshot)),
        encode(&created(2, CaptureKind::Screenshot)),
        encode(&created(3, CaptureKind::Screenshot)),
    );
    // Before the repair the capture is still listed (and marked uncertain).
    let before = replay(&text);
    assert!(before.captures.iter().any(|capture| capture.id == id(1)));
    assert!(before.uncertain.contains(&id(1)));
    let fixed = repair(&text);
    assert_eq!(fixed.dropped, 1);
    assert_eq!(fixed.deleted, vec![id(1)]);
    let after = replay(&fixed.text);
    assert_eq!(after.damaged, 0);
    // The repair must not resurrect it: it is deleted, its id stays used, the others stay.
    let ids: Vec<_> = after.captures.iter().map(|capture| capture.id).collect();
    assert_eq!(ids, vec![id(3), id(2)]);
    assert_eq!(after.highest_id, Some(id(3)));
    assert!(fixed.text.contains(deleted.as_str()));
    // A torn deletion of a capture that is already gone, or of an id that never existed,
    // adds nothing; a torn `used` record is only left out.
    let used_line = encode(&used(2, &["selection=0,0,1,1"]));
    let more = format!(
        "{}{torn}\n{}\n{}\n",
        fixed.text,
        after_id(&encode(&Record::Deleted {
            id: id(9),
            extra: vec![],
        })),
        after_id(&used_line),
    );
    let again = repair(&more);
    assert_eq!(again.dropped, 3);
    assert!(again.deleted.is_empty());
    assert_eq!(again.text, fixed.text);
}

#[test]
fn a_damaged_star_is_read_as_starred_and_a_repair_keeps_it_so() {
    let star = |n: u64, starred: bool| {
        encode(&Record::Starred {
            id: id(n),
            starred,
            extra: vec![],
        })
    };
    // Capture 1's star record is torn; capture 2 was unstarred by an intact record after a
    // torn one; capture 3 was never starred.
    let text = format!(
        "{}{}{}{}{}\n{}\n{}",
        header(),
        encode(&created(1, CaptureKind::Screenshot)),
        encode(&created(2, CaptureKind::Screenshot)),
        encode(&created(3, CaptureKind::Screenshot)),
        after_id(&star(1, true)),
        after_id(&star(2, true)),
        star(2, false),
    );
    let before = replay(&text);
    assert_eq!(before.damaged, 2);
    // Doubt is read towards keeping: starred, and named as assumed.
    assert!(before.get(id(1)).unwrap().starred);
    assert!(before.star_assumed.contains(&id(1)));
    // A later intact record settles it; no doubt is left.
    assert!(!before.get(id(2)).unwrap().starred);
    assert!(!before.star_assumed.contains(&id(2)));
    assert!(!before.get(id(3)).unwrap().starred);
    // It casts no doubt on the pixels.
    assert!(before.uncertain.is_empty());

    let fixed = repair(&text);
    assert_eq!(fixed.dropped, 2);
    assert_eq!(fixed.starred, vec![id(1)]);
    let after = replay(&fixed.text);
    assert_eq!(after.damaged, 0);
    assert!(after.star_assumed.is_empty());
    // The clean journal must not read as "not starred".
    assert!(
        after.get(id(1)).unwrap().starred,
        "the repair turned a damaged star into a definite unstarred capture"
    );
    assert!(!after.get(id(2)).unwrap().starred);
    assert_eq!(after.captures, before.captures);
    // Whatever the torn line would have said, even a readable "false" with a torn checksum.
    let torn_false = &star(3, false)[..star(3, false).len() - 4];
    let doubt = replay(&format!("{}{torn_false}\n", fixed.text));
    assert!(doubt.get(id(3)).unwrap().starred);
    assert_eq!(doubt.star_assumed.len(), 1);
}

/// A record torn right after its id's tab: the word and the whole id are readable.
fn after_id(line: &str) -> &str {
    let word = line.find('\t').unwrap();
    &line[..word + 1 + line[word + 1..].find('\t').unwrap() + 1]
}

#[test]
fn a_damaged_line_without_a_readable_id_locks_no_capture() {
    // One unreadable line must not make every earlier capture view-only for good.
    let text = format!(
        "{}{}{}garbage without an id\n{}{}",
        header(),
        encode(&created(1, CaptureKind::Screenshot)),
        encode(&used(1, &["selection=0,0,1,1"])),
        encode(&created(2, CaptureKind::Screenshot)),
        encode(&used(2, &["selection=0,0,2,2"])),
    );
    let replayed = replay(&text);
    assert_eq!(replayed.damaged, 1);
    assert!(replayed.uncertain.is_empty());
}

#[test]
fn damage_in_a_record_that_cannot_change_pixels_locks_no_capture() {
    for record in [
        Record::Starred {
            id: id(1),
            starred: true,
            extra: vec![],
        },
        Record::Annotated {
            id: id(1),
            annotated: true,
            extra: vec![],
        },
        Record::Exported {
            id: id(1),
            path: "C:\\out\\a.png".into(),
            extra: vec![],
        },
    ] {
        let whole = encode(&record);
        // Torn after the id's tab: the word and the id are both readable.
        let torn = after_id(&whole);
        let text = format!(
            "{}{}{}{torn}\n",
            header(),
            encode(&created(1, CaptureKind::Screenshot)),
            encode(&used(1, &["selection=0,0,1,1"])),
        );
        let replayed = replay(&text);
        assert_eq!(replayed.damaged, 1, "{torn:?}");
        assert!(replayed.uncertain.is_empty(), "{torn:?}");
    }
}

#[test]
fn a_later_intact_use_record_settles_earlier_damage() {
    let whole = encode(&used(1, &["selection=0,0,9,9"]));
    let torn = after_id(&whole);
    let text = format!(
        "{}{}{torn}\n{}",
        header(),
        encode(&created(1, CaptureKind::Screenshot)),
        encode(&used(1, &["selection=0,0,1,1"])),
    );
    let replayed = replay(&text);
    assert_eq!(replayed.damaged, 1);
    assert!(replayed.uncertain.is_empty());
}

#[test]
fn a_torn_record_that_still_names_its_capture_leaves_the_others_alone() {
    let whole = encode(&used(1, &["selection=0,0,1,1"]));
    // Torn after the id's tab: the id field is complete.
    let torn = &whole[..whole.find("\t1\t").unwrap() + 3];
    let text = format!(
        "{}{}{}{}{torn}\n",
        header(),
        encode(&created(1, CaptureKind::Screenshot)),
        encode(&created(2, CaptureKind::Screenshot)),
        encode(&used(2, &["selection=0,0,2,2"])),
    );
    let replayed = replay(&text);
    assert_eq!(replayed.damaged, 1);
    assert_eq!(replayed.uncertain, HashSet::from([id(1)]));

    // Torn inside the id: nothing names a capture, so none is locked.
    let inside = &whole[..whole.find('\t').unwrap() + 5];
    let text = format!(
        "{}{}{}{}{inside}\n",
        header(),
        encode(&created(1, CaptureKind::Screenshot)),
        encode(&created(2, CaptureKind::Screenshot)),
        encode(&used(2, &["selection=0,0,2,2"])),
    );
    assert!(replay(&text).uncertain.is_empty());
}

#[test]
fn a_torn_header_casts_no_doubt_on_the_captures_after_it() {
    let text = format!(
        "#mdcap-jour\n{}",
        encode(&created(1, CaptureKind::Screenshot))
    );
    let replayed = replay(&text);
    assert_eq!(replayed.damaged, 1);
    assert!(replayed.uncertain.is_empty());
}

fn edit(capture: u64, bytes: &[u8], replaces: Option<&[u8]>) -> Record {
    Record::Annotated {
        id: id(capture),
        annotated: true,
        extra: vec![
            format!("objects={}", crate::revision::Revision::of(bytes)),
            format!(
                "replaces={}",
                replaces.map_or("none".into(), |bytes| crate::revision::Revision::of(bytes)
                    .to_string())
            ),
        ],
    }
}

#[test]
fn the_latest_intact_record_names_the_annotation_revision_by_content() {
    use crate::revision::Revision;
    let initial = format!("initial_objects={}", Revision::of(b"first"));
    let base = format!(
        "{}{}{}",
        header(),
        encode(&created(1, CaptureKind::Screenshot)),
        encode(&used(1, &["selection=0,0,1,1", &initial])),
    );
    let state = |text: &str| replay(text).get(id(1)).unwrap().annotation_state();
    assert_eq!(
        state(&base),
        AnnotationState::Initial(Revision::of(b"first"))
    );
    let saved = format!("{base}{}", encode(&edit(1, b"second", None)));
    assert_eq!(
        state(&saved),
        AnnotationState::Edited {
            current: Revision::of(b"second"),
            replaces: None
        }
    );
    let again = format!("{saved}{}", encode(&edit(1, b"third", Some(b"second"))));
    assert_eq!(
        state(&again),
        AnnotationState::Edited {
            current: Revision::of(b"third"),
            replaces: Some(Revision::of(b"second"))
        }
    );
    // A compacted journal commits the same revision.
    assert_eq!(state(&compact(&replay(&again))), state(&again));
    // A record that says "annotated" without a whole revision names none.
    for extra in [
        vec![],
        vec!["objects=0123456789abcdef".to_owned()],
        vec![format!("objects={}", Revision::of(b"x"))],
        vec![
            format!("objects={}", Revision::of(b"x")),
            "replaces=".to_owned(),
        ],
        vec![
            format!("objects={}", Revision::of(b"x")),
            format!("objects={}", Revision::of(b"y")),
            "replaces=none".to_owned(),
        ],
    ] {
        let text = format!(
            "{}{}{}{}",
            header(),
            encode(&created(1, CaptureKind::Screenshot)),
            encode(&used(1, &["selection=0,0,1,1"])),
            encode(&Record::Annotated {
                id: id(1),
                annotated: true,
                extra: extra.clone(),
            })
        );
        assert_eq!(state(&text), AnnotationState::Unreadable, "{extra:?}");
    }
    let twice = format!(
        "{}{}{}",
        header(),
        encode(&created(1, CaptureKind::Screenshot)),
        encode(&used(1, &["selection=0,0,1,1", &initial, &initial])),
    );
    assert_eq!(state(&twice), AnnotationState::Unreadable);
    let none = format!(
        "{}{}{}",
        header(),
        encode(&created(1, CaptureKind::Screenshot)),
        encode(&used(1, &["selection=0,0,1,1"])),
    );
    assert_eq!(state(&none), AnnotationState::None);
}

#[test]
fn damage_that_may_hide_an_annotation_record_is_counted_whatever_its_id_reads_as() {
    let whole = encode(&edit(1, b"second", None));
    let base = format!(
        "{}{}{}",
        header(),
        encode(&created(1, CaptureKind::Screenshot)),
        encode(&used(1, &["selection=0,0,1,1"])),
    );
    // Torn inside the id: no capture is named.
    let inside = &whole[..whole.find('\t').unwrap() + 5];
    let replayed = replay(&format!("{base}{inside}\n"));
    assert_eq!((replayed.damaged, replayed.stray_damage), (1, 1));
    assert!(replayed.annotation_uncertain.is_empty());
    // One digit of the id changed: the line names another capture, and that proves nothing.
    let other = whole.replacen(&id(1).to_text(), &id(2).to_text(), 1);
    assert_ne!(other, whole);
    let replayed = replay(&format!("{base}{other}"));
    assert_eq!((replayed.damaged, replayed.stray_damage), (1, 1));
    assert!(replayed.annotation_uncertain.is_empty());
    // Torn inside the record word, and a line of nothing recognisable.
    for line in ["annot", "x\ty\tz"] {
        assert_eq!(replay(&format!("{base}{line}\n")).stray_damage, 1, "{line}");
    }
    // A readable annotation record of this capture is both attributed and counted.
    let torn = after_id(&whole);
    let replayed = replay(&format!("{base}{torn}\n"));
    assert_eq!(replayed.stray_damage, 1);
    assert_eq!(replayed.annotation_uncertain, HashSet::from([id(1)]));
    // Records that cannot commit annotations, and a torn version line, are not counted.
    for record in [
        Record::Starred {
            id: id(1),
            starred: true,
            extra: vec![],
        },
        Record::Exported {
            id: id(1),
            path: "C:\\out\\a.png".into(),
            extra: vec![],
        },
        Record::Deleted {
            id: id(1),
            extra: vec![],
        },
    ] {
        let whole = encode(&record);
        let torn = &whole[..whole.find('\t').unwrap() + 3];
        let replayed = replay(&format!("{base}{torn}\n"));
        assert_eq!((replayed.damaged, replayed.stray_damage), (1, 0), "{torn}");
    }
    let replayed = replay(&format!(
        "#mdcap-jour\n{}",
        encode(&created(1, CaptureKind::Screenshot))
    ));
    assert_eq!((replayed.damaged, replayed.stray_damage), (1, 0));
}

#[test]
fn a_repair_keeps_the_doubt_about_captures_the_caller_names() {
    let whole = encode(&edit(1, b"second", None));
    let inside = &whole[..whole.find('\t').unwrap() + 5];
    let text = format!(
        "{}{}{}{}{}{inside}\n",
        header(),
        encode(&created(1, CaptureKind::Screenshot)),
        encode(&used(1, &["selection=0,0,1,1"])),
        encode(&created(2, CaptureKind::Screenshot)),
        encode(&used(2, &["selection=0,0,1,1"])),
    );
    // Without a name the repair cannot know which capture the lost record was about.
    let plain = replay(&repair(&text).text);
    assert_eq!((plain.damaged, plain.stray_damage), (0, 0));
    assert!(plain.annotation_uncertain.is_empty());
    // Named captures stay uncertain; an id that is not live is ignored.
    let marked = replay(&repair_marking(&text, &[id(1), id(1), id(9)]).text);
    assert_eq!(marked.damaged, 0);
    assert_eq!(marked.annotation_uncertain, HashSet::from([id(1)]));
    // Only an intact revision record settles it, and a second repair keeps it.
    let again = replay(&repair(&compact(&marked)).text);
    assert_eq!(again.annotation_uncertain, HashSet::from([id(1)]));
    let settled = format!(
        "{}{}",
        repair_marking(&text, &[id(1)]).text,
        encode(&edit(1, b"third", Some(b"second")))
    );
    assert!(replay(&settled).annotation_uncertain.is_empty());
}
