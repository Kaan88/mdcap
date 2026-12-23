use super::*;
use crate::{FromChild, Outcome, ToChild};
use mdcap_model::{
    keytable::{After, Mode},
    recording::WorkerEvent,
};

const REQUEST: RequestId = RequestId {
    client: 17,
    session_nonce: u128::MAX,
    sequence: u64::MAX,
};
const SESSION: SessionToken = SessionToken(u128::MAX);
const SELECTION: Selection = Selection {
    attempt: AttemptId(27),
    generation: 42,
};
const PROCESS: ProcessIdentity = ProcessIdentity {
    pid: u32::MAX,
    created_at: u64::MAX,
};

fn request(command: Command) -> Request {
    Request {
        session: Some(SESSION),
        id: REQUEST,
        command,
    }
}

fn request_round_trip(message: Request) {
    let line = encode_request(&message).unwrap();
    assert!(line.starts_with(frame!("\trecord-command\t")));
    assert_eq!(line.matches('\n').count(), 1);
    assert_eq!(decode_request(&line), Ok(message.clone()));
    assert_eq!(decode_request(&line.replace('\n', "\r\n")), Ok(message));
}

#[test]
fn application_path_survives_arm_and_accept_framing() {
    let executable = "C:\\Users\\Player\\Müzik.exe".to_owned();
    request_round_trip(request(Command::ArmApplication {
        attempt: SELECTION.attempt,
        monitor: 1,
        application: ApplicationIdentity {
            process: PROCESS,
            executable: executable.clone(),
        },
    }));
    request_round_trip(request(Command::AcceptApplication {
        selection: SELECTION,
        options: Options {
            sound: Sound::Application(PROCESS),
            ..Options::default()
        },
        executable,
    }));
}

fn response_round_trip(message: FromRecorder) {
    let line = message.encode().unwrap();
    assert!(line.starts_with(frame!("\trecord-")));
    assert_eq!(line.matches('\n').count(), 1);
    assert_eq!(FromRecorder::decode(&line), Ok(message.clone()));
    assert_eq!(
        FromRecorder::decode(&line.replace('\n', "\r\n")),
        Ok(message)
    );
}

fn exchange_request(recorder: &mut Recorder, frame: &[u8]) -> (FromRecorder, Option<Effect>) {
    let (response, effect) = handle_request(recorder, frame);
    let encoded = response.encode().unwrap();
    (FromRecorder::decode(&encoded).unwrap(), effect)
}

fn populated_status(phase: Phase) -> Status {
    Status {
        session: SESSION,
        sequence: u64::MAX,
        selection: Some(SELECTION),
        phase,
        desired: Some(DesiredState::Stopped),
        capture_id: Some(CaptureId::new(u64::MAX, u64::MAX)),
        elapsed_100ns: u64::MAX,
        durable: DurableProgress {
            end_100ns: u64::MAX - 1,
            bytes: u64::MAX,
            fragments: 15,
        },
        dropped_frames: u64::MAX,
        discard_confirmation: Some(77),
        reason: Some(Reason::Diagnostic {
            operation: "yaz\t\r\n\\".into(),
            detail: "ディスク\tfull\r\nC:\\recording".into(),
            code: Some(i32::MIN),
        }),
        sound_level: None,
        controls_unavailable: false,
        sound_warning: None,
        video_warning: None,
        sound_application: None,

        kept_100ns: None,
    }
}

#[test]
fn application_notice_uses_application_wording_and_keeps_the_source_name() {
    use mdcap_model::recording::{APPLICATION_SOUND_EXITED, APPLICATION_SOUND_UNAVAILABLE};

    for (reason, expected) in [
        (
            APPLICATION_SOUND_EXITED,
            "The selected application exited. Its audio is silent.",
        ),
        (
            APPLICATION_SOUND_UNAVAILABLE,
            "Application audio is unavailable. Its track is silent.",
        ),
    ] {
        let mut status = populated_status(Phase::Finished);
        status.sound_warning = Some(format!("{reason} Details"));
        status.sound_application = Some("Müzik player".into());
        status.kept_100ns = Some(90);
        status.controls_unavailable = true;
        let message = FromRecorder::Status(status);
        let FromRecorder::Status(decoded) =
            FromRecorder::decode(&message.encode().unwrap()).unwrap()
        else {
            panic!()
        };
        assert_eq!(decoded.sound_application.as_deref(), Some("Müzik player"));
        assert_eq!(
            application_sound_notice(decoded.sound_warning.as_deref().unwrap()),
            Some(expected)
        );
        assert_eq!(FromRecorder::Status(decoded), message);
    }
    assert_eq!(
        application_sound_notice("The default render device disconnected"),
        None
    );
    request_round_trip(request(Command::Accept {
        selection: SELECTION,
        options: Options {
            sound: Sound::RegionApplication,
            ..Options::default()
        },
    }));
}

#[test]
fn the_sound_notice_names_the_source_that_was_lost() {
    use mdcap_model::recording::{
        APPLICATION_SOUND_EXITED, APPLICATION_SOUND_INTERRUPTED, APPLICATION_SOUND_LATE,
        APPLICATION_SOUND_PENDING, APPLICATION_SOUND_UNAVAILABLE, APPLICATION_SOUND_UNTIMED,
        DEVICE_SOUND_WARNING,
    };

    // The recorder's own texts for the two application reasons that end in silence.
    let exited = format!("{APPLICATION_SOUND_EXITED} Its audio is silent.");
    let unavailable = format!(
        "{APPLICATION_SOUND_UNAVAILABLE} (activation timed out). The audio track is silent."
    );
    for (warning, headline) in [
        (
            exited.as_str(),
            "The selected application exited. Its audio is silent.",
        ),
        (
            unavailable.as_str(),
            "Application audio is unavailable. Its track is silent.",
        ),
        (
            APPLICATION_SOUND_PENDING,
            "Application audio is still opening.",
        ),
        (APPLICATION_SOUND_LATE, "Application audio started late."),
        (
            APPLICATION_SOUND_UNTIMED,
            "Application audio is incomplete in this recording.",
        ),
        (
            APPLICATION_SOUND_INTERRUPTED,
            "Application audio was interrupted. Some of it is silent.",
        ),
    ] {
        let notice = sound_notice(warning);
        assert_eq!(notice.text, headline);
        assert!(!notice.text.contains("System sound"), "{warning}");
        assert_eq!(notice.detail.as_deref(), Some(warning));
    }
    // System sound keeps the wording the tray already uses.
    assert_eq!(
        sound_notice(DEVICE_SOUND_WARNING),
        SoundNotice {
            text: DEVICE_SOUND_WARNING.into(),
            detail: None,
        }
    );
    assert_eq!(
        sound_notice("capture loopback: Loopback ended"),
        SoundNotice {
            text: "System sound is missing or incomplete in this recording.".into(),
            detail: Some("capture loopback: Loopback ended".into()),
        }
    );
}

