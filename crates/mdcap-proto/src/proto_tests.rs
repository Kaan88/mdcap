use super::{FromChild, Outcome, ProtoError, Stay, ToChild, VERSION, args, exit};
use mdcap_model::keytable::{After, Mode};

/// Every mode the hotkey table offers, in declaration order.
fn all_modes() -> Vec<Mode> {
    vec![
        Mode::Select,
        Mode::Window,
        Mode::Display,
        Mode::AllDisplays,
        Mode::LastRegion,
        Mode::Preset(String::from("1280x720")),
        Mode::SelectAfterDelay(5),
        Mode::Scroll,
        Mode::Record,
        Mode::RecordLastRegion,
    ]
}

/// Every after-capture choice, in declaration order.
fn all_afters() -> Vec<After> {
    vec![
        After::AsSetting,
        After::Annotate,
        After::Quiet,
        After::OpenEditor,
    ]
}

/// Every outcome, in declaration order.
fn all_outcomes() -> Vec<Outcome> {
    vec![
        Outcome::Copied,
        Outcome::Saved,
        Outcome::CopiedAndSaved,
        Outcome::Pinned,
        Outcome::OpenedInEditor,
        Outcome::Cancelled,
        Outcome::Discarded,
        Outcome::RecordingStarted,
    ]
}

/// The words each outcome is written as, beside [`all_outcomes`].
fn outcome_words() -> Vec<&'static str> {
    vec![
        "copied",
        "saved",
        "copied-and-saved",
        "pinned",
        "opened-in-editor",
        "cancelled",
        "discarded",
        "recording-started",
    ]
}

fn assert_round_trips_to_child(message: &ToChild) {
    let line = message.encode();
    assert!(line.starts_with(frame!("\t")), "{line:?}");
    assert!(line.ends_with('\n'), "{line:?}");
    assert!(!line[..line.len() - 1].contains('\n'), "{line:?}");
    assert_eq!(ToChild::decode(&line), Ok(message.clone()));
    assert_eq!(
        ToChild::decode(line.trim_end_matches('\n')),
        Ok(message.clone())
    );
}

fn assert_round_trips_from_child(message: &FromChild) {
    let line = message.encode();
    assert!(line.starts_with(frame!("\t")), "{line:?}");
    assert!(line.ends_with('\n'), "{line:?}");
    assert!(!line[..line.len() - 1].contains('\n'), "{line:?}");
    assert_eq!(FromChild::decode(&line), Ok(message.clone()));
    assert_eq!(
        FromChild::decode(line.trim_end_matches('\n')),
        Ok(message.clone())
    );
}

#[test]
fn the_wire_version_has_a_build_fingerprint() {
    assert!(VERSION.starts_with(concat!("v3-", env!("CARGO_PKG_VERSION"))));
    assert!(!VERSION.contains(['\t', '\n', ' ']));
}

#[test]
fn the_example_lines_are_exact() {
    let shot = ToChild::Shot {
        mode: Mode::Select,
        after: After::AsSetting,
        hotkey_qpc: 123_456_789,
    };
    assert_eq!(
        shot.encode(),
        frame!("\tshot\tselect\tas-setting\t123456789\n")
    );
    assert_eq!(
        ToChild::decode(frame!("\tshot\tselect\tas-setting\t123456789\n")),
        Ok(shot)
    );

    assert_eq!(ToChild::Cancel.encode(), frame!("\tcancel\n"));
    assert_eq!(ToChild::decode(frame!("\tcancel\n")), Ok(ToChild::Cancel));
    assert_eq!(ToChild::Quit.encode(), frame!("\tquit\n"));
    assert_eq!(ToChild::decode(frame!("\tquit\n")), Ok(ToChild::Quit));

    assert_eq!(FromChild::Ready.encode(), frame!("\tready\n"));
    assert_eq!(FromChild::decode(frame!("\tready\n")), Ok(FromChild::Ready));

    let visible = FromChild::Visible {
        pixels_ms: 29,
        visible_ms: 54,
    };
    assert_eq!(visible.encode(), frame!("\tvisible\t29\t54\n"));
    assert_eq!(
        FromChild::decode(frame!("\tvisible\t29\t54\n")),
        Ok(visible)
    );

    let done = FromChild::Done {
        id: String::from("0d6f8c1a"),
        outcome: Outcome::Copied,
    };
    assert_eq!(done.encode(), frame!("\tdone\t0d6f8c1a\tcopied\n"));
    assert_eq!(
        FromChild::decode(frame!("\tdone\t0d6f8c1a\tcopied\n")),
        Ok(done)
    );

    let failed = FromChild::Failed {
        reason: String::from("clipboard busy"),
    };
    assert_eq!(failed.encode(), frame!("\tfailed\tclipboard busy\n"));
    assert_eq!(
        FromChild::decode(frame!("\tfailed\tclipboard busy\n")),
        Ok(failed)
    );
}