#[test]
fn controls_and_sound_warning_extensions_coexist() {
    for kept in [None, Some(100)] {
        for controls in [false, true] {
            let mut status = populated_status(Phase::Finished);
            status.kept_100ns = kept;
            status.controls_unavailable = controls;
            status.sound_warning = Some("controls-unavailable".into());
            response_round_trip(FromRecorder::Status(status));
        }
    }
}

#[test]
fn every_recorder_command_round_trips() {
    request_round_trip(Request {
        session: None,
        ..request(Command::Snapshot)
    });
    for command in [
        Command::Unsupported,
        Command::Malformed,
        Command::Snapshot,
        Command::Watch,
        Command::CheckLibrary {
            identity: "0043003a".into(),
        },
        Command::Arm {
            attempt: SELECTION.attempt,
            monitor: u64::MAX,
        },
        Command::Cancel {
            attempt: SELECTION.attempt,
        },
        Command::StopSelection {
            selection: SELECTION,
        },
        Command::RequestDiscard {
            selection: SELECTION,
        },
        Command::AnswerDiscard {
            selection: SELECTION,
            confirmation: u64::MAX,
            confirm: true,
        },
        Command::AnswerDiscard {
            selection: SELECTION,
            confirmation: 0,
            confirm: false,
        },
    ] {
        request_round_trip(request(command));
    }
    for target in [
        Target::Display(u64::MAX),
        Target::Region {
            display: 31,
            rect: Rect::new(-3400, 23, 3439, 1439),
        },
        Target::Window {
            handle: u64::MAX,
            process: PROCESS,
        },
    ] {
        request_round_trip(request(Command::Retarget {
            selection: SELECTION,
            target,
        }));
    }
    for desired in [
        DesiredState::Running,
        DesiredState::Paused,
        DesiredState::Stopped,
    ] {
        request_round_trip(request(Command::SetDesired {
            selection: SELECTION,
            desired,
        }));
    }
    for codec in [Codec::H264] {
        for frame_rate in [
            FrameRate::Fps30,
            FrameRate::Fps60,
            FrameRate::Fps120,
            FrameRate::Display,
        ] {
            for sound in [Sound::Off, Sound::System, Sound::Application(PROCESS)] {
                for flag in [false, true] {
                    let options = Options {
                        codec,
                        frame_rate,
                        constant_frame_rate: flag,
                        keep_hdr: false,
                        cursor: flag,
                        countdown: !flag,
                        sound,
                    };
                    request_round_trip(request(Command::Accept {
                        selection: SELECTION,
                        options,
                    }));
                }
            }
        }
    }
}

#[test]
fn every_status_and_acknowledgement_round_trips() {
    response_round_trip(FromRecorder::Status(
        Recorder::new(SESSION).status().clone(),
    ));
    for phase in [
        Phase::Idle,
        Phase::Arming,
        Phase::Armed,
        Phase::Starting,
        Phase::Running,
        Phase::Paused,
        Phase::Stopping,
        Phase::Finalizing,
        Phase::Finished,
        Phase::Cancelled,
        Phase::Discarding,
        Phase::Discarded,
        Phase::Failed,
        Phase::Unknown,
    ] {
        response_round_trip(FromRecorder::Status(populated_status(phase)));
    }
    for result in [
        Ok(()),
        Err(ControlError::Unsupported),
        Err(ControlError::MalformedRequest),
        Err(ControlError::WrongSession),
        Err(ControlError::StaleSelection),
        Err(ControlError::StaleRequest),
        Err(ControlError::ConflictingRequest),
        Err(ControlError::IllegalTransition),
        Err(ControlError::InvalidTarget),
        Err(ControlError::InvalidOptions),
        Err(ControlError::InvalidProgress),
        Err(ControlError::ConfirmationMismatch),
    ] {
        response_round_trip(FromRecorder::Reply(Reply {
            request: REQUEST,
            result,
            status: populated_status(Phase::Failed),
        }));
    }
    let mut status = populated_status(Phase::Paused);
    let Some(Reason::Diagnostic { code, .. }) = &mut status.reason else {
        panic!("expected a diagnostic");
    };
    *code = None;
    let line = FromRecorder::Status(status.clone()).encode().unwrap();
    assert!(line.contains("yaz\\t\\r\\n\\\\\tディスク\\tfull\\r\\nC:\\\\recording"));
    assert!(!line.contains('\r'));
    assert_eq!(
        FromRecorder::decode(&line),
        Ok(FromRecorder::Status(status))
    );
}

#[test]
fn recording_examples_have_stable_fields() {
    let discovery = Request {
        session: None,
        id: RequestId {
            client: 7,
            session_nonce: 9,
            sequence: 1,
        },
        command: Command::Snapshot,
    };
    assert_eq!(
        encode_request(&discovery).unwrap(),
        frame!("\trecord-command\t-\t7\t9\t1\tsnapshot\n")
    );
    let status = Recorder::new(SessionToken(12)).status().clone();
    let response = FromRecorder::Reply(Reply {
        request: discovery.id,
        result: Ok(()),
        status,
    });
    let line = frame!("\trecord-reply\t7\t9\t1\tok\t12\t0\t-\tidle\t-\t-\t0\t0\t0\t0\t0\t-\t-\n");
    assert_eq!(response.encode().unwrap(), line);
    assert_eq!(FromRecorder::decode(line), Ok(response));
}

#[test]
fn frame_limit_counts_utf8_escapes_and_the_line_ending() {
    let mut status = populated_status(Phase::Failed);
    let Some(Reason::Diagnostic { detail, .. }) = &mut status.reason else {
        panic!("expected a diagnostic");
    };
    detail.clear();
    let baseline = FromRecorder::Status(status.clone()).encode().unwrap().len();
    let remaining = MAX_FRAME_BYTES - baseline;
    let detail = format!(
        "{}{}",
        "é\n".repeat(remaining / 4),
        "X".repeat(remaining % 4)
    );
    let Some(Reason::Diagnostic {
        detail: reason_detail,
        ..
    }) = &mut status.reason
    else {
        panic!("expected a diagnostic");
    };
    *reason_detail = detail;
    let response = FromRecorder::Status(status.clone());
    let line = response.encode().unwrap();
    assert_eq!(line.len(), MAX_FRAME_BYTES);
    assert_eq!(FromRecorder::decode(&line), Ok(response));
    let Some(Reason::Diagnostic { detail, .. }) = &mut status.reason else {
        panic!("expected a diagnostic");
    };
    detail.push('\t');
    assert_eq!(FromRecorder::Status(status).encode().unwrap(), line);
    assert_eq!(
        FromRecorder::decode(&line.replace('\n', "\r\n")),
        Err(FrameError::TooLong)
    );

    let mut command = encode_request(&request(Command::Snapshot)).unwrap();
    command.pop();
    command.push('\t');
    command.push_str(&"X".repeat(MAX_FRAME_BYTES - command.len() - 1));
    command.push('\n');
    assert_eq!(command.len(), MAX_FRAME_BYTES);
    assert_eq!(decode_request(&command), Ok(request(Command::Snapshot)));
    command.push('\n');
    assert_eq!(
        decode_request(&command),
        Err(RequestDecodeError::Uncorrelated(FrameError::TooLong))
    );
}

#[test]
fn recorder_frames_reject_bad_versions_fields_escapes_and_embedded_lines() {
    let wrong_version = FrameError::Protocol(ProtoError::WrongVersion("v2".into()));
    assert_eq!(
        decode_request("v2\trecord-command\t-\t1\t9\t1\tsnapshot\n"),
        Err(RequestDecodeError::Uncorrelated(wrong_version.clone()))
    );
    assert_eq!(
        FromRecorder::decode("v2\trecord-status\n"),
        Err(wrong_version)
    );
    assert_eq!(
        decode_request(frame!("\trecord-command\t-\t1\t9\t1\tsnapshot\ntrailing\n")),
        Err(RequestDecodeError::Uncorrelated(FrameError::MultipleLines))
    );
    let status = FromRecorder::Status(populated_status(Phase::Failed))
        .encode()
        .unwrap();
    assert!(matches!(
        FromRecorder::decode(&status.replace("yaz", "bad\\q")),
        Err(FrameError::Protocol(ProtoError::BadField {
            field: "operation",
            ..
        }))
    ));
    assert_eq!(
        FromRecorder::decode(&status.replace("yaz", "bad\rline")),
        Err(FrameError::MultipleLines)
    );
    assert_eq!(
        FromRecorder::decode(&status.replace('\n', "\tfuture\r\n")),
        FromRecorder::decode(&status)
    );
}

#[test]
fn standby_frames_use_the_current_build_and_preserve_fields() {
    // Lines from the original resident and standby child, in both directions. Decode old bytes
    // with the current codec and also require the new encoder to emit exactly those old bytes.
    let requests = [
        (
            ToChild::Shot {
                mode: Mode::Preset("Wide\tTall\\".into()),
                after: After::Quiet,
                hotkey_qpc: 987,
            },
            frame!("\tshot\tpreset:Wide\\tTall\\\\\tquiet\t987\n"),
        ),
        (ToChild::Quit, frame!("\tquit\n")),
    ];
    let responses = [
        (FromChild::Ready, frame!("\tready\n")),
        (
            FromChild::Visible {
                pixels_ms: 29,
                visible_ms: 54,
            },
            frame!("\tvisible\t29\t54\n"),
        ),
        (
            FromChild::Done {
                id: "c-1".into(),
                outcome: Outcome::CopiedAndSaved,
            },
            frame!("\tdone\tc-1\tcopied-and-saved\n"),
        ),
        (
            FromChild::Failed {
                reason: "busy\nclipboard".into(),
            },
            frame!("\tfailed\tbusy\\nclipboard\n"),
        ),
    ];
    for (message, original) in requests {
        assert_eq!(message.encode(), original);
        assert_eq!(ToChild::decode(original), Ok(message));
        assert!(matches!(
            decode_request(original),
            Err(RequestDecodeError::Uncorrelated(FrameError::Protocol(
                ProtoError::UnknownMessage(_)
            )))
        ));
    }
    for (message, original) in responses {
        assert_eq!(message.encode(), original);
        assert_eq!(FromChild::decode(original), Ok(message));
        assert!(matches!(
            FromRecorder::decode(original),
            Err(FrameError::Protocol(ProtoError::UnknownMessage(_)))
        ));
    }
    assert!(matches!(
        ToChild::decode(&encode_request(&request(Command::Snapshot)).unwrap()),
        Err(ProtoError::UnknownMessage(_))
    ));
    let response = FromRecorder::Status(populated_status(Phase::Failed))
        .encode()
        .unwrap();
    assert!(matches!(
        FromChild::decode(&response),
        Err(ProtoError::UnknownMessage(_))
    ));
}

#[test]
fn recorder_acceptance_and_reconnect_work_through_the_codec() {
    let mut recorder = Recorder::new(SESSION);
    let arm = Request {
        id: RequestId {
            sequence: 1,
            ..REQUEST
        },
        ..request(Command::Arm {
            attempt: SELECTION.attempt,
            monitor: 8,
        })
    };
    let accept = request(Command::Accept {
        selection: Selection {
            generation: 1,
            ..SELECTION
        },
        options: Options::default(),
    });
    let query = Request {
        session: None,
        id: RequestId {
            client: 31,
            session_nonce: 53,
            sequence: 1,
        },
        command: Command::Snapshot,
    };
    for (message, expected, has_effect) in [
        (arm, Phase::Arming, true),
        (accept.clone(), Phase::Starting, true),
        (accept, Phase::Starting, false),
        (query, Phase::Starting, false),
    ] {
        let (reply, effect) =
            recorder.request(decode_request(&encode_request(&message).unwrap()).unwrap());
        assert_eq!(effect.is_some(), has_effect);
        let line = FromRecorder::Reply(reply).encode().unwrap();
        let FromRecorder::Reply(received) = FromRecorder::decode(&line).unwrap() else {
            panic!("expected a reply")
        };
        assert_eq!(received.request, message.id);
        assert_eq!(received.result, Ok(()));
        assert_eq!(received.status.session, SESSION);
        assert_eq!(received.status.phase, expected);
    }
}