#[test]
fn every_mode_and_every_after_round_trips() {
    for mode in all_modes() {
        for after in all_afters() {
            let message = ToChild::Shot {
                mode: mode.clone(),
                after,
                hotkey_qpc: 9_007_199_254_740_993,
            };
            assert_round_trips_to_child(&message);
        }
    }
    assert_round_trips_to_child(&ToChild::Quit);
}

#[test]
fn every_from_child_variant_round_trips() {
    assert_round_trips_from_child(&FromChild::Ready);
    assert_round_trips_from_child(&FromChild::Edit { id: "123-1".into() });
    for stay in [Stay::InUse, Stay::Notice] {
        assert_round_trips_from_child(&FromChild::Staying(stay));
    }
    for line in [frame!("\tstaying\n"), frame!("\tstaying\tfor-ever\n")] {
        assert!(matches!(
            FromChild::decode(line),
            Err(ProtoError::BadField { field: "stay", .. })
        ));
    }
    assert_round_trips_from_child(&FromChild::Diagnostic {
        detail: "recorder\tfailed\nmore".into(),
    });
    let attempt = crate::PickerAttempt {
        session: crate::recording::SessionToken(u128::MAX),
        attempt: crate::recording::AttemptId(u64::MAX),
        sequence: u64::MAX,
        process: crate::recording::ProcessIdentity {
            pid: u32::MAX,
            created_at: u64::MAX,
        },
    };
    assert_round_trips_from_child(&FromChild::RecordingAttempt(attempt));
    assert_round_trips_from_child(&FromChild::RecordingAccepting(attempt));
    // A line without the sequence and the process is another build's and is refused whole.
    assert!(FromChild::decode(frame!("\trecording-attempt\t1\t2\n")).is_err());
    assert_round_trips_from_child(&FromChild::Visible {
        pixels_ms: 0,
        visible_ms: 0,
    });
    assert_round_trips_from_child(&FromChild::Visible {
        pixels_ms: u32::MAX,
        visible_ms: 54,
    });
    for outcome in all_outcomes() {
        assert_round_trips_from_child(&FromChild::Done {
            id: String::from("c-0001"),
            outcome,
        });
    }
    assert_round_trips_from_child(&FromChild::Failed {
        reason: String::from("the overlay could not be shown"),
    });
    assert_round_trips_from_child(&FromChild::Failed {
        reason: String::new(),
    });
}

#[test]
fn every_outcome_round_trips() {
    for (outcome, word) in all_outcomes().into_iter().zip(outcome_words()) {
        assert_eq!(outcome.to_text(), word);
        assert_eq!(Outcome::parse(word), Some(outcome));
        assert_eq!(Outcome::parse(&word.to_ascii_uppercase()), Some(outcome));
        assert_eq!(
            FromChild::decode(&format!("{VERSION}\tdone\tc-1\t{word}\n")),
            Ok(FromChild::Done {
                id: String::from("c-1"),
                outcome,
            })
        );
    }
    assert_eq!(Outcome::parse("sent"), None);
    assert_eq!(Outcome::parse(""), None);
}