#[test]
fn oversized_reasons_keep_replies_and_statuses_decodable() {
    for operation in ["write".into(), "🥚\\".repeat(MAX_FRAME_BYTES)] {
        let mut original = populated_status(Phase::Failed);
        let detail = "é\t\n\r\\λ".repeat(MAX_FRAME_BYTES);
        original.reason = Some(Reason::Diagnostic {
            operation: operation.clone(),
            detail: detail.clone(),
            code: Some(i32::MIN),
        });
        for encode_reply in [false, true] {
            let message = if encode_reply {
                FromRecorder::Reply(Reply {
                    request: REQUEST,
                    result: Ok(()),
                    status: original.clone(),
                })
            } else {
                FromRecorder::Status(original.clone())
            };
            let line = message.encode().unwrap();
            assert!(line.len() <= MAX_FRAME_BYTES);
            assert_eq!(line.matches('\n').count(), 1);
            let decoded = FromRecorder::decode(&line).unwrap();
            let mut decoded_status = match decoded {
                FromRecorder::Reply(reply) if encode_reply => {
                    assert_eq!(reply.request, REQUEST);
                    assert_eq!(reply.result, Ok(()));
                    reply.status
                }
                FromRecorder::Status(status) if !encode_reply => status,
                _ => panic!("wrong frame kind"),
            };
            let Some(Reason::Diagnostic {
                operation: decoded_operation,
                detail: decoded_detail,
                code,
            }) = &decoded_status.reason
            else {
                panic!("expected a diagnostic");
            };
            assert!(operation.starts_with(decoded_operation));
            assert!(detail.starts_with(decoded_detail));
            assert_eq!(*code, Some(i32::MIN));
            if operation == "write" {
                assert_eq!(decoded_operation, "write");
                assert!(decoded_detail.starts_with("é\t\n\r\\λ"));
            } else {
                assert!(decoded_operation.starts_with("🥚\\"));
            }
            decoded_status.reason = original.reason.clone();
            assert_eq!(decoded_status, original);
        }
    }
}

#[test]
fn unterminated_numeric_fields_are_rejected() {
    let arm = request(Command::Arm {
        attempt: SELECTION.attempt,
        monitor: 123,
    });
    let line = encode_request(&arm).unwrap();
    assert!(line.ends_with("123\n"));
    assert_eq!(
        decode_request(line.strip_suffix("3\n").unwrap()),
        Err(RequestDecodeError::Uncorrelated(
            FrameError::MissingTerminator
        ))
    );
    assert_eq!(
        decode_request(line.trim_end_matches('\n')),
        Err(RequestDecodeError::Uncorrelated(
            FrameError::MissingTerminator
        ))
    );
    assert_eq!(
        decode_request(&line.replace('\n', "\r")),
        Err(RequestDecodeError::Uncorrelated(
            FrameError::MissingTerminator
        ))
    );
    for message in [
        FromRecorder::Status(populated_status(Phase::Failed)),
        FromRecorder::Reply(Reply {
            request: REQUEST,
            result: Ok(()),
            status: populated_status(Phase::Failed),
        }),
    ] {
        let line = message.encode().unwrap();
        assert!(line.ends_with("-2147483648\n"));
        assert_eq!(
            FromRecorder::decode(line.strip_suffix("8\n").unwrap()),
            Err(FrameError::MissingTerminator)
        );
    }
}

#[test]
fn unsupported_requests_keep_their_correlation_ids() {
    let mut recorder = Recorder::new(SessionToken(12));
    for (session, payload) in [
        ("-", "discover-ex\tmore"),
        ("12", "arm-ex\tnew-payload"),
        ("12", "retarget\t3\t4\tvirtual-display\tnew-payload"),
        (
            "12",
            "accept\t3\t4\tav1\t60\t0\t0\t1\t1\tmultitrack\tnew-payload",
        ),
        ("12", "accept\t3\t4\tnew-codec"),
        ("12", "accept\t3\t4\tav1\tnew-rate"),
        ("12", "set-desired\t3\t4\tcheckpoint"),
    ] {
        let line = format!("{VERSION}\trecord-command\t{session}\t1\t2\t3\t{payload}\n");
        let request = decode_request(&line).unwrap();
        assert_eq!(request.command, Command::Unsupported);
        let (reply, effect) = recorder.request(request);
        assert_eq!(effect, None);
        assert_eq!(
            reply.request,
            RequestId {
                client: 1,
                session_nonce: 2,
                sequence: 3
            }
        );
        assert_eq!(reply.result, Err(ControlError::Unsupported));
        assert_eq!(reply.status.phase, Phase::Idle);
        response_round_trip(FromRecorder::Reply(reply));
    }
}

#[test]
fn recorder_reply_words_round_trip_with_only_defined_none_markers() {
    let line = |result, desired, reason| {
        format!(
            "{VERSION}\trecord-reply\t1\t2\t3\t{result}\t12\t0\t-\tidle\t{desired}\t-\t0\t0\t0\t0\t0\t-\t{reason}\n"
        )
    };
    for (result, desired, reason) in [
        ("ok", "-", "-"),
        ("unsupported", "stopped", "-"),
        ("retry-later", "checkpointing", "retention-policy"),
    ] {
        let wire = line(result, desired, reason);
        let decoded = FromRecorder::decode(&wire).unwrap();
        assert_eq!(decoded.encode().unwrap(), wire);
    }
    for (field, result, desired, reason) in [
        ("result", "", "-", "-"),
        ("result", "-", "-", "-"),
        ("desired", "ok", "", "-"),
        ("reason_kind", "ok", "-", ""),
    ] {
        assert_eq!(
            FromRecorder::decode(&line(result, desired, reason)),
            Err(FrameError::Protocol(unrecognized(field)))
        );
    }
}

#[test]
fn unknown_phases_preserve_identity_and_progress() {
    let status = populated_status(Phase::Paused);
    let unknown = Status {
        phase: Phase::Unknown,
        ..status.clone()
    };
    let reply = |status| {
        FromRecorder::Reply(Reply {
            request: REQUEST,
            result: Ok(()),
            status,
        })
    };
    for (before, after) in [
        (
            FromRecorder::Status(status.clone()),
            FromRecorder::Status(unknown.clone()),
        ),
        (reply(status), reply(unknown)),
    ] {
        let line = before
            .encode()
            .unwrap()
            .replace("\tpaused\t", "\tcheckpointing\t");
        assert_eq!(FromRecorder::decode(&line), Ok(after));
    }
}

#[test]
fn older_recorder_decoder_reads_new_error_state_and_reason_words() {
    // Frames with unrecognised option values.
    let status = Status {
        sound_application: None,
        session: SessionToken(12),
        sequence: 17,
        selection: Some(Selection {
            attempt: AttemptId(4),
            generation: 2,
        }),
        phase: Phase::Running,
        desired: Some(DesiredState::Running),
        capture_id: None,
        elapsed_100ns: 102,
        durable: DurableProgress {
            end_100ns: 100,
            bytes: 2048,
            fragments: 2,
        },
        dropped_frames: 6,
        discard_confirmation: Some(77),
        reason: Some(Reason::Diagnostic {
            operation: "write".into(),
            detail: "disk\tbusy".into(),
            code: Some(-1),
        }),
        kept_100ns: None,
        sound_level: None,
        controls_unavailable: false,
        sound_warning: None,
        video_warning: None,
    };
    for (line, expected) in [
        (
            frame!(
                "\trecord-reply\t7\t9\t3\tretry-later\t12\t17\t4\t2\trunning\trunning\t-\t102\t100\t2048\t2\t6\t77\treason\twrite\tdisk\\tbusy\t-1\n"
            ),
            FromRecorder::Reply(Reply {
                request: RequestId {
                    client: 7,
                    session_nonce: 9,
                    sequence: 3,
                },
                result: Err(ControlError::Unknown("retry-later".into())),
                status: status.clone(),
            }),
        ),
        (
            frame!(
                "\trecord-status\t12\t17\t4\t2\trunning\tcheckpointing\t-\t102\t100\t2048\t2\t6\t77\treason\twrite\tdisk\\tbusy\t-1\n"
            ),
            FromRecorder::Status(Status {
                desired: Some(DesiredState::Unknown("checkpointing".into())),
                ..status.clone()
            }),
        ),
        (
            frame!(
                "\trecord-status\t12\t17\t4\t2\trunning\trunning\t-\t102\t100\t2048\t2\t6\t77\tretention-policy\tnew-payload\t42\n"
            ),
            FromRecorder::Status(Status {
                reason: Some(Reason::Unknown {
                    kind: "retention-policy".into(),
                    fields: vec!["new-payload".into(), "42".into()],
                }),
                ..status
            }),
        ),
    ] {
        let decoded = FromRecorder::decode(line).unwrap();
        assert_eq!(decoded, expected);
        response_round_trip(decoded);
    }
}

#[test]
fn unknown_recorder_words_respect_frame_boundaries_on_encode() {
    let status = populated_status(Phase::Running);
    let oversized = FromRecorder::Reply(Reply {
        request: REQUEST,
        result: Err(ControlError::Unknown("x".repeat(MAX_FRAME_BYTES))),
        status: status.clone(),
    });
    assert_eq!(oversized.encode(), Err(FrameError::TooLong));

    let embedded_separator = FromRecorder::Status(Status {
        desired: Some(DesiredState::Unknown("future\tvalue".into())),
        ..status
    });
    assert!(matches!(
        embedded_separator.encode(),
        Err(FrameError::Protocol(ProtoError::BadField {
            field: "desired",
            ..
        }))
    ));
}

#[test]
fn unknown_reply_error_words_cannot_collide_with_known_or_reserved_words() {
    let status = populated_status(Phase::Running);
    for raw in [
        "",
        "-",
        "ok",
        "unsupported",
        "malformed-request",
        "wrong-session",
        "stale-selection",
        "stale-request",
        "conflicting-request",
        "illegal-transition",
        "invalid-target",
        "invalid-options",
        "invalid-progress",
        "confirmation-mismatch",
    ] {
        let reply = FromRecorder::Reply(Reply {
            request: REQUEST,
            result: Err(ControlError::Unknown(raw.into())),
            status: status.clone(),
        });
        assert!(
            matches!(
                reply.encode(),
                Err(FrameError::Protocol(ProtoError::BadField {
                    field: "result",
                    ..
                }))
            ),
            "{raw:?}"
        );
    }
}

#[test]
fn unknown_desired_words_cannot_collide_in_requests_or_statuses() {
    let status = populated_status(Phase::Running);
    for raw in ["", "-", "running", "paused", "stopped"] {
        let desired = DesiredState::Unknown(raw.into());
        let request = request(Command::SetDesired {
            selection: SELECTION,
            desired: desired.clone(),
        });
        let message = FromRecorder::Status(Status {
            desired: Some(desired),
            ..status.clone()
        });
        for encoded in [encode_request(&request), message.encode()] {
            assert!(
                matches!(
                    encoded,
                    Err(FrameError::Protocol(ProtoError::BadField {
                        field: "desired",
                        ..
                    }))
                ),
                "{raw:?}"
            );
        }
    }
}

#[test]
fn unknown_reason_kinds_cannot_collide_with_known_or_reserved_words() {
    let status = populated_status(Phase::Running);
    for raw in ["", "-", "reason"] {
        let message = FromRecorder::Status(Status {
            reason: Some(Reason::Unknown {
                kind: raw.into(),
                fields: Vec::new(),
            }),
            ..status.clone()
        });
        assert!(
            matches!(
                message.encode(),
                Err(FrameError::Protocol(ProtoError::BadField {
                    field: "reason_kind",
                    ..
                }))
            ),
            "{raw:?}"
        );
    }
}