#[test]
fn a_reason_with_a_tab_a_newline_a_carriage_return_and_a_backslash_survives() {
    let reason = String::from("clipboard busy\tline\nnext\rback\\slash");
    let message = FromChild::Failed {
        reason: reason.clone(),
    };
    let line = message.encode();
    assert_eq!(
        line,
        frame!("\tfailed\tclipboard busy\\tline\\nnext\\rback\\\\slash\n")
    );
    assert_eq!(line.matches('\t').count(), 2, "{line:?}");
    assert_eq!(line.matches('\n').count(), 1, "{line:?}");
    assert_eq!(line.matches('\r').count(), 0, "{line:?}");
    assert_eq!(FromChild::decode(&line), Ok(message));
}

#[test]
fn a_preset_name_with_a_tab_survives() {
    let mode = Mode::Preset(String::from("Wide\tTall"));
    let message = ToChild::Shot {
        mode: mode.clone(),
        after: After::Quiet,
        hotkey_qpc: 7,
    };
    let line = message.encode();
    assert_eq!(line, frame!("\tshot\tpreset:Wide\\tTall\tquiet\t7\n"));
    assert_eq!(line.matches('\t').count(), 4, "{line:?}");
    assert_eq!(ToChild::decode(&line), Ok(message));
}

#[test]
fn a_capture_id_with_a_backslash_survives() {
    let id = String::from("odd\\id");
    let message = FromChild::Done {
        id: id.clone(),
        outcome: Outcome::Saved,
    };
    let line = message.encode();
    assert_eq!(line, frame!("\tdone\todd\\\\id\tsaved\n"));
    assert_eq!(FromChild::decode(&line), Ok(message));
}

#[test]
fn an_empty_line_is_refused() {
    assert_eq!(ToChild::decode(""), Err(ProtoError::Empty));
    assert_eq!(FromChild::decode(""), Err(ProtoError::Empty));
    assert_eq!(ToChild::decode("\n"), Err(ProtoError::Empty));
    assert_eq!(FromChild::decode("\r\n"), Err(ProtoError::Empty));
}

#[test]
fn a_newer_or_older_version_is_refused() {
    assert_eq!(
        ToChild::decode("v2\tshot\tselect\tas-setting\t1\n"),
        Err(ProtoError::WrongVersion(String::from("v2")))
    );
    assert_eq!(
        FromChild::decode("v2\tready\n"),
        Err(ProtoError::WrongVersion(String::from("v2")))
    );
    assert_eq!(
        FromChild::decode(frame!("0\tready\n")),
        Err(ProtoError::WrongVersion(String::from(frame!("0"))))
    );
    assert_eq!(
        ToChild::decode("shot\tselect\tas-setting\t1\n"),
        Err(ProtoError::WrongVersion(String::from("shot")))
    );
}

#[test]
fn an_unknown_message_word_is_refused() {
    assert_eq!(
        ToChild::decode(frame!("\tcapture\n")),
        Err(ProtoError::UnknownMessage(String::from("capture")))
    );
    assert_eq!(
        FromChild::decode(frame!("\tpixels\t29\n")),
        Err(ProtoError::UnknownMessage(String::from("pixels")))
    );
    assert_eq!(
        ToChild::decode(frame!("\t\n")),
        Err(ProtoError::UnknownMessage(String::new()))
    );
}

#[test]
fn a_missing_message_word_is_a_bad_field() {
    assert_eq!(
        ToChild::decode(frame!("")),
        Err(ProtoError::BadField {
            message: "is missing",
            field: "message",
        })
    );
    assert_eq!(
        FromChild::decode(frame!("\n")),
        Err(ProtoError::BadField {
            message: "is missing",
            field: "message",
        })
    );
}