#[test]
fn unknown_reason_payload_round_trips_raw_fields_within_the_frame_limit() {
    let prefix = frame!("\trecord-status\t12\t0\t-\tidle\t-\t-\t0\t0\t0\t0\t0\t-\tfuture-reason");
    let wire = format!("{prefix}\ta\\q\t\té\\t\t\n");
    let decoded = FromRecorder::decode(&wire).unwrap();
    let FromRecorder::Status(status) = &decoded else {
        panic!("expected a status")
    };
    assert_eq!(
        status.reason,
        Some(Reason::Unknown {
            kind: "future-reason".into(),
            fields: vec!["a\\q".into(), "".into(), "é\\t".into(), "".into()],
        })
    );
    assert_eq!(decoded.encode().unwrap(), wire);

    let at_limit = format!(
        "{prefix}\t{}\n",
        "x".repeat(MAX_FRAME_BYTES - prefix.len() - 2)
    );
    assert_eq!(at_limit.len(), MAX_FRAME_BYTES);
    assert_eq!(
        FromRecorder::decode(&at_limit).unwrap().encode().unwrap(),
        at_limit
    );
    let FromRecorder::Status(mut status) = FromRecorder::decode(&at_limit).unwrap() else {
        panic!("expected a status");
    };
    let Some(Reason::Unknown { fields, .. }) = &mut status.reason else {
        panic!("expected an unknown reason");
    };
    fields[0].push('x');
    assert_eq!(
        FromRecorder::Status(status).encode(),
        Err(FrameError::TooLong)
    );
}

fn running_recorder() -> Recorder {
    let mut recorder = Recorder::new(SessionToken(12));
    let selection = Selection {
        attempt: AttemptId(4),
        generation: 1,
    };
    for line in [
        frame!("\trecord-command\t12\t2\t9\t1\tarm\t4\t8\n"),
        frame!("\trecord-command\t12\t2\t9\t2\taccept\t4\t1\th264\t60\t0\t0\t1\t0\toff\n"),
    ] {
        let (reply, _) = recorder.request(decode_request(line).unwrap());
        assert_eq!(reply.result, Ok(()));
    }
    for event in [
        WorkerEvent::TargetReady,
        WorkerEvent::Reserved(CaptureId::new(5, 6)),
        WorkerEvent::StartReady,
        WorkerEvent::Flushed(DurableProgress {
            end_100ns: 100,
            bytes: 2048,
            fragments: 1,
        }),
    ] {
        recorder.worker(selection, event).unwrap();
    }
    assert_eq!(recorder.status().phase, Phase::Running);
    recorder
}

#[test]
fn malformed_discard_answers_get_correlated_errors_without_discarding() {
    let mut recorder = running_recorder();
    let ask = frame!("\trecord-command\t12\t2\t9\t3\trequest-discard\t4\t1\n");
    let (reply, _) = recorder.request(decode_request(ask).unwrap());
    assert_eq!(reply.result, Ok(()));
    let before = reply.status;
    assert_eq!(before.phase, Phase::Running);
    let confirmation = before.discard_confirmation.unwrap();
    for (sequence, payload) in (4..).zip([
        String::new(),
        format!("\tbad\t1\t{confirmation}\t1"),
        format!("\t4\tbad\t{confirmation}\t1"),
        "\t4\t1\tbad\t1".into(),
        format!("\t4\t1\t{confirmation}"),
        format!("\t4\t1\t{confirmation}\t2"),
    ]) {
        let line =
            format!("{VERSION}\trecord-command\t12\t2\t9\t{sequence}\tanswer-discard{payload}\n");
        let (response, effect) = exchange_request(&mut recorder, line.as_bytes());
        assert_eq!(effect, None);
        assert_eq!(
            response,
            FromRecorder::Reply(Reply {
                request: RequestId {
                    client: 2,
                    session_nonce: 9,
                    sequence,
                },
                result: Err(ControlError::MalformedRequest),
                status: before.clone(),
            })
        );
    }
    assert_eq!(recorder.status(), &before);
    let valid = format!(
        "{VERSION}\trecord-command\t12\t2\t9\t4\tanswer-discard\t4\t1\t{confirmation}\t1\n"
    );
    let (reply, effect) = recorder.request(decode_request(&valid).unwrap());
    assert_eq!(reply.result, Ok(()));
    assert_eq!(effect, Some(Effect::Discard));
}

#[test]
fn bad_session_tokens_get_correlated_malformed_replies() {
    let mut recorder = Recorder::new(SessionToken(12));
    let id = RequestId {
        client: 2,
        session_nonce: 9,
        sequence: 3,
    };
    let before = recorder.status().clone();
    for session in ["bad", "", "340282366920938463463374607431768211456"] {
        let line = format!("{VERSION}\trecord-command\t{session}\t2\t9\t3\tarm\t4\t8\n");
        assert_eq!(
            decode_request(&line),
            Err(RequestDecodeError::InvalidSession(id))
        );
        assert_eq!(
            exchange_request(&mut recorder, line.as_bytes()),
            (
                FromRecorder::Reply(Reply {
                    request: id,
                    result: Err(ControlError::MalformedRequest),
                    status: before.clone(),
                }),
                None
            )
        );
    }
    assert_eq!(recorder.status(), &before);
}

#[test]
fn command_field_errors_get_correlated_malformed_replies() {
    let mut recorder = Recorder::new(SessionToken(12));
    let before = recorder.status().clone();
    for payload in [
        "",
        "\t",
        "\tarm\t4\tbad",
        "\tretarget\t4\t5\twindow\t6\t7",
        "\tset-desired\t4\t5",
        "\tset-desired\t4\t5\t",
        "\tset-desired\t4\t5\t-",
        "\taccept\t4\t5",
        "\taccept\t4\t5\tav1\t60\t0\t0\t1\t2\toff",
    ] {
        let line = format!("{VERSION}\trecord-command\t12\t2\t9\t3{payload}\n");
        assert_eq!(
            exchange_request(&mut recorder, line.as_bytes()),
            (
                FromRecorder::Reply(Reply {
                    request: RequestId {
                        client: 2,
                        session_nonce: 9,
                        sequence: 3
                    },
                    result: Err(ControlError::MalformedRequest),
                    status: before.clone(),
                }),
                None
            ),
        );
    }
    assert_eq!(recorder.status(), &before);
}