#[test]
fn a_shot_field_that_cannot_be_read_is_named() {
    assert_eq!(
        ToChild::decode(frame!("\tshot\tselect\tas-setting\n")),
        Err(ProtoError::BadField {
            message: "is missing",
            field: "hotkey_qpc",
        })
    );
    assert_eq!(
        ToChild::decode(frame!("\tshot\tselect\tas-setting\tsoon\n")),
        Err(ProtoError::BadField {
            message: "is not a whole number",
            field: "hotkey_qpc",
        })
    );
    assert_eq!(
        ToChild::decode(frame!("\tshot\tselect\tas-setting\t-1\n")),
        Err(ProtoError::BadField {
            message: "is not a whole number",
            field: "hotkey_qpc",
        })
    );
    assert_eq!(
        ToChild::decode(frame!("\tshot\tselect\n")),
        Err(ProtoError::BadField {
            message: "is missing",
            field: "after",
        })
    );
    assert_eq!(
        ToChild::decode(frame!("\tshot\n")),
        Err(ProtoError::BadField {
            message: "is missing",
            field: "mode",
        })
    );
    assert_eq!(
        ToChild::decode(frame!("\tshot\tblur\tas-setting\t1\n")),
        Err(ProtoError::BadField {
            message: "is not a mode this version knows",
            field: "mode",
        })
    );
    assert_eq!(
        ToChild::decode(frame!("\tshot\tdelay:five\tas-setting\t1\n")),
        Err(ProtoError::BadField {
            message: "is not a mode this version knows",
            field: "mode",
        })
    );
    assert_eq!(
        ToChild::decode(frame!("\tshot\tselect\tlater\t1\n")),
        Err(ProtoError::BadField {
            message: "is not an after-capture choice this version knows",
            field: "after",
        })
    );
}

#[test]
fn a_from_child_field_that_cannot_be_read_is_named() {
    assert_eq!(
        FromChild::decode(frame!("\tvisible\t29\n")),
        Err(ProtoError::BadField {
            message: "is missing",
            field: "visible_ms",
        })
    );
    assert_eq!(
        FromChild::decode(frame!("\tvisible\tx\t54\n")),
        Err(ProtoError::BadField {
            message: "is not a whole number",
            field: "pixels_ms",
        })
    );
    assert_eq!(
        FromChild::decode(frame!("\tvisible\t29\t-54\n")),
        Err(ProtoError::BadField {
            message: "is not a whole number",
            field: "visible_ms",
        })
    );
    assert_eq!(
        FromChild::decode(frame!("\tdone\n")),
        Err(ProtoError::BadField {
            message: "is missing",
            field: "id",
        })
    );
    assert_eq!(
        FromChild::decode(frame!("\tdone\tc-42\n")),
        Err(ProtoError::BadField {
            message: "is missing",
            field: "outcome",
        })
    );
    assert_eq!(
        FromChild::decode(frame!("\tdone\tc-42\tsmashed\n")),
        Err(ProtoError::BadField {
            message: "is not an outcome this version knows",
            field: "outcome",
        })
    );
    assert_eq!(
        FromChild::decode(frame!("\tfailed\n")),
        Err(ProtoError::BadField {
            message: "is missing",
            field: "reason",
        })
    );
}

#[test]
fn a_broken_escape_is_a_bad_field() {
    let broken = ProtoError::BadField {
        message: "has a backslash that does not start an escape (\\t, \\n, \\r or \\\\)",
        field: "reason",
    };
    assert_eq!(
        FromChild::decode(frame!("\tfailed\ta\\qb\n")),
        Err(broken.clone())
    );
    assert_eq!(FromChild::decode(frame!("\tfailed\ta\\\n")), Err(broken));
    assert_eq!(
        FromChild::decode(frame!("\tdone\tc\\q\tcopied\n")),
        Err(ProtoError::BadField {
            message: "has a backslash that does not start an escape (\\t, \\n, \\r or \\\\)",
            field: "id",
        })
    );
    assert_eq!(
        ToChild::decode(frame!("\tshot\tpreset:a\\q\tquiet\t1\n")),
        Err(ProtoError::BadField {
            message: "has a backslash that does not start an escape (\\t, \\n, \\r or \\\\)",
            field: "mode",
        })
    );
}

#[test]
fn crlf_ending_is_accepted() {
    assert_eq!(
        FromChild::decode(frame!("\tready\r\n")),
        Ok(FromChild::Ready)
    );
    assert_eq!(
        ToChild::decode(frame!("\tshot\tselect\tas-setting\t123456789\r\n")),
        Ok(ToChild::Shot {
            mode: Mode::Select,
            after: After::AsSetting,
            hotkey_qpc: 123_456_789,
        })
    );
    assert_eq!(
        FromChild::decode(frame!("\tvisible\t29\t54\r\n")),
        Ok(FromChild::Visible {
            pixels_ms: 29,
            visible_ms: 54,
        })
    );
}

#[test]
fn extra_trailing_fields_are_ignored() {
    assert_eq!(
        ToChild::decode(frame!("\tquit\tsome-future-field\n")),
        Ok(ToChild::Quit)
    );
    assert_eq!(
        ToChild::decode(frame!("\tshot\tselect\tas-setting\t1\tfuture\n")),
        Ok(ToChild::Shot {
            mode: Mode::Select,
            after: After::AsSetting,
            hotkey_qpc: 1,
        })
    );
    assert_eq!(
        FromChild::decode(frame!("\tready\t2027\n")),
        Ok(FromChild::Ready)
    );
    assert_eq!(
        FromChild::decode(frame!("\tvisible\t29\t54\tgpu\n")),
        Ok(FromChild::Visible {
            pixels_ms: 29,
            visible_ms: 54,
        })
    );
    assert_eq!(
        FromChild::decode(frame!("\tdone\tc-42\tcopied\tnote\n")),
        Ok(FromChild::Done {
            id: String::from("c-42"),
            outcome: Outcome::Copied,
        })
    );
    assert_eq!(
        FromChild::decode(frame!("\tfailed\tclipboard busy\tmore\n")),
        Ok(FromChild::Failed {
            reason: String::from("clipboard busy"),
        })
    );
}

#[test]
fn errors_read_as_plain_words() {
    assert_eq!(ProtoError::Empty.to_string(), "the line is empty");
    assert_eq!(
        ProtoError::WrongVersion(String::from("v2")).to_string(),
        format!("the line starts with protocol version \"v2\", not \"{VERSION}\"")
    );
    assert_eq!(
        ProtoError::UnknownMessage(String::from("pixels")).to_string(),
        "the message word \"pixels\" is not one this version knows"
    );
    assert_eq!(
        ProtoError::BadField {
            message: "is missing",
            field: "visible_ms",
        }
        .to_string(),
        "the visible_ms field is missing"
    );

    let error = ProtoError::Empty;
    let shared: &dyn std::error::Error = &error;
    assert_eq!(shared.to_string(), "the line is empty");
}

#[test]
fn the_arguments_and_exit_codes_match_the_design() {
    assert_eq!(args::SHOT, "shot");
    assert_eq!(args::UI, "ui");
    assert_eq!(args::RECORD, "record");
    assert_eq!(args::RECOVER_RECORDINGS, "recover-recordings");
    assert_eq!(args::COMPLETE, "complete");
    assert_eq!(args::CODEC, "codec");
    assert_eq!(args::PIN, "pin");
    assert_eq!(args::STANDBY, "--standby");

    assert_eq!(exit::OK, 0);
    assert_eq!(exit::FAILED, 1);
    assert_eq!(exit::BAD_ARGUMENTS, 2);
    assert_eq!(exit::PROTOCOL, 3);
}