#[test]
fn unreadable_request_ids_get_protocol_errors_without_ids() {
    let mut recorder = Recorder::new(SessionToken(12));
    let before = recorder.status().clone();
    for (frame, field) in [
        (
            frame!("\trecord-command\tbad-session\tbad-client\t9\t3\tsnapshot\n"),
            "client",
        ),
        (
            frame!("\trecord-command\t12\t2\tbad\t3\tsnapshot\n"),
            "client_session_nonce",
        ),
        (
            frame!("\trecord-command\t12\t2\t9\tbad\tsnapshot\n"),
            "request",
        ),
    ] {
        let detail = format!("the {field} field is not a whole number");
        let (response, effect) = handle_request(&mut recorder, frame.as_bytes());
        assert_eq!(effect, None);
        let encoded = response.encode().unwrap();
        assert_eq!(
            encoded,
            format!("{VERSION}\trecord-protocol-error\t{detail}\n")
        );
        assert_eq!(
            FromRecorder::decode(&encoded),
            Ok(FromRecorder::ProtocolError(detail))
        );
    }
    assert_eq!(recorder.status(), &before);
}

#[test]
fn unreadable_frames_get_protocol_errors_without_ids() {
    let mut recorder = Recorder::new(SessionToken(12));
    let before = recorder.status().clone();
    let too_long = "x".repeat(MAX_FRAME_BYTES + 1);
    for (frame, error) in [
        (
            frame!("\trecord-command\t12\t2\t9\t3\tsnapshot").as_bytes(),
            FrameError::MissingTerminator,
        ),
        (
            frame!("\trecord-command\t12\t2\t9\t3\tsnapshot\nmore\n").as_bytes(),
            FrameError::MultipleLines,
        ),
        (
            b"v2\trecord-command\t12\t2\t9\t3\tsnapshot\n",
            FrameError::Protocol(ProtoError::WrongVersion("v2".into())),
        ),
        (
            &[
                frame!("\trecord-command\t12\t2\t9\t3\t").as_bytes(),
                b"\xff\n",
            ]
            .concat(),
            FrameError::InvalidUtf8,
        ),
        (too_long.as_bytes(), FrameError::TooLong),
    ] {
        assert_eq!(
            exchange_request(&mut recorder, frame),
            (FromRecorder::ProtocolError(error.to_string()), None)
        );
    }
    let long_version = format!("{}x\n", "\\".repeat(MAX_FRAME_BYTES - 2));
    let (response, effect) = handle_request(&mut recorder, long_version.as_bytes());
    assert_eq!(effect, None);
    let encoded = response.encode().unwrap();
    assert!(encoded.len() <= MAX_FRAME_BYTES);
    assert!(matches!(
        FromRecorder::decode(&encoded),
        Ok(FromRecorder::ProtocolError(detail))
            if detail.starts_with("the line starts with protocol version")
    ));
    assert_eq!(recorder.status(), &before);
}

#[test]
fn unknown_desired_state_on_the_wire_leaves_a_running_recording_untouched() {
    let mut recorder = running_recorder();
    let before = recorder.status().clone();
    let frame =
        frame!("\trecord-command\t12\t2\t9\t3\tset-desired\t4\t1\tcheckpointing\n").as_bytes();
    assert_eq!(
        exchange_request(&mut recorder, frame),
        (
            FromRecorder::Reply(Reply {
                request: RequestId {
                    client: 2,
                    session_nonce: 9,
                    sequence: 3
                },
                result: Err(ControlError::Unsupported),
                status: before.clone(),
            }),
            None
        )
    );
    assert_eq!(recorder.status(), &before);
}

#[test]
fn typed_reasons_and_sound_level_round_trip_with_stable_fields() {
    for (reason, tail) in [
        (None, "-\t55"),
        (Some(Reason::TargetClosed), "target-closed\t55"),
        (Some(Reason::TargetMinimized), "target-minimized\t55"),
        (
            Some(Reason::DiskLow {
                free_bytes: 1_000_000_000,
            }),
            "disk-low\t1000000000\t55",
        ),
    ] {
        let status = Status {
            reason,
            sound_level: Some(55),
            ..populated_status(Phase::Finished)
        };
        let message = FromRecorder::Status(status);
        let line = message.encode().unwrap();
        assert!(line.ends_with(&format!("\t{tail}\n")), "{line}");
        response_round_trip(message);
    }
    // No level means no trailing field, so earlier fixtures stay byte-identical.
    let none = FromRecorder::Status(Status {
        reason: Some(Reason::TargetClosed),
        ..populated_status(Phase::Finished)
    });
    assert!(none.encode().unwrap().ends_with("\ttarget-closed\n"));
}

#[test]
fn sound_warning_round_trips_with_a_stop_reason_and_optional_kept_duration() {
    for kept_100ns in [None, Some(1_000_000)] {
        response_round_trip(FromRecorder::Status(Status {
            reason: Some(Reason::TargetClosed),
            sound_warning: Some("loopback\tended\nbefore Stop".into()),
            video_warning: Some("AV1 unavailable · using H.264".into()),
            kept_100ns,
            ..populated_status(Phase::Finished)
        }));
    }
}

#[test]
fn older_and_newer_peers_still_read_reasons_and_levels() {
    let head = frame!("\trecord-status\t12\t17\t-\tfinished\tstopped\t-\t1\t1\t1\t1\t0\t-\t");
    let decode = |tail: &str| {
        let FromRecorder::Status(status) =
            FromRecorder::decode(&format!("{head}{tail}\n")).unwrap()
        else {
            panic!("expected a status")
        };
        status
    };
    assert_eq!(decode("target-closed").sound_level, None);
    assert_eq!(decode("-\t-").sound_level, None);
    assert_eq!(decode("-\tloud").sound_level, None);
    assert_eq!(decode("-\t9\tfuture").sound_level, Some(9));
    assert_eq!(decode("disk-low\t5\t9").sound_level, Some(9));
    assert_eq!(decode("disk-low\t5\t9").kept_100ns, None);
    assert_eq!(decode("-\t-\tkept\tbad").kept_100ns, None);
    // A malformed disk-low is kept raw instead of rejected.
    assert_eq!(
        decode("disk-low\tmuch").reason,
        Some(Reason::Unknown {
            kind: "disk-low".into(),
            fields: vec!["much".into()],
        })
    );
    // A peer that predates these kinds sees them as unknown reasons with raw payloads.
    assert_eq!(
        decode("future-kind\tx\t7").reason,
        Some(Reason::Unknown {
            kind: "future-kind".into(),
            fields: vec!["x".into(), "7".into()],
        })
    );
}

#[test]
fn kept_prefix_round_trips_after_the_stable_status_fields() {
    for sound_level in [None, Some(55)] {
        let duration = 12_345_678;
        let status = Status {
            reason: Some(Reason::Diagnostic {
                operation: "write".into(),
                detail: "injected\tdisk fault".into(),
                code: Some(112),
            }),
            sound_level,
            kept_100ns: Some(duration),
            ..populated_status(Phase::Failed)
        };
        let message = FromRecorder::Status(status);
        let line = message.encode().unwrap();
        let level = sound_level.map_or_else(|| "-".into(), |n| n.to_string());
        assert!(
            line.ends_with(&format!("\t112\t{level}\tkept\t{duration}\n")),
            "{line}"
        );
        response_round_trip(message);
    }
}

#[test]
fn discard_failure_carries_diagnostics_and_the_published_duration() {
    let message = FromRecorder::Status(Status {
        reason: Some(Reason::DiscardFailed {
            operation: "request discard".into(),
            detail: "journal busy".into(),
            code: Some(33),
        }),
        kept_100ns: Some(10_000_001),
        ..populated_status(Phase::Failed)
    });
    assert!(
        message
            .encode()
            .unwrap()
            .ends_with("\tdiscard-failed\trequest discard\tjournal busy\t33\t-\tkept\t10000001\n")
    );
    response_round_trip(message);
}

#[test]
fn a_durable_pending_discard_carries_diagnostics_without_a_kept_duration() {
    let message = FromRecorder::Status(Status {
        controls_unavailable: true,
        sound_warning: Some("audio warning".into()),
        video_warning: None,
        reason: Some(Reason::DiscardPending {
            operation: "request discard".into(),
            detail: "journal busy".into(),
            code: Some(33),
        }),
        ..populated_status(Phase::Failed)
    });
    assert!(
        message
            .encode()
            .unwrap()
            .contains("\tdiscard-pending\trequest discard\tjournal busy\t33")
    );
    response_round_trip(message);
}

#[test]
fn unknown_reason_kinds_cannot_collide_with_the_typed_reason_words() {
    for kind in [
        "controls-unavailable-stop",
        "discard-failed",
        "discard-pending",
        "disk-low",
        "target-closed",
        "target-minimized",
        "reason",
    ] {
        let message = FromRecorder::Status(Status {
            reason: Some(Reason::Unknown {
                kind: kind.into(),
                fields: vec![],
            }),
            ..populated_status(Phase::Running)
        });
        assert!(
            matches!(
                message.encode(),
                Err(FrameError::Protocol(ProtoError::BadField { .. }))
            ),
            "{kind}"
        );
    }
}

/// Arms on a target and answers one Accept, as the recorder does.
fn accept_reply(target: &str, codec: &str, hdr: &str) -> (Reply, Option<Effect>) {
    let mut recorder = Recorder::new(SessionToken(12));
    let head = frame!("\trecord-command\t12\t2\t9\t");
    for line in [
        format!("{head}1\tarm\t4\t8\n"),
        format!("{head}2\tretarget\t4\t2\t{target}\n"),
    ] {
        let (reply, _) = exchange_request(&mut recorder, line.as_bytes());
        assert!(
            matches!(reply, FromRecorder::Reply(Reply { result: Ok(()), .. })),
            "{line:?}: {reply:?}"
        );
    }
    let line = format!("{head}3\taccept\t4\t2\t{codec}\t60\t0\t{hdr}\t1\t1\toff\n");
    let (reply, effect) = exchange_request(&mut recorder, line.as_bytes());
    match reply {
        FromRecorder::Reply(reply) => (reply, effect),
        other => panic!("{other:?}"),
    }
}

#[test]
fn every_codec_and_keep_hdr_is_accepted_and_impossible_pairs_say_why() {
    const REGION: &str = "region\t8\t0\t0\t640\t480";
    const WINDOW: &str = "window\t42\t7\t9";
    for (target, codec, hdr, expected) in [
        (REGION, "h264", "0", Ok(())),
        (REGION, "hevc", "0", Ok(())),
        (REGION, "av1", "0", Ok(())),
        (REGION, "hevc", "1", Ok(())),
        (REGION, "av1", "1", Ok(())),
        (REGION, "h264", "1", Err(ControlError::HdrNeedsCodec)),
        (WINDOW, "hevc", "0", Ok(())),
        (WINDOW, "av1", "0", Ok(())),
        (WINDOW, "hevc", "1", Err(ControlError::HdrNeedsDisplay)),
        (WINDOW, "av1", "1", Err(ControlError::HdrNeedsDisplay)),
        (WINDOW, "h264", "1", Err(ControlError::HdrNeedsCodec)),
        (REGION, "vp9", "0", Err(ControlError::Unsupported)),
    ] {
        let (reply, effect) = accept_reply(target, codec, hdr);
        let context = format!("{target:?} {codec} {hdr}");
        assert_eq!(reply.result, expected, "{context}");
        match effect {
            Some(Effect::Reserve { options, .. }) => {
                assert!(expected.is_ok(), "{context}");
                // What was asked for is what is prepared: never another format in silence.
                assert_eq!(options.codec.name().replace('.', "").to_lowercase(), codec);
                assert_eq!(options.keep_hdr, hdr == "1", "{context}");
            }
            other => assert!(expected.is_err() && other.is_none(), "{context}: {other:?}"),
        }
    }
}

#[test]
fn unsupported_options_are_rejected_through_the_codec() {
    let mut recorder = Recorder::new(SessionToken(12));
    let (reply, _) = exchange_request(
        &mut recorder,
        frame!("\trecord-command\t12\t2\t9\t1\tarm\t4\t8\n").as_bytes(),
    );
    assert!(matches!(
        reply,
        FromRecorder::Reply(Reply { result: Ok(()), .. })
    ));
    let (reply, effect) = exchange_request(
        &mut recorder,
        frame!("\trecord-command\t12\t2\t9\t2\taccept\t4\t1\th264\t60\t0\t1\t1\t0\toff\n")
            .as_bytes(),
    );
    assert!(matches!(
        reply,
        FromRecorder::Reply(Reply {
            result: Err(ControlError::HdrNeedsCodec),
            ..
        })
    ));
    assert_eq!(effect, None);
}
